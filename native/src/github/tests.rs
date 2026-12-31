use super::*;
fn setup() -> (Shared, V) {
    let mut hub = Hub::open(json!({"db":":memory:","devices":{}})).unwrap();
    init(&hub.store.db).unwrap();
    let repo = json!({"repo":"org/repo","id":1,"workflow":".hydra/ci.yml","secret":"test-only"});
    hub.config["_github"] = json!({"repositories":[repo]});
    let identity = json!({"id":1,"full_name":"org/repo","private":true});
    let event = json!({"action":"opened","repository":identity,"sender":{"login":"dev"},
        "pull_request":{"head":{"sha":"a".repeat(40),"repo":identity},"base":{"repo":identity},"number":7}});
    (Arc::new(Mutex::new(hub)), event)
}
fn deliver(s: &Shared, e: &V) -> Result<bool> {
    let body = serde_json::to_vec(e)?;
    let mut h = Hmac::<Sha256>::new_from_slice(b"test-only")?;
    h.update(&body);
    let headers = HashMap::from([
        (
            "x-hub-signature-256".into(),
            format!("sha256={}", hex::encode(h.finalize().into_bytes())),
        ),
        ("x-github-event".into(), "pull_request".into()),
    ]);
    webhook(s, &headers, &body)
}
#[test]
fn signed_events_verify_identity_and_deduplicate() {
    let (s, mut event) = setup();
    assert!(!webhook(&s, &HashMap::new(), event.to_string().as_bytes()).unwrap());
    assert!(!webhook(&s, &HashMap::new(), b"{").unwrap());
    assert!(deliver(&s, &event).unwrap());
    assert!(deliver(&s, &event).unwrap());
    event["pull_request"]["head"]["repo"]["id"] = json!(2);
    assert!(deliver(&s, &event).unwrap());
    event["repository"]["private"] = json!(false);
    assert!(!deliver(&s, &event).unwrap());
    // The hub's own trouble is an error, so that GitHub's delivery is retried.
    event["repository"]["private"] = json!(true);
    event["pull_request"]["head"]["repo"]["id"] = json!(1);
    lock(&s)
        .unwrap()
        .store
        .db
        .execute_batch("PRAGMA query_only=ON")
        .unwrap();
    event["pull_request"]["number"] = json!(8);
    assert!(deliver(&s, &event).is_err());
    let n: i64 = lock(&s)
        .unwrap()
        .store
        .db
        .query_row("SELECT COUNT(*) FROM repository_events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}
#[cfg(unix)]
#[test]
fn reporter_retries_use_unique_runner_names_and_clean_up_failures() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let gh_log = dir.path().join("gh.log");
    let docker_log = dir.path().join("docker.log");
    let seen = dir.path().join("seen");
    fs::write(&seen, "hydra-manual-check-11-2\n").unwrap();

    let gh = dir.path().join("gh");
    fs::write(
        &gh,
        format!(
            r#"#!/bin/sh
set -eu
method="GET"
route=""
has_input=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    api) shift ;;
    --hostname) shift 2 ;;
    -X) method="$2"; shift 2 ;;
    --input) has_input=1; shift 2 ;;
    *) route="$1"; shift ;;
  esac
