// Common executor contract tests and backend-specific lifecycle, cancellation,
// cleanup, recovery, and safety (no unapproved host shell) tests.
use super::*;
#[cfg(unix)]
use crate::util::json_digest;

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn test_harness(
    root: &Path,
    extra_cfg: Value,
) -> Result<(Value, Runtime, Services, metrics::Metrics)> {
    let mut cfg = json!({
        "node": "test-node",
        "root": root,
        "docker": "/bin/false",
        "args": [],
        "inferenceOnly": true
    });
    merge(&mut cfg, extra_cfg);
    let runtime = Runtime::new(&cfg)?;
    let services = Services::new(&cfg)?;
    let metrics = metrics::Metrics::new(&cfg);
    Ok((cfg, runtime, services, metrics))
}

#[cfg(unix)]
fn write_script(dir: &Path, name: &str, body: &str) -> Result<PathBuf> {
    let path = dir.join(name);
    crate::test_script::write_executable(&path, &format!("#!/bin/sh\nset -eu\n{body}\n"))?;
    Ok(path)
}

#[cfg(unix)]
fn wait_for_run(
    exec: &mut dyn Executor,
    id: &str,
    runs: &mut Value,
    predicate: impl Fn(&Value) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        exec.collect(runs);
        if predicate(&runs[id]) {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    exec.collect(runs);
    panic!("Timed out waiting for run {id}: {}", runs[id]);
}

#[test]
fn routing_partitions_all_job_kinds_and_never_routes_shell_to_host() {
    let docker = DockerExecutor::new();
    let tart = TartExecutor::new();
    let host = ApprovedHostExecutor::default();
    let all: [&dyn Executor; 3] = [&docker, &tart, &host];

    let cases = [
        (
            json!({"id": new_id(), "command": "uname -a"}),
            Backend::Container,
        ),
        (
            json!({"id": new_id(), "command": "rm -rf /", "volume": "w1"}),
            Backend::Container,
        ),
        (
            json!({"id": new_id(), "workflow": "wf", "command": "make"}),
            Backend::Container,
        ),
        (
            json!({"id": new_id(), "runner": "org/repo"}),
            Backend::Container,
        ),
        (
            json!({"id": new_id(), "os": "macos", "command": "sw_vers"}),
            Backend::Guest,
        ),
        (
            json!({"id": new_id(), "workflow": "wf", "os": "macos", "command": "xcodebuild"}),
            Backend::Guest,
        ),
        (
            json!({"id": new_id(), "profile": "abc"}),
            Backend::ApprovedHost,
        ),
        (
            json!({"id": new_id(), "profile": "abc", "os": "macos"}),
            Backend::ApprovedHost,
        ),
        (
            json!({"id": new_id(), "workflow": "wf", "repoId": 7, "lane": "build"}),
            Backend::ApprovedHost,
        ),
        (
            json!({"id": new_id(), "workflow": "wf", "sourceId": 7, "lane": "build"}),
            Backend::ApprovedHost,
        ),
    ];

    for (job, expected) in cases {
        let matching: Vec<_> = all
            .iter()
            .filter(|e| e.accepts(&job))
            .map(|e| e.kind())
            .collect();
        assert_eq!(matching, vec![expected], "job={job}");
        assert_eq!(route_job(&job, &Value::Null), Some(expected), "job={job}");
        // Terminal non-host runs are skipped; host runs still route to host (where
        // scheduler::worker_result no-ops once non-null).
        for field in ["exit", "error", "incompatible"] {
            let terminal = json!({ field: 0 });
            let expected_terminal = if expected == Backend::ApprovedHost {
                Some(Backend::ApprovedHost)
            } else {
                None
            };
            assert_eq!(
                route_job(&job, &terminal),
                expected_terminal,
                "field={field}, job={job}"
            );
        }
    }
}

#[test]
fn approved_host_refuses_unapproved_shell_step_and_runner_jobs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (cfg, mut runtime, mut services, mut metrics) = test_harness(tmp.path(), json!({}))?;
    let profiles = json!([]);
    let mut ctx = ExecContext {
        cfg: &cfg,
        profiles: &profiles,
        runtime: &mut runtime,
        services: &mut services,
        metrics: &mut metrics,
    };
    let mut host = ApprovedHostExecutor::default();
    let pwned = tmp.path().join("pwned");
    let unapproved = [
        json!({"id": new_id(), "status": "running", "command": format!("touch {}", pwned.display())}),
        json!({"id": new_id(), "status": "running", "workflow": "w", "command": format!("touch {}", pwned.display())}),
        json!({"id": new_id(), "status": "running", "runner": "org/repo"}),
    ];

    for job in unapproved {
        let assignment = Assignment::from_job(tmp.path(), &job)?;
        let mut run = Value::Null;
        assert!(!host.accepts(&job));
        assert!(host
            .reconcile(&mut ctx, &assignment, &job, &mut run)
            .is_err());
        assert!(host.cancel(&mut ctx, &assignment, &job, &mut run).is_err());
        assert!(!assignment.marker.exists());
        assert!(!host.owns(&assignment.id));
        assert!(!pwned.exists());
    }
    Ok(())
}

/// Shared contract assertions exercised against Docker, Tart, and ApprovedHost.
#[cfg(unix)]
fn assert_common_executor_contract(
    exec: &mut dyn Executor,
    root: &Path,
    ctx: &mut ExecContext<'_>,
    valid_job: impl Fn(&str) -> Value,
    foreign_job: Value,
) -> Result<()> {
    // 1. Admission rejects foreign jobs without touching marker or ownership.
    let foreign_assignment = Assignment::from_job(root, &foreign_job)?;
    assert!(!exec.accepts(&foreign_job));
    let mut foreign_run = Value::Null;
    assert!(exec
        .reconcile(ctx, &foreign_assignment, &foreign_job, &mut foreign_run)
        .is_err());
    assert!(!foreign_assignment.marker.exists());
    assert!(!exec.owns(&foreign_assignment.id));

    // 2. Cancelling an unstarted assignment succeeds with exit 137 and leaves no live work.
    let cancel_id = new_id();
    let cancel_job = valid_job(&cancel_id);
    assert!(exec.accepts(&cancel_job));
    let cancel_assignment = Assignment::from_job(root, &cancel_job)?;
    let mut cancel_run = Value::Null;
    let status = exec.cancel(ctx, &cancel_assignment, &cancel_job, &mut cancel_run)?;
    assert_eq!(status, ReconcileStatus::Active);
    if exec.kind() == Backend::ApprovedHost {
        let mut runs = json!({ &cancel_id: cancel_run });
        wait_for_run(exec, &cancel_id, &mut runs, |r| !r["exit"].is_null());
        cancel_run = runs[&cancel_id].take();
    }
    assert_eq!(cancel_run["exit"], 137, "kind={:?}", exec.kind());

    // 3. Recovery from an existing assignment marker reports an interruption error
    //    instead of re-executing.
    let recover_id = new_id();
    let recover_job = valid_job(&recover_id);
    let recover_assignment = Assignment::from_job(root, &recover_job)?;
    claim(&recover_assignment.marker)?;
    let mut recover_run = Value::Null;
    let status = exec.reconcile(ctx, &recover_assignment, &recover_job, &mut recover_run)?;
    assert_eq!(status, ReconcileStatus::Active);
    if exec.kind() == Backend::ApprovedHost {
        let mut runs = json!({ &recover_id: recover_run });
        wait_for_run(exec, &recover_id, &mut runs, |r| !r["error"].is_null());
        recover_run = runs[&recover_id].take();
    }
    assert!(
        recover_run["error"].is_string(),
        "expected interruption error for {:?}, got {recover_run}",
        exec.kind()
    );

    // 4. Cleanup clears ownership and removes the assignment marker.
    assert!(matches!(
        exec.cleanup(ctx, &recover_assignment),
        CleanupStatus::Cleaned(_)
    ));
    assert!(!exec.owns(&recover_id));
    assert!(!recover_assignment.marker.exists());
    assert!(matches!(
        exec.cleanup(ctx, &cancel_assignment),
        CleanupStatus::Cleaned(_)
    ));
    assert!(!exec.owns(&cancel_id));
    Ok(())
}

#[cfg(unix)]
#[test]
fn all_executors_satisfy_common_contract() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mock_docker = write_script(
        tmp.path(),
        "docker",
        r#"
case "$1" in
  ps) exit 0 ;;
  rm) echo "$3"; exit 0 ;;
  info) echo "x86_64"; exit 0 ;;
  *) exit 0 ;;
esac
"#,
    )?;
    let profile_spec = json!({"name": "noop", "args": ["-c", "echo ok"]});
    let profile_id = json_digest(&profile_spec);
    let profiles = json!([profile_spec]);

    let mock_tart = write_script(
        tmp.path(),
        "tart",
        r#"
case "$1" in
    list) exit 0 ;;
    get) echo '{"OS":"darwin","State":"stopped"}' ;;
    *) exit 1 ;;