done
if [ "$has_input" -eq 1 ]; then
  body="$(cat)"
  name="$(printf '%s' "$body" | sed -n 's/.*"name":"\([^"]*\)".*/\1/p')"
  printf '%s %s %s\n' "$method" "$route" "$body" >> {gh_log:?}
  if grep -qxF "$name" {seen:?}; then
    exit 1
  fi
  printf '%s\n' "$name" >> {seen:?}
  id="$(wc -l < {seen:?} | tr -d ' ')"
  printf '{{"runner":{{"id":%s,"name":"%s"}},"encoded_jit_config":"jit-secret-%s"}}\n' "$id" "$name" "$id"
else
  printf '%s %s\n' "$method" "$route" >> {gh_log:?}
fi
"#,
            gh_log = gh_log.display(),
            seen = seen.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();

    let docker = dir.path().join("docker");
    fs::write(
        &docker,
        format!(
            r#"#!/bin/sh
set -eu
sub="$1"
printf '%s\n' "$*" >> {docker_log:?}
mode="$(cat {state:?})"
if [ "$sub" = "ps" ]; then
  case "$mode" in
    running) echo running ;;
    exited-fail) echo exited ;;
    down) exit 1 ;;
  esac
  exit 0
fi
if [ "$sub" = "rm" ]; then
  exit 0
fi
if [ "$sub" = "run" ]; then
  secret="$(cat)"
  printf 'STDIN=%s\n' "$secret" >> {docker_log:?}
  if [ "$mode" = "exited-fail" ]; then
    exit 1
  fi
  exit 0
fi
exit 1
"#,
            docker_log = docker_log.display(),
            state = state.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();

    let config = json!({
        "repo": "org/repo",
        "gh": gh.to_string_lossy(),
        "reporter": [docker.to_string_lossy()],
    });
    let run = json!({"id": 11, "run_attempt": 2, "head_sha": "3".repeat(40)});

    // Active surviving container fails before touching GitHub.
    fs::write(&state, "running").unwrap();
    let err = reporter::send(&config, &run, "success", "manual-check")
        .unwrap_err()
        .to_string();
    assert!(err.contains("Reporter active"), "{err}");
    assert!(!gh_log.exists());

    // Unreachable Docker daemon fails before touching GitHub.
    fs::write(&state, "down").unwrap();
    assert!(reporter::send(&config, &run, "success", "manual-check").is_err());
    assert!(!gh_log.exists());

    // Dead exited container is removed; failed container deletes its newly created GitHub runner.
    fs::write(&state, "exited-fail").unwrap();
    assert!(reporter::send(&config, &run, "success", "manual-check").is_err());

    // Retry succeeds with a fresh unique runner name despite prior names remaining registered.
    fs::write(&state, "ok").unwrap();
    reporter::send(&config, &run, "success", "manual-check").unwrap();

    // Long manual kind keeps runner name <= 64 chars while keeping exact label.
    let long_kind = format!("manual-{}", "a".repeat(24));
    let long_run = json!({"id": 9999999999999i64, "run_attempt": 99, "head_sha": "3".repeat(40)});
    reporter::send(&config, &long_run, "success", &long_kind).unwrap();

    let gh_lines: Vec<String> = fs::read_to_string(&gh_log)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(gh_lines.len(), 4, "{gh_lines:?}");
    assert!(gh_lines[0].contains(r#""labels":["hydra-manual-check-11-2"]"#));
    assert!(gh_lines[1].starts_with("DELETE repos/org/repo/actions/runners/2"));
    assert!(gh_lines[2].contains(r#""labels":["hydra-manual-check-11-2"]"#));
    let seen_names: Vec<String> = fs::read_to_string(&seen)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(seen_names.len(), 4);
    assert_ne!(seen_names[1], seen_names[2]);
    assert!(seen_names[3].len() <= 64, "{}", seen_names[3]);

    let dlog = fs::read_to_string(&docker_log).unwrap();
    assert!(dlog.contains("rm hydra-manual-check-11-2\n"), "{dlog}");
    assert!(dlog.contains("--name hydra-manual-check-11-2"), "{dlog}");
    assert!(dlog.contains("STDIN=jit-secret-3\n"), "{dlog}");
    assert!(!dlog
        .lines()
        .any(|l| l.starts_with("run ") && l.contains("jit-secret-")));
}

#[test]
fn repository_refs_migration_and_lanes_push_policy_validation() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE repository_refs(repo INTEGER,number INTEGER,id TEXT,sha TEXT,base TEXT,PRIMARY KEY(repo,number));
         INSERT INTO repository_refs VALUES (1,0,'wf-old','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','0000000000000000000000000000000000000000');",
    )
    .unwrap();
    init(&conn).unwrap();
    let row: (i64, i64, i64, i64) = conn
        .query_row(
            "SELECT cancel_in_progress,cooldown_ms,ended,manual_cancelled FROM repository_refs WHERE repo=1 AND number=0",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(row, (1, 0, 0, 0));

    // lanes repo accepts valid pushPolicy; workflow repo or invalid policy is rejected.
    let valid_lanes = json!([{
        "id": 1, "repo": "org/repo", "secret": "s", "lanes": {"core": [".*"]},
        "pushPolicy": {"cancelInProgress": false, "cooldown": "5m"}
    }]);
    repository::validate(&valid_lanes).unwrap();
    let bad_workflow_policy = json!([{
        "id": 1, "repo": "org/repo", "secret": "s", "workflow": ".hydra/ci.yml",
        "pushPolicy": {"cancelInProgress": false}
    }]);
    assert!(repository::validate(&bad_workflow_policy).is_err());
    let bad_cooldown = json!([{
        "id": 1, "repo": "org/repo", "secret": "s", "lanes": {"core": [".*"]},
        "pushPolicy": {"cancelInProgress": true, "cooldown": "5m"}
    }]);
    assert!(repository::validate(&bad_cooldown).is_err());
}

#[cfg(unix)]
#[test]
fn main_push_serial_coalesce_cooldown_and_manual_cancel() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let tip_file = dir.path().join("tip");
    let before_file = dir.path().join("before");
    let gh_log = dir.path().join("gh.log");
    let workflow_yaml = "name: Verify\non:\n  pull_request:\n  push:\n    cancel-in-progress: false\n    cooldown: 5m\njobs:\n  check:\n    runs-on: [self-hosted, hydra]\n    steps:\n      - uses: actions/checkout@v4\n      - run: echo ok\n";
    let encoded_yaml = B64.encode(workflow_yaml);
    let yaml_len = workflow_yaml.len();

    let gh = dir.path().join("gh");
    fs::write(
        &gh,
        format!(
            r#"#!/bin/sh
set -eu
route=""
has_input=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    api) shift ;;
    --hostname) shift 2 ;;
    -X) shift 2 ;;
    --input) has_input=1; shift 2 ;;
    *) route="$1"; shift ;;
  esac