esac
"#,
    )?;
    let (cfg, mut runtime, mut services, mut metrics) = test_harness(
        tmp.path(),
        json!({
            "docker": mock_docker,
            "tart":{"binary":mock_tart,"home":tmp.path(),"base":"base-macos"},
            "adapterExecutable": "/bin/sh"
        }),
    )?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while runtime.report()["capabilities"]["tart"].is_null() {
        ensure!(Instant::now() < deadline, "Tart recovery did not complete");
        thread::sleep(Duration::from_millis(20));
    }
    let mut ctx = ExecContext {
        cfg: &cfg,
        profiles: &profiles,
        runtime: &mut runtime,
        services: &mut services,
        metrics: &mut metrics,
    };

    let mut docker = DockerExecutor::new();
    assert_common_executor_contract(
        &mut docker,
        tmp.path(),
        &mut ctx,
        |id| json!({"id": id, "status": "running", "command": "echo hi", "ram": 1, "limit": 1}),
        json!({"id": new_id(), "status": "running", "os": "macos", "command": "echo hi"}),
    )?;

    let mut tart = TartExecutor::new();
    assert_common_executor_contract(
        &mut tart,
        tmp.path(),
        &mut ctx,
        |id| json!({"id": id, "status": "running", "os": "macos", "command": "echo hi"}),
        json!({"id": new_id(), "status": "running", "command": "echo hi"}),
    )?;

    let mut host = ApprovedHostExecutor::default();
    assert_common_executor_contract(
        &mut host,
        tmp.path(),
        &mut ctx,
        |id| json!({"id": id, "status": "running", "profile": profile_id}),
        json!({"id": new_id(), "status": "running", "command": "echo unapproved"}),
    )?;

    Ok(())
}

#[cfg(unix)]
#[test]
fn docker_executor_handles_recovery_cancel_cleanup_and_engine_loss() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let log = tmp.path().join("docker.log");
    let state_file = tmp.path().join("state");
    let mode_file = tmp.path().join("mode");
    fs::write(&state_file, "running")?;
    fs::write(&mode_file, "up")?;
    let mock_docker = write_script(
        tmp.path(),
        "docker",
        &format!(
            r#"
printf '%s\n' "$*" >> "{log}"
mode=$(cat "{mode}")
if [ "$mode" = "down" ]; then
  echo "Cannot connect to the Docker daemon" >&2
  exit 1
fi
case "$1" in
  info) echo "x86_64" ;;
  image) echo "linux/amd64" ;;
  ps)
    if [ "$2" = "-aq" ]; then
      if [ "$mode" = "absent" ]; then exit 0; fi
      echo "cid"
    else
      cat "{state}"
    fi
    ;;
  kill) echo "exited" > "{state}" ;;
  logs) echo "hello from container" ;;
  inspect) echo "0|2026-01-01T00:00:00Z|2026-01-01T00:00:01Z" ;;
  rm)
    if [ "$mode" = "absent" ]; then
      echo "No such container" >&2
      exit 1
    fi
    echo "$3"
    ;;
  *) exit 0 ;;
esac
"#,
            log = log.display(),
            mode = mode_file.display(),
            state = state_file.display(),
        ),
    )?;

    let (cfg, mut runtime, mut services, mut metrics) =
        test_harness(tmp.path(), json!({"docker": mock_docker}))?;
    let profiles = json!([]);
    let mut executors = Executors::new();

    // Platform recovery probe populates linux arch & runtime.
    let mut report = json!({});
    executors.recover(&cfg, &mut report);
    assert!(executors.docker_up());
    assert_eq!(report["linux"]["arch"], "x64");
    assert!(report["engineDown"].is_null());

    let mut ctx = ExecContext {
        cfg: &cfg,
        profiles: &profiles,
        runtime: &mut runtime,
        services: &mut services,
        metrics: &mut metrics,
    };

    // Cancel a running container -> invokes `docker kill`, then observes exit 0 on next poll.
    let id = new_id();
    let mut job =
        json!({"id": id, "status": "running", "command": "sleep 60", "ram": 1, "limit": 1});
    let mut runs = json!({});
    let observe = |executors: &mut Executors, ctx: &mut ExecContext, runs: &mut Value| {
        executors.dispatch_and_reconcile(tmp.path(), ctx, std::slice::from_ref(&job), runs)
    };
    // Recovered container. A failed report cannot replay the observation.
    observe(&mut executors, &mut ctx, &mut runs)?;
    assert_eq!(
        executors.observations(&mut runs, ctx.runtime)[&id]["running"],
        true
    );
    assert!(executors.observations(&mut runs, ctx.runtime)[&id]
        .get("running")
        .is_none());
    observe(&mut executors, &mut ctx, &mut runs)?;
    fs::write(&mode_file, "down")?;
    assert!(executors.mark_docker_lost(&cfg));
    let mut lost = json!({});
    executors.recover(&cfg, &mut lost);
    assert_eq!(lost["engineDown"], true);
    assert_eq!(fs::read_to_string(&state_file)?, "running");
    assert!(executors.observations(&mut runs, ctx.runtime)[&id]
        .get("running")
        .is_none());
    fs::write(&mode_file, "up")?;
    assert!(!executors.mark_docker_lost(&cfg));
    fs::write(&state_file, "paused")?;
    observe(&mut executors, &mut ctx, &mut runs)?;
    assert!(runs[&id].get("running").is_none());
    fs::write(&state_file, "running")?;
    observe(&mut executors, &mut ctx, &mut runs)?;
    assert_eq!(runs[&id]["running"], true);
    job["status"] = json!("cancelling");
    executors.dispatch_and_reconcile(
        tmp.path(),
        &mut ctx,
        std::slice::from_ref(&job),
        &mut runs,
    )?;
    let calls = fs::read_to_string(&log)?;
    assert!(calls.contains(&format!("kill hydra-j-{id}")), "{calls}");
    assert!(runs[&id]["exit"].is_null());
    assert!(runs[&id].get("running").is_none());

    // Container has now exited -> reconcile records exit code 0.
    executors.dispatch_and_reconcile(
        tmp.path(),
        &mut ctx,
        std::slice::from_ref(&job),
        &mut runs,
    )?;
    assert_eq!(runs[&id]["exit"], 0);
    assert!(runs[&id].get("running").is_none());
    assert!(executors.has_actionable_terminal(&runs));

    // Engine goes down before cleanup -> cleanup defers, retains run/marker, and
    // `has_actionable_terminal` quiets down for Docker while keeping non-Docker runs actionable.
    fs::write(&mode_file, "down")?;
    let mut cleaned = json!({});
    executors.sync_and_cleanup(tmp.path(), &mut ctx, &[], &mut runs, &mut cleaned)?;
    assert!(!executors.docker_up());
    assert!(!runs[&id].is_null());
    assert!(tmp.path().join(format!("hydra-j-{id}")).exists());
    assert!(!executors.has_actionable_terminal(&runs));

    // While engine is down, a new Docker job is deferred without creating a null entry in `runs`.
    let deferred_id = new_id();
    let deferred_job =
        json!({"id": deferred_id, "status": "running", "command": "true", "ram": 1, "limit": 1});
    executors.dispatch_and_reconcile(tmp.path(), &mut ctx, &[deferred_job], &mut runs)?;
    assert!(runs.as_object().unwrap().get(&deferred_id).is_none());

    // Engine comes back with container already gone (older daemon errors on `rm -f`,
    // `ps -aq` returns empty) -> cleanup succeeds and removes run & marker.
    fs::write(&mode_file, "absent")?;
    executors.mark_docker_lost(&cfg);
    assert!(executors.docker_up());
    executors.sync_and_cleanup(tmp.path(), &mut ctx, &[], &mut runs, &mut cleaned)?;
    assert!(runs.as_object().unwrap().is_empty());
    assert!(!tmp.path().join(format!("hydra-j-{id}")).exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn docker_reconcile_failure_latch_separates_job_errors_from_engine_loss() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let rm_flag = tmp.path().join("removed");
    let info_ok = tmp.path().join("info_ok");
    fs::write(&info_ok, "1")?;
    let mock_docker = write_script(
        tmp.path(),
        "docker",
        &format!(
            r#"
case "$1" in
  info)
    if [ -f "{info_ok}" ]; then echo "x86_64"; exit 0; fi
    exit 1
    ;;
  rm)
    if [ ! -f "{rm_flag}" ]; then touch "{rm_flag}"; exit 1; fi
    echo "$3"
    exit 0
    ;;
  *)
    echo "job-specific failure" >&2
    exit 1
    ;;