done
if [ "$has_input" -eq 1 ]; then
  body="$(cat)"
  printf 'POST %s %s\n' "$route" "$body" >> {gh_log:?}
  printf '{{}}\n'
  exit 0
fi
printf 'GET %s\n' "$route" >> {gh_log:?}
tip="$(cat {tip_file:?})"
before="$(cat {before_file:?})"
case "$route" in
  repos/org/repo/git/ref/heads/main)
    printf '{{"ref":"refs/heads/main","object":{{"type":"commit","sha":"%s"}}}}\n' "$tip"
    ;;
  repos/org/repo/activity*feat*)
    printf '[{{"ref":"refs/heads/feat","before":"%s","after":"%s","activity_type":"push","actor":{{"login":"dev"}}}}]\n' "$before" "$tip"
    ;;
  repos/org/repo/activity*)
    printf '[{{"ref":"refs/heads/main","before":"%s","after":"%s","activity_type":"push","actor":{{"login":"dev"}}}}]\n' "$before" "$tip"
    ;;
  repos/org/repo/collaborators/dev/permission)
    printf '{{"permission":"write","user":{{"login":"dev"}}}}\n'
    ;;
  repos/org/repo/contents/.hydra/ci.yml*)
    printf '{{"type":"file","path":".hydra/ci.yml","encoding":"base64","size":{yaml_len},"content":"{encoded_yaml}"}}\n'
    ;;
  repos/org/repo/pulls/7)
    printf '{{"state":"open","head":{{"sha":"%s","ref":"feat","repo":{{"id":1,"full_name":"org/repo","private":true}}}},"base":{{"sha":"%s","ref":"main","repo":{{"id":1,"full_name":"org/repo","private":true}}}},"user":{{"login":"dev"}},"mergeable":true,"merge_commit_sha":"%s","changed_files":1}}\n' "$tip" "$before" "$tip"
    ;;
  repos/org/repo/git/commits/*)
    printf '{{"sha":"%s","parents":[{{"sha":"%s"}},{{"sha":"%s"}}]}}\n' "$tip" "$before" "$tip"
    ;;
  *)
    exit 1
    ;;
esac
"#,
            gh_log = gh_log.display(),
            tip_file = tip_file.display(),
            before_file = before_file.display(),
            yaml_len = yaml_len,
            encoded_yaml = encoded_yaml,
        ),
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();

    let mut hub = Hub::open(json!({
        "db": ":memory:",
        "devices": {"pc": {"cpu": 4, "ram": 8, "disk": 20, "repositoryIds": [1]}}
    }))
    .unwrap();
    init(&hub.store.db).unwrap();
    hub.fleet
        .report(
            "pc",
            &json!({"workflowVersion": 1, "arch": "x64", "repositoryIds": [1],
                "capabilities": {"version": 2, "transport": true, "sourceIds": [1]}}),
            "",
        )
        .unwrap();
    let cfg = json!({
        "id": 1, "repo": "org/repo", "workflow": ".hydra/ci.yml",
        "secret": "test-only", "gh": gh.to_string_lossy()
    });
    let shared: Shared = Arc::new(Mutex::new(hub));
    let sha0 = "0".repeat(40);
    let sha_a = "a".repeat(40);
    let sha_b = "b".repeat(40);
    let sha_c = "c".repeat(40);
    let sha_d = "d".repeat(40);

    let insert_push = |sig: &str, id: &str, before: &str, after: &str| -> (i64, V) {
        let row = json!({"id": id, "event": "push", "sender": "dev", "receivedAt": iso(), "number": 0, "sha": after, "base": before});
        let h = lock(&shared).unwrap();
        repository::insert(&h.store.db, &cfg, sig, &row).unwrap();
        let rowid: i64 = h
            .store
            .db
            .query_row(
                "SELECT rowid FROM repository_events WHERE repo=1 AND signature=?",
                [sig],
                |r| r.get(0),
            )
            .unwrap();
        (rowid, row)
    };

    // 1. Push A admits and starts wf-a with cancel_in_progress=false, cooldown=5m.
    fs::write(&before_file, &sha0).unwrap();
    fs::write(&tip_file, &sha_a).unwrap();
    let (id_a, mut row_a) = insert_push("sig-a", "wf-a", &sha0, &sha_a);
    assert!(!repository::step(&shared, &cfg, id_a, &mut row_a).unwrap());
    assert_eq!(row_a["admitted"], true);
    assert_eq!(row_a["assigned"], true);
    assert_eq!(
        lock(&shared)
            .unwrap()
            .fleet
            .workflow_by_id(&json!("wf-a"))
            .unwrap()["status"],
        "running"
    );

    // 2. While wf-a is running, pushes B and C arrive: wf-a is NOT cancelled, B and C defer with zero gh calls!
    fs::write(&before_file, &sha_a).unwrap();
    fs::write(&tip_file, &sha_b).unwrap();
    let (id_b, mut row_b) = insert_push("sig-b", "wf-b", &sha_a, &sha_b);
    fs::write(&before_file, &sha_b).unwrap();
    fs::write(&tip_file, &sha_c).unwrap();
    let (id_c, mut row_c) = insert_push("sig-c", "wf-c", &sha_b, &sha_c);

    let gh_calls_before = fs::read_to_string(&gh_log).unwrap().lines().count();
    assert!(!repository::step(&shared, &cfg, id_c, &mut row_c).unwrap());
    assert!(!repository::step(&shared, &cfg, id_b, &mut row_b).unwrap());
    assert_eq!(
        fs::read_to_string(&gh_log).unwrap().lines().count(),
        gh_calls_before,
        "deferred pushes must not call GitHub while active run is in progress"
    );
    assert_eq!(row_b["admitted"], V::Null);
    assert_eq!(row_c["admitted"], V::Null);
    assert_eq!(
        lock(&shared)
            .unwrap()
            .fleet
            .workflow_by_id(&json!("wf-a"))
            .unwrap()["status"],
        "running"
    );

    // 3. Finish wf-a normally. During the 5m cooldown, C still defers with zero gh calls.
    {
        let mut h = lock(&shared).unwrap();
        let ended = now();
        h.fleet.jobs_mut()[0].end(Status::Succeeded, ended);
        let w = h.fleet.workflow_at_mut(0).unwrap();
        w["status"] = json!("succeeded");
        w["ended"] = json!(ended);
    }
    assert!(repository::step(&shared, &cfg, id_a, &mut row_a).unwrap());
    let gh_calls_after_finish = fs::read_to_string(&gh_log).unwrap().lines().count();
    assert!(!repository::step(&shared, &cfg, id_c, &mut row_c).unwrap());
    assert_eq!(
        fs::read_to_string(&gh_log).unwrap().lines().count(),
        gh_calls_after_finish,
        "deferred push must not call GitHub during cooldown"
    );
    assert_eq!(row_c["admitted"], V::Null);
    assert!(num(&row_c["next"]) > now() + 200_000);

    // 4. Advance past cooldown: C admits and runs, and older unadmitted B is marked done (coalesced).
    {
        let mut h = lock(&shared).unwrap();
        let past = now() - 400_000;
        h.fleet.workflow_at_mut(0).unwrap()["ended"] = json!(past);
        h.store
            .db
            .execute(
                "UPDATE repository_refs SET ended=? WHERE repo=1 AND number=0",
                [past],
            )
            .unwrap();
    }
    row_c["next"] = json!(0);
    assert!(!repository::step(&shared, &cfg, id_c, &mut row_c).unwrap());
    assert_eq!(row_c["admitted"], true);
    assert_eq!(row_c["assigned"], true);
    let b_done: i64 = lock(&shared)
        .unwrap()
        .store
        .db
        .query_row(
            "SELECT done FROM repository_events WHERE rowid=?",
            [id_b],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        b_done, 1,
        "coalesced intermediate push B should be marked done"
    );
    let log = fs::read_to_string(&gh_log).unwrap();
    assert!(
        !log.contains(&format!("statuses/{sha_b}")),
        "coalesced push B must not receive a pending or error status"
    );

    // 5. Manually cancelling wf-c skips the cooldown so push D admits immediately.
    {
        let mut h = lock(&shared).unwrap();
        let ended = now();
        let w = h
            .fleet
            .workflows_mut()
            .unwrap()
            .iter_mut()
            .find(|w| w["id"] == "wf-c")
            .unwrap();
        w["status"] = json!("cancelled");
        w["ended"] = json!(ended);
    }
    assert!(repository::step(&shared, &cfg, id_c, &mut row_c).unwrap());
    fs::write(&before_file, &sha_c).unwrap();
    fs::write(&tip_file, &sha_d).unwrap();
    let (id_d, mut row_d) = insert_push("sig-d", "wf-d", &sha_c, &sha_d);
    assert!(!repository::step(&shared, &cfg, id_d, &mut row_d).unwrap());
    assert_eq!(row_d["admitted"], true);
    assert_eq!(row_d["assigned"], true);

    // 6. Pull requests still supersede and cancel in-progress PR runs even when on.push disables cancel.
    let sha_p1 = "1".repeat(40);
    let sha_p2 = "2".repeat(40);
    let insert_pr = |sig: &str, id: &str, sha: &str| -> (i64, V) {
        let row = json!({"id": id, "event": "pull_request", "sender": "dev", "receivedAt": iso(), "number": 7, "sha": sha, "closed": false});
        let h = lock(&shared).unwrap();
        repository::insert(&h.store.db, &cfg, sig, &row).unwrap();
        let rowid: i64 = h
            .store
            .db
            .query_row(
                "SELECT rowid FROM repository_events WHERE repo=1 AND signature=?",
                [sig],
                |r| r.get(0),
            )
            .unwrap();
        (rowid, row)
    };
    fs::write(&before_file, &sha_d).unwrap();
    fs::write(&tip_file, &sha_p1).unwrap();
    let (id_p1, mut row_p1) = insert_pr("sig-p1", "wf-p1", &sha_p1);
    assert!(!repository::step(&shared, &cfg, id_p1, &mut row_p1).unwrap());
    assert_eq!(
        lock(&shared)
            .unwrap()
            .fleet
            .workflow_by_id(&json!("wf-p1"))
            .unwrap()["status"],
        "running"
    );
    fs::write(&tip_file, &sha_p2).unwrap();
    let (id_p2, mut row_p2) = insert_pr("sig-p2", "wf-p2", &sha_p2);
    assert!(!repository::step(&shared, &cfg, id_p2, &mut row_p2).unwrap());
    assert_eq!(
        lock(&shared)
            .unwrap()
            .fleet
            .workflow_by_id(&json!("wf-p1"))
            .unwrap()["status"],
        "cancelled"
    );
    assert_eq!(
        lock(&shared)
            .unwrap()
            .fleet
            .workflow_by_id(&json!("wf-p2"))
            .unwrap()["status"],
        "running"
    );
}

#[cfg(unix)]
#[test]
fn a_push_is_compared_with_the_last_revision_that_passed() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let gh = dir.path().join("gh");
    fs::write(
        &gh,
        r#"#!/bin/sh
set -eu
here="$(dirname "$0")"
for route; do :; done
case "$*" in *--input*) cat >> "$here/statuses"; echo >> "$here/statuses"; echo '{}'; exit 0;; esac
tip="$(cat "$here/tip")"; before="$(cat "$here/before")"
case "$route" in
  */git/ref/heads/main) printf '{"object":{"sha":"%s"}}' "$tip" ;;
  */activity*) printf '[{"ref":"refs/heads/main","before":"%s","after":"%s","activity_type":"push","actor":{"login":"dev"}}]' "$before" "$tip" ;;
  */permission) echo '{"permission":"write","user":{"login":"dev"}}' ;;
  */compare/*)
    base="${route##*/compare/}"; base="${base%%...*}"
    echo "$base" >> "$here/compared"
    printf '{"status":"ahead","base_commit":{"sha":"%s"},"merge_base_commit":{"sha":"%s"},"files":[{"filename":"docs/a","status":"modified"}]}' "$base" "$base" ;;
  *) echo "no route $route" >&2; exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    let mut hub = Hub::open(json!({"db":":memory:",
        "devices":{"pc":{"cpu":8,"ram":16,"disk":20,"repositoryIds":[1]}}}))
    .unwrap();
    init(&hub.store.db).unwrap();
    let online =
        json!({"workflowVersion":1,"arch":"x64","repositoryIds":[1],"capabilities":{"version":2}});
    hub.fleet.report("pc", &online, "").unwrap();
    let cfg = json!({"id":1,"repo":"org/repo","secret":"s","gh":gh,"lanes":{"core":["^src/"],"docs":["^docs/"]}});
    let shared: Shared = Arc::new(Mutex::new(hub));
    let sha = |c: &str| c.repeat(40);
    let push = |id: &str, before: &str, after: &str| -> (i64, V) {
        fs::write(dir.path().join("before"), sha(before)).unwrap();
        fs::write(dir.path().join("tip"), sha(after)).unwrap();
        let mut row = json!({"id":id,"event":"push","sender":"dev","number":0,"sha":sha(after),"base":sha(before)});
        let rowid = {
            let h = lock(&shared).unwrap();
            repository::insert(&h.store.db, &cfg, id, &row).unwrap();
            h.store.db.last_insert_rowid()
        };
        assert!(!repository::step(&shared, &cfg, rowid, &mut row).unwrap());
        (rowid, row)
    };
    let end = |id: &str, status: &str| {
        let mut h = lock(&shared).unwrap();
        let ended = serde_json::from_value(json!(status)).unwrap();
        for j in h
            .fleet
            .jobs_mut()
            .iter_mut()
            .filter(|j| j.spec.step.workflow.as_deref() == Some(id))
        {
            j.end(ended, now());
        }
        let w = h.fleet.workflow_mut(&json!(id)).unwrap();
        w["status"] = json!(status);
        w["ended"] = json!(now());
    };
    let compared = || fs::read_to_string(dir.path().join("compared")).unwrap_or_default();

    // Nothing has passed yet, so the first push runs every lane.
    let (first, mut a) = push("a", "0", "a");
    assert_eq!(a["lanes"], json!(["core", "docs"]));
    assert_eq!(compared(), "");
    end("a", "succeeded");
    assert!(repository::step(&shared, &cfg, first, &mut a).unwrap());

    // The second push fails, and the third must still cover what it changed.
    let (_, b) = push("b", "a", "b");
    assert_eq!(b["lanes"], json!(["docs"]));
    end("b", "failed");
    push("c", "b", "c");
    // The fourth supersedes the third while that one is still running.
    push("d", "c", "d");
    let base_a = format!("{}\n", sha("a"));
    assert_eq!(compared(), base_a.repeat(3));

    // A run that passed counts even when the next push comes before its row is read.
    end("d", "succeeded");
    let (last, mut e) = push("e", "d", "e");
    assert!(compared().ends_with(&format!("{}\n", sha("d"))));

    // A pass that an older hub recorded says nothing about the runs before it.
    lock(&shared)
        .unwrap()
        .store
        .db
        .execute("UPDATE repository_refs SET tested='unknown'", [])
        .unwrap();
    end("e", "succeeded");
    assert!(repository::step(&shared, &cfg, last, &mut e).unwrap());
    let before = compared();
    let (_, f) = push("f", "e", "f");
    assert_eq!(f["lanes"], json!(["core", "docs"]));
    assert_eq!(compared(), before);
    end("f", "succeeded");
    let (last, mut g) = push("g", "f", "0");
    assert_eq!(g["lanes"], json!(["docs"]));

    // A pull request with the same head commit failed, and the commit says so.
    {
        let mut h = lock(&shared).unwrap();
        let failed = json!({"id":"pr","name":"PR #9","status":"failed","jobs":[],"ended":now()});
        h.fleet.workflows_mut().unwrap().insert(0, failed);
        let row = params!["pr", sha("0")];
        h.store
            .db
            .execute(
                "INSERT INTO repository_refs(repo,number,id,sha) VALUES (1,9,?,?)",
                row,
            )
            .unwrap();
    }
    end("g", "succeeded");
    assert!(repository::step(&shared, &cfg, last, &mut g).unwrap());
    let statuses = fs::read_to_string(dir.path().join("statuses")).unwrap();
    let said: V = serde_json::from_str(statuses.trim().lines().last().unwrap()).unwrap();
    assert_eq!(
        (&said["state"], &said["description"]),
        (&json!("failure"), &json!("PR #9 · failed"))
    );

    // GitHub may not show a push at once. It is looked at again, not dropped.
    fs::write(dir.path().join("tip"), sha("0")).unwrap();
    let mut early =
        json!({"id":"h","event":"push","sender":"dev","number":0,"sha":sha("1"),"base":sha("0")});
    let event_id = {
        let h = lock(&shared).unwrap();
        repository::insert(&h.store.db, &cfg, "early", &early).unwrap();
        h.store.db.last_insert_rowid()
    };
    assert!(repository::step(&shared, &cfg, event_id, &mut early).is_err());

    // New rules for the lanes make every lane run on code that passed under the old ones.
    let mut cfg = cfg.clone();
    cfg["lanes"]["core"] = json!(["^lib/"]);
    fs::write(dir.path().join("before"), sha("0")).unwrap();
    fs::write(dir.path().join("tip"), sha("1")).unwrap();
    assert!(!repository::step(&shared, &cfg, event_id, &mut early).unwrap());
    assert_eq!(early["lanes"], json!(["core", "docs"]));
}