esac
"#,
            info_ok = info_ok.display(),
            rm_flag = rm_flag.display(),
        ),
    )?;

    let (cfg, mut runtime, mut services, mut metrics) =
        test_harness(tmp.path(), json!({"docker": mock_docker}))?;
    let profiles = json!([]);
    let mut ctx = ExecContext {
        cfg: &cfg,
        profiles: &profiles,
        runtime: &mut runtime,
        services: &mut services,
        metrics: &mut metrics,
    };

    let mut docker = DockerExecutor::new();
    let id = new_id();
    let job = json!({"id": id, "status": "running", "command": "true", "ram": 1, "limit": 1});
    let assignment = Assignment::from_job(tmp.path(), &job)?;
    let mut run = Value::Null;

    // Strikes 1 and 2 increment `failures` without setting terminal `error` or removing.
    assert_eq!(
        reconcile_with_latch(&mut docker, &mut ctx, &assignment, &job, &mut run),
        ReconcileStatus::Active
    );
    assert_eq!(run["failures"], 1);
    assert!(run["error"].is_null());
    assert!(!rm_flag.exists());

    assert_eq!(
        reconcile_with_latch(&mut docker, &mut ctx, &assignment, &job, &mut run),
        ReconcileStatus::Active
    );
    assert_eq!(run["failures"], 2);
    assert!(run["error"].is_null());

    // Engine loss does NOT trigger strike 3 or terminal error.
    fs::remove_file(&info_ok)?;
    assert_eq!(
        reconcile_with_latch(&mut docker, &mut ctx, &assignment, &job, &mut run),
        ReconcileStatus::Deferred
    );
    assert_eq!(run["failures"], 2);
    assert!(run["error"].is_null());
    assert!(!docker.available());

    // The daemon is back but its first removal and absence check both fail.
    fs::write(&info_ok, "1")?;
    assert!(!docker.mark_lost(&cfg));
    assert_eq!(
        reconcile_with_latch(&mut docker, &mut ctx, &assignment, &job, &mut run),
        ReconcileStatus::Active
    );
    assert_eq!(run["failures"], 3);
    assert!(rm_flag.exists());
    assert!(run["error"].is_null());
    reconcile_with_latch(&mut docker, &mut ctx, &assignment, &job, &mut run);
    assert_eq!(run["failures"], 4);
    assert!(s(&run["error"]).contains("Could not run assignment:"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn approved_host_runs_pinned_profile_and_isolates_sibling_cleanup() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ok_profile = json!({"name": "verify", "args": ["-c", "echo approved-output"]});
    let ok_id = json_digest(&ok_profile);
    let slow_profile = json!({"name": "slow", "args": ["-c", "sleep 2; echo slow-done"]});
    let slow_id = json_digest(&slow_profile);
    let profiles = json!([ok_profile, slow_profile]);

    let (cfg, mut runtime, mut services, mut metrics) =
        test_harness(tmp.path(), json!({"adapterExecutable": "/bin/sh"}))?;
    let mut ctx = ExecContext {
        cfg: &cfg,
        profiles: &profiles,
        runtime: &mut runtime,
        services: &mut services,
        metrics: &mut metrics,
    };

    let mut executors = Executors::new();
    let mut runs = json!({});

    // Unpinned profile digest with an injected `command` must fail without running `command`.
    let pwned = tmp.path().join("pwned-profile");
    let bad_id = new_id();
    let bad_job = json!({
        "id": bad_id,
        "status": "running",
        "profile": "wrong-digest",
        "command": format!("touch {}", pwned.display())
    });
    let good_id = new_id();
    let good_job = json!({"id": good_id, "status": "running", "profile": ok_id});
    let sibling_id = new_id();
    let sibling_job = json!({"id": sibling_id, "status": "running", "profile": slow_id});

    let active_jobs = vec![bad_job, good_job.clone(), sibling_job.clone()];
    executors.dispatch_and_reconcile(tmp.path(), &mut ctx, &active_jobs, &mut runs)?;

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        executors.collect(&mut runs);
        if !runs[&bad_id]["error"].is_null()
            && !runs[&good_id]["exit"].is_null()
            && runs[&sibling_id]["running"] == true
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    executors.collect(&mut runs);
    assert!(runs[&bad_id]["error"].is_string());
    assert!(runs[&bad_id].get("running").is_none());
    assert!(runs[&good_id].get("running").is_none());
    assert_eq!(runs[&sibling_id]["running"], true);
    assert!(!pwned.exists());
    assert_eq!(runs[&good_id]["exit"], 0);
    assert!(s(&runs[&good_id]["log"]).contains("approved-output"));

    // Dropping `bad_id` and `good_id` cleans up their markers while keeping `sibling_id` alive.
    let mut cleaned = json!({});
    executors.sync_and_cleanup(
        tmp.path(),
        &mut ctx,
        std::slice::from_ref(&sibling_job),
        &mut runs,
        &mut cleaned,
    )?;
    assert!(runs.as_object().unwrap().get(&bad_id).is_none());
    assert!(runs.as_object().unwrap().get(&good_id).is_none());
    assert!(!tmp.path().join(format!("hydra-j-{good_id}")).exists());
    assert!(!runs[&sibling_id].is_null());
    assert!(tmp.path().join(format!("hydra-j-{sibling_id}")).exists());

    // Final cleanup removes sibling marker.
    executors.sync_and_cleanup(tmp.path(), &mut ctx, &[], &mut runs, &mut cleaned)?;
    assert!(runs.as_object().unwrap().is_empty());
    assert!(!tmp.path().join(format!("hydra-j-{sibling_id}")).exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn tart_executor_waits_for_recovery_and_cleans_up_orphaned_guests() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let deleted = tmp.path().join("deleted");
    let hold = tmp.path().join("hold");
    fs::write(&hold, "1")?;

    // Compute the worker's Tart VM prefix the same way accelerator::tart does.
    use sha2::{Digest, Sha256};
    let hash = hex::encode(Sha256::digest(tmp.path().to_str().unwrap().as_bytes()));
    let orphan = format!("hj-{}-a1b2c3d4e5f6", &hash[..8]);
    let mock_tart = write_script(
        tmp.path(),
        "tart",
        &format!(
            r#"
case "$1" in
  list)
    while [ -f "{hold}" ]; do sleep 0.05; done
    echo "base-macos"
    echo "{orphan}"
    ;;
  stop) exit 0 ;;
  delete)
    echo "$2" >> "{deleted}"
    exit 0
    ;;
  get)
    echo '{{"OS":"darwin","State":"stopped"}}'
    ;;
  *) exit 0 ;;