#[cfg(unix)]
#[test]
fn the_nightly_waits_for_mains_own_verdict() {
    use scheduler::github::GateState;
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let gh = dir.path().join("gh");
    let answer = dir.path().join("answer");
    fs::write(&gh, format!("#!/bin/sh\nexec cat '{}'\n", answer.display())).unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();
    let (c, r) = (
        json!({"id":1,"repo":"org/repo","gh":gh,"requireMain":true}),
        json!({"sha":"a".repeat(40)}),
    );
    let status = |context: &str, state: &str| json!([{"context":context,"state":state}]);
    for (sha, statuses, expected) in [
        ("a", json!([]), GateState::Pending),
        ("a", status("Hydra nightly", "success"), GateState::Pending),
        ("a", status("Hydra CI", "pending"), GateState::Pending),
        ("a", status("Hydra CI", "success"), GateState::Pass),
        ("a", status("Hydra CI", "failure"), GateState::Fail),
        ("a", status("Hydra CI", "error"), GateState::Fail),
        ("b", status("Hydra CI", "success"), GateState::Fail),
    ] {
        let body = json!({"sha":sha.repeat(40),"statuses":statuses,
            "repository":{"id":1,"full_name":"org/repo","private":true}});
        fs::write(&answer, body.to_string()).unwrap();
        let gate = schedule::gate(&c, &r).unwrap();
        assert_eq!(
            std::mem::discriminant(&gate),
            std::mem::discriminant(&expected),
            "{body}"
        );
    }
}