esac
"#,
            hold = hold.display(),
            orphan = orphan,
            deleted = deleted.display(),
        ),
    )?;

    let (cfg, mut runtime, mut services, mut metrics) = test_harness(
        tmp.path(),
        json!({
            "tart": {
                "binary": mock_tart,
                "home": tmp.path(),
                "base": "base-macos"
            }
        }),
    )?;
    let profiles = json!([]);
    let mut ctx = ExecContext {
        cfg: &cfg,
        profiles: &profiles,
        runtime: &mut runtime,
        services: &mut services,
        metrics: &mut metrics,
    };

    let mut tart = TartExecutor::new();
    let id = new_id();
    let job = json!({"id": id, "status": "running", "os": "macos", "command": "true"});
    let assignment = Assignment::from_job(tmp.path(), &job)?;
    let mut run = Value::Null;

    // While background Tart recovery is still running, reconcile waits without spawning.
    let status = tart.reconcile(&mut ctx, &assignment, &job, &mut run)?;
    assert_eq!(status, ReconcileStatus::Active);
    assert!(s(&run["log"]).contains("Removing guests of the previous worker"));
    assert!(!assignment.marker.exists());

    claim(&assignment.marker)?;
    tart.reconcile(&mut ctx, &assignment, &job, &mut run)?;
    assert!(run["error"].is_null());
    tart.cancel(&mut ctx, &assignment, &job, &mut run)?;
    assert!(run["exit"].is_null() && run["error"].is_null());
    assert!(assignment.marker.exists());

    // Release recovery and verify the orphaned guest VM was deleted (and base-macos preserved).
    fs::remove_file(&hold)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !deleted.exists() {
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(fs::read_to_string(&deleted)?.trim(), orphan);

    while run["exit"].is_null() {
        ensure!(
            Instant::now() < deadline,
            "Tart stop was never acknowledged"
        );
        tart.cancel(&mut ctx, &assignment, &job, &mut run)?;
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(run["exit"], 137);
    // Cleanup removes any marker and clears ownership.
    assert_eq!(
        tart.cleanup(&mut ctx, &assignment),
        CleanupStatus::Cleaned(None)
    );
    assert!(!tart.owns(&id));
    assert!(!assignment.marker.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn other_executors_continue_while_docker_engine_is_down() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ok_profile = json!({"name": "check", "args": ["-c", "echo host-ok"]});
    let ok_id = json_digest(&ok_profile);
    let profiles = json!([ok_profile]);

    // A nonzero status makes Docker unreachable regardless of the diagnostic.
    let failing_docker = write_script(tmp.path(), "docker-down", "exit 1")?;
    let (cfg, mut runtime, mut services, mut metrics) = test_harness(
        tmp.path(),
        json!({"docker": failing_docker, "adapterExecutable": "/bin/sh"}),
    )?;
    let mut executors = Executors::new();
    let mut report = json!({});
    executors.recover(&cfg, &mut report);
    assert!(!executors.docker_up());
    assert_eq!(report["engineDown"], true);
    assert!(report["linuxError"].is_string());

    let mut ctx = ExecContext {
        cfg: &cfg,
        profiles: &profiles,
        runtime: &mut runtime,
        services: &mut services,
        metrics: &mut metrics,
    };

    let docker_id = new_id();
    let tart_id = new_id();
    let host_id = new_id();
    let jobs = vec![
        json!({"id": docker_id, "status": "running", "command": "echo linux", "ram": 1, "limit": 1}),
        json!({"id": tart_id, "status": "cancelling", "os": "macos", "command": "echo mac"}),
        json!({"id": host_id, "status": "running", "profile": ok_id}),
    ];
    let mut runs = json!({});
    executors.dispatch_and_reconcile(tmp.path(), &mut ctx, &jobs, &mut runs)?;

    // Docker job was deferred without inserting into `runs`; Tart & ApprovedHost ran.
    assert!(runs.as_object().unwrap().get(&docker_id).is_none());
    assert_eq!(runs[&tart_id]["exit"], 137);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        executors.collect(&mut runs);
        if !runs[&host_id]["exit"].is_null() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    executors.collect(&mut runs);
    assert_eq!(runs[&host_id]["exit"], 0);
    assert!(executors.has_actionable_terminal(&runs));

    // Removing Tart configuration cannot vouch for a marked guest.
    let marked = new_id();
    claim(&tmp.path().join(format!("hydra-j-{marked}")))?;
    let stop = json!({"id":marked, "os":"macos", "status":"cancelling"});
    executors.dispatch_and_reconcile(tmp.path(), &mut ctx, &[stop], &mut runs)?;
    assert!(runs[&marked]["exit"].is_null() && runs[&marked]["error"].is_null());
    assert!(s(&runs[&marked]["log"]).contains("Restore"));

    // Dropping Tart & ApprovedHost cleans them up even while Docker stays down.
    let mut cleaned = json!({});
    executors.sync_and_cleanup(tmp.path(), &mut ctx, &[], &mut runs, &mut cleaned)?;
    assert!(runs.as_object().unwrap().is_empty());
    Ok(())
}

#[cfg(unix)]
#[test]
fn failure_latch_clears_after_healthy_reconcile() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let fail_once = tmp.path().join("fail_once");
    fs::write(&fail_once, "1")?;
    let mock_docker = write_script(
        tmp.path(),
        "docker",
        &format!(
            r#"
case "$1" in
  info) echo "x86_64" ;;
  ps)
    if [ -f "{fail_once}" ]; then
      rm "{fail_once}"
      echo "transient error" >&2
      exit 1
    fi
    exit 0
    ;;
  *) exit 0 ;;
esac
"#,
            fail_once = fail_once.display(),
        ),
    )?;

    let (cfg, mut runtime, mut services, mut metrics) =
        test_harness(tmp.path(), json!({"docker": mock_docker}))?;
    let profiles = json!([]);
    let mut ctx = ExecContext {
        cfg: &cfg,
        profiles: &profiles,
        runtime: &mut runtime,
        services: &mut services,
        metrics: &mut metrics,
    };

    let mut docker = DockerExecutor::new();
    let id = new_id();
    let job = json!({"id": id, "status": "cancelling", "command": "true", "ram": 1, "limit": 1});
    let assignment = Assignment::from_job(tmp.path(), &job)?;
    let mut run = Value::Null;

    assert_eq!(
        reconcile_with_latch(&mut docker, &mut ctx, &assignment, &job, &mut run),
        ReconcileStatus::Active
    );
    assert_eq!(run["failures"], 1);
    assert!(run["error"].is_null());

    // Next healthy reconcile clears `failures` and completes cancellation.
    assert_eq!(
        reconcile_with_latch(&mut docker, &mut ctx, &assignment, &job, &mut run),
        ReconcileStatus::Active
    );
    assert!(run.as_object().unwrap().get("failures").is_none());
    assert_eq!(run["exit"], 137);
    Ok(())
}

#[cfg(unix)]
#[test]
fn retries_wait_for_service_endpoints_only_before_container_launch() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let state = tmp.path().join("state");
    let log = tmp.path().join("log");
    let docker = write_script(
        tmp.path(),
        "docker",
        &format!(
            r#"
printf '%s\n' "$1" >> "{}"
case "$1" in
  ps) cat "{}" ;;
  logs) echo running ;;
esac"#,
            log.display(),
            state.display()
        ),
    )?;
    let (cfg, mut runtime, mut services, mut metrics) =
        test_harness(tmp.path(), json!({"docker":docker}))?;
    let mut ctx = ExecContext {
        cfg: &cfg,
        profiles: &Value::Null,
        runtime: &mut runtime,
        services: &mut services,
        metrics: &mut metrics,
    };
    let mut executor = DockerExecutor::new();
    let id = new_id();
    let assignment = Assignment::new(tmp.path(), &id)?;
    let mut run = json!({});
    let mut job = json!({"id":id,"workflow":"flow","status":"running","command":"true",
        "limit":1,"ram":1,"delivered":true,"leases":{"a":"one","b":"two"},"endpoints":{}});
    // The original delivery can be lost. The restarted hub retains leases
    // but must get fresh credentials from both hosts.
    fs::write(&state, "")?;
    executor.reconcile(&mut ctx, &assignment, &job, &mut run)?;
    assert_eq!(run, json!({}));
    assert!(!ctx.services.busy());
    let endpoint = json!({"host":"100.65.0.1","port":12345,"token":"a".repeat(64)});
    job["endpoints"]["a"] = endpoint.clone();
    fs::write(&state, "created")?;
    executor.reconcile(&mut ctx, &assignment, &job, &mut run)?;
    assert!(!assignment.marker.exists());
    assert_eq!(fs::read_to_string(&log)?, "ps\nps\n");
    job["endpoints"]["b"] = endpoint;
    // While Docker was unreachable a persistent service could have reclaimed
    // the CPU borrowed by this job. Recovery must not briefly run it.
    job["limit"] = json!(0);
    for previous in ["", "created"] {
        fs::write(&state, previous)?;
        executor.reconcile(&mut ctx, &assignment, &job, &mut run)?;
        assert!(!assignment.marker.exists());
        assert!(!ctx.services.busy());
    }
    assert_eq!(fs::read_to_string(&log)?, "ps\nps\nps\nps\n");
    job["limit"] = json!(1);
    executor.reconcile(&mut ctx, &assignment, &job, &mut run)?;
    assert!(assignment.marker.exists());
    assert!(run.get("running").is_none());
    // A subsequent restart must neither replay nor drop the live container.
    job["endpoints"] = json!({});
    fs::write(&state, "running")?;
    executor.reconcile(&mut ctx, &assignment, &job, &mut run)?;
    assert_eq!(run["running"], true);
    job["status"] = json!("cancelling");
    executor.reconcile(&mut ctx, &assignment, &job, &mut run)?;
    let calls = fs::read_to_string(&log)?;
    assert_eq!(calls.lines().filter(|&c| c == "start").count(), 1);
    assert!(calls.lines().any(|c| c == "kill"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn restart_reclaims_only_local_stopped_jobs_no_longer_offered() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let [active, foreign, invalid, link, stuck, gone, done, short] =
        std::array::from_fn::<_, 8, _>(|_| Assignment::new(root, &new_id()).unwrap());
    for job in [&active, &stuck, &gone, &done, &short] {
        claim(&job.marker)?;
    }
    // A previously busy Actions runner has the same ownership marker plus
    // a durable claim. Its container must be stopped before recovery.
    fs::write(&done.marker, b"assigned\nbusy")?;
    fs::write(&invalid.marker, "unknown!")?;
    std::os::unix::fs::symlink(&done.marker, &link.marker)?;
    let mut rows = String::new();
    for (index, job) in [&active, &foreign, &invalid, &link, &stuck, &gone, &done]
        .iter()
        .enumerate()
    {
        rows.push_str(&format!("{} {}\n", index.to_string().repeat(64), job.name));
    }
    rows.push_str(&format!("1234 {}\n", short.name));
    let script = write_script(
        root,
        "docker",
        r#"
test -e "$0.online" || exit 1
case "$1" in
  info) echo amd64 ;;
  ps)
    case "$*" in
      *label=hydra=job*status=created*status=exited*status=dead*) cat "$0.rows" ;;
      *"-aq"*) if test -f "$0.stuck" && echo "$*" | grep -qF "$(cat "$0.stuck")"; then echo existing; fi ;;
      *) exit 1 ;;
    esac ;;
  rm)
    test "$#" -eq 2
    case "$2" in
      4*|5*) exit 1 ;;
    esac
    echo "$2" >> "$0.cleaned"
    ;;
  *) exit 1 ;;