#[test]
fn each_runner_enrollment_requires_the_named_private_repository_and_admin() {
    let name = "org/project";
    let mut repo = json!({"full_name":"Org/PROJECT","private":true,"permissions":{"admin":true}});
    assert!(runner_allowed(name, &repo, true));
    assert!(!runner_allowed("org/old-name", &repo, true));
    repo["private"] = json!(false);
    assert!(!runner_allowed(name, &repo, true));
    repo["private"] = json!(true);
    repo["permissions"] = V::Null;
    assert!(!runner_allowed(name, &repo, true));
    assert!(valid_repository_name("org/project.name"));
    for invalid in ["org/..", "org/", "org/project/other", "a?b/c"] {
        assert!(!valid_repository_name(invalid));
    }
}

#[test]
fn admission_rolls_back_reservations_checkpoint_policy_and_receipt_together() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cfg = json!({"db":dir.path().join("hub.db"),"devices":{"pc":{"cpu":1,"ram":1,"disk":3}}});
    let open = || -> Result<Shared> {
        let hub = Hub::open(cfg.clone())?;
        init(&hub.store.db)?;
        Ok(Arc::new(Mutex::new(hub)))
    };
    let mut shared = open()?;
    let mut row = json!({"id":"build","event":"push","number":0});
    let id = {
        let hub = lock(&shared)?;
        let db = &hub.store.db;
        db.execute(
            "INSERT INTO repository_refs(repo,number,id,cooldown_ms) VALUES(1,0,'build',0)",
            [],
        )?;
        repository::insert(db, &json!({"id":1}), "delivery", &row)?;
        db.last_insert_rowid()
    };
    let heartbeat =
        || json!({"id":"pc","body":{"executionVersion":1,"arch":"x64","workflowVersion":1}});
    let assign = |shared: &Shared, row: &mut V| {
        // Race a real worker report against placement while the receipt is
        // still uncommitted. It may see only the final, committed result.
        let (attempted, ready) = std::sync::mpsc::channel();
        let mut worker = None;
        let result =
            repository::assign(shared, id, row, Some((1, (false, 5000))), |fleet, event| {
                fleet.workflow(
                    json!({"name":"check","jobs":[{"key":"test","cpu":1,"ram":1,
                "os":"linux","command":"true","needs":[]}]}),
                    text(&event["id"]),
                )?;
                ensure!(fleet.jobs()[0].active(), "Job must be placed for this test");
                let hub = shared.clone();
                worker = Some(thread::spawn(move || -> Result<V> {
                    let blocked = hub.try_lock().is_err();
                    attempted.send(blocked)?;
                    let reply = lock(&hub)?.apply("report", heartbeat())?;
                    Ok(reply)
                }));
                assert!(ready.recv_timeout(Duration::from_secs(5))?);
                Ok(())
            });
        let reply = worker.unwrap().join().unwrap()?;
        assert_eq!(arr(&reply["jobs"]).len(), usize::from(result.is_ok()));
        result
    };
    let check_receipt = |h: &Hub, row: &V, cooldown: i64| -> Result<()> {
        let db = &h.store.db;
        let saved: String = db.query_row("SELECT body FROM repository_events", [], |r| r.get(0))?;
        let ms: i64 = db.query_row("SELECT cooldown_ms FROM repository_refs", [], |r| r.get(0))?;
        assert_eq!(saved, row.to_string());
        assert_eq!(ms, cooldown);
        Ok(())
    };
    for operation in [
        "INSERT ON fleet",
        "UPDATE ON repository_refs",
        "UPDATE ON repository_events",
    ] {
        lock(&shared)?.apply("report", heartbeat())?;
        lock(&shared)?.store.db.execute_batch(&format!(
            "CREATE TEMP TRIGGER fail BEFORE {operation} BEGIN SELECT RAISE(ABORT,'injected failure'); END;"
        ))?;
        assert!(assign(&shared, &mut row)
            .unwrap_err()
            .to_string()
            .contains("injected failure"));
        assert!(row.get("assigned").is_none());
        {
            let mut h = lock(&shared)?;
            h.store.db.execute_batch("DROP TRIGGER fail")?;
            assert!(h.fleet.jobs().is_empty() && h.fleet.workflows().is_empty());
            assert_eq!(h.apply("report", heartbeat())?["jobs"], json!([]));
        }
        drop(shared);
        shared = open()?;
        let h = lock(&shared)?;
        assert!(h.fleet.jobs().is_empty() && h.fleet.workflows().is_empty());
        check_receipt(&h, &row, 0)?;
    }
    lock(&shared)?.apply("report", heartbeat())?;
    assign(&shared, &mut row)?;
    assert_eq!(row["assigned"], true);
    drop(shared);
    let restarted = open()?;
    let mut h = lock(&restarted)?;
    check_receipt(&h, &row, 5000)?;
    assert_eq!(arr(&h.apply("report", heartbeat())?["jobs"]).len(), 1);
    Ok(())
}