esac
"#,
    )?;
    let cfg = json!({"docker":script, "args":[]});
    let jobs = [json!({"id":active.id})];
    let mut executor = DockerExecutor::new();
    assert!(executor.recover_stopped(&cfg, root, &jobs).is_err());
    assert!(!executor.available());
    fs::write(root.join("docker.rows"), rows)?;
    fs::write(root.join("docker.online"), "")?;
    executor.recover_stopped(&cfg, root, &jobs)?;
    assert!(done.marker.exists());
    assert!(!executor.mark_lost(&cfg));
    fs::write(root.join("docker.stuck"), &stuck.name)?;
    assert!(executor.recover_stopped(&cfg, root, &jobs).is_err());
    assert!(stuck.marker.exists());
    assert!(!done.marker.exists() && !gone.marker.exists());
    assert!(active.marker.exists() && invalid.marker.exists() && short.marker.exists());
    assert!(link.marker.is_symlink());
    assert_eq!(
        fs::read_to_string(root.join("docker.cleaned"))?.trim(),
        "6".repeat(64)
    );
    fs::write(
        root.join("docker.rows"),
        format!("{} {}", "4".repeat(64), stuck.name),
    )?;
    fs::remove_file(root.join("docker.stuck"))?;
    executor.recover_stopped(&cfg, root, &jobs)?;
    assert!(!stuck.marker.exists());
    fs::remove_file(root.join("docker.rows"))?;
    executor.recover_stopped(&cfg, root, &jobs)?;
    Ok(())
}

#[cfg(unix)]
mod enrollment;
