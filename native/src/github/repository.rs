// Repository-scoped inbox, provenance checks and exact-revision workflow compilation.
use super::*;

pub(super) static WORKFLOW_FILE: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-][A-Za-z0-9._-]*\.ya?ml$").unwrap());

pub(super) fn validate(configs: &V) -> Result<()> {
    let file = &*WORKFLOW_FILE;
    let manual_key = Regex::new("^[a-z][a-z0-9-]{0,23}$")?;
    let workflow = |v: &V| {
        text(v)
            .strip_prefix(".hydra/")
            .is_some_and(|name| file.is_match(name))
    };
    let mut ids = HashSet::new();
    for c in configs.as_array().context("Invalid repositories")? {
        let has_push_policy = !c["pushPolicy"].is_null();
        let push_policy_ok = if has_push_policy {
            crate::workflow::parse_push_policy(&c["pushPolicy"], false).is_ok()
        } else {
            true
        };
        ensure!(
            scheduler::github::repo_config_valid(scheduler::github::RepoConfigCheck {
                has_id: positive(&c["id"]) && ids.insert(num(&c["id"])),
                has_repo: !text(&c["repo"]).is_empty(),
                has_secret: !text(&c["secret"]).is_empty(),
                has_workflow: !c["workflow"].is_null(),
                has_schedule: !c["schedule"].is_null(),
                has_lanes: c["lanes"].as_object().is_some_and(|v| !v.is_empty()),
                has_manual: !c["manual"].is_null(),
                has_hook: !c["hookId"].is_null(),
                has_pr_fallback: !c["prFallback"].is_null(),
                has_req_main: !c["requireMain"].is_null(),
                has_reporter: !arr(&c["reporter"]).is_empty(),
                has_push_policy,
                push_policy_ok,
            }),
            "Invalid repository"
        );
        ensure!(
            !text(&c["secret"]).is_empty() || c["lanes"].is_null(),
            "Missing repository secret"
        );
        if !c["workflow"].is_null() {
            ensure!(workflow(&c["workflow"]), "Invalid workflow path");
        }
        if !c["prFallback"].is_null() {
            ensure!(
                c["workflow"].is_string() && file.is_match(text(&c["prFallback"])),
                "Invalid PR fallback"
            );
        }
        if !c["schedule"].is_null() {
            ensure!(workflow(&c["schedule"]), "Invalid schedule");
        }
        if !c["requireMain"].is_null() {
            ensure!(
                c["schedule"].is_string() && c["workflow"].is_string() && c["requireMain"] == true,
                "Invalid schedule gate"
            );
        }
        if !c["manual"].is_null() {
            ensure!(
                !c["workflow"].is_null() || !c["lanes"].is_null(),
                "Manual workflows need an automatic workflow or lanes"
            );
            for (k, m) in c["manual"].as_object().context("Invalid manual map")? {
                ensure!(
                    manual_key.is_match(k)
                        && !text(&m["name"]).is_empty()
                        && workflow(&m["workflow"]),
                    "Invalid manual workflow"
                );
            }
        }
    }
    Ok(())
}

pub(super) fn insert(db: &Connection, c: &V, signature: &str, row: &V) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO repository_events(repo,signature,body) VALUES (?,?,?)",
        params![num(&c["id"]), signature, row.to_string()],
    )?;
    Ok(())
}
pub(super) fn accept(db: &Connection, c: &V, e: &V, event: &str, signature: &str) -> Result<()> {
    let sender = &e["sender"]["login"];
    let mut row = json!({"id":uid(),"event":event,"sender":sender,"receivedAt":iso()});
    match event {
        "workflow_job" => {
            let j = &e["workflow_job"];
            if e["action"] != "queued" || !positive(&j["id"]) || arr(&j["labels"]).len() != 1 {
                return Ok(());
            }
            let label = text(&j["labels"][0]);
            let re = Regex::new(r"^hydra-manual-([a-z][a-z0-9-]{0,23})-[1-9][0-9]*-[1-9][0-9]*$")?;
            let Some(m) = re.captures(label) else {
                return Ok(());
            };
            if c["manual"][&m[1]].is_null() {
                return Ok(());
            }
            row["job"] = j["id"].clone();
            row["key"] = json!(&m[1]);
            row["label"] = json!(label);
            row["event"] = json!("workflow_dispatch");
            return insert(db, c, &format!("manual-{}", j["id"]), &row);
        }
        "pull_request" => {
            let p = &e["pull_request"];
            if !matches!(
                text(&e["action"]),
                "opened" | "synchronize" | "reopened" | "ready_for_review" | "closed"
            ) || !same(c, &p["head"]["repo"])
                || !same(c, &p["base"]["repo"])
                || (!c["branch"].is_null() && p["head"]["ref"] != c["branch"])
            {
                return Ok(());
            }
            ensure!(
                positive(&p["number"]) && sha(&p["head"]["sha"]) && !text(sender).is_empty(),
                "Invalid pull request"
            );
            row["number"] = p["number"].clone();
            row["sha"] = p["head"]["sha"].clone();
            row["before"] = e["before"].clone();
            row["closed"] = json!(e["action"] == "closed");
        }
        "push" => {
            if c["branch"].is_string() || e["ref"] != "refs/heads/main" || e["deleted"] == true {
                return Ok(());
            }
            ensure!(
                sha(&e["before"]) && sha(&e["after"]) && !text(sender).is_empty(),
                "Invalid push"
            );
            row["number"] = json!(0);
            row["sha"] = e["after"].clone();
            row["base"] = e["before"].clone();
        }
        _ => return Ok(()),
    }
    insert(db, c, signature, &row)
}

fn changed(c: &V, r: &V, count: Option<u64>, tested: Option<&str>) -> Result<Vec<V>> {
    if r["number"] == 0 {
        // A push is compared with the last tested revision, not with the one
        // before it, whose own checks may have failed or been cancelled.
        let base = tested.context("No tested revision")?;
        let diff = get(c, &format!("compare/{base}...{}", text(&r["sha"])))?;
        ensure!(
            diff["files"].is_array()
                && diff["status"] == "ahead"
                && diff["base_commit"]["sha"] == base
                && diff["merge_base_commit"]["sha"] == base
                && arr(&diff["files"]).len() < 300,
            "Incomplete diff"
        );
        return Ok(arr(&diff["files"]).to_vec());
    }
    let n = count.context("Incomplete diff")?;
    ensure!(n <= 3_000, "Incomplete diff");
    let mut files = Vec::new();
    for page in 1..=n.div_ceil(100) {
        let v = get(
            c,
            &format!("pulls/{}/files?per_page=100&page={page}", r["number"]),
        )?;
        files.extend_from_slice(arr(&v));
    }
    ensure!(files.len() as u64 == n, "Incomplete diff");
    Ok(files)
}
fn lanes(c: &V, files: Option<Vec<V>>) -> Vec<String> {
    let diff_complete = files.is_some();
    let entries_valid = files.as_ref().is_some_and(|f| {
        f.iter().all(|i| {
            !text(&i["filename"]).is_empty()
                && (i["status"] != "renamed" || !text(&i["previous_filename"]).is_empty())
        })
    });
    c["lanes"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(lane, rules)| {
            let (mut regex_valid, mut matched) = (true, false);
            if diff_complete && entries_valid {
                let f = files.as_ref().unwrap();
                for pattern in arr(rules) {
                    // A pattern unsupported by Rust must conservatively include its lane.
                    match Regex::new(text(pattern)) {
                        Ok(re) => {
                            if f.iter().any(|i| {
                                ["filename", "previous_filename"]
                                    .iter()
                                    .any(|k| i[*k].as_str().is_some_and(|p| re.is_match(p)))
                            }) {
                                matched = true;
                                break;
                            }
                        }
                        Err(_) => {
                            regex_valid = false;
                            break;
                        }
                    }
                }
            }
            scheduler::github::include_lane(diff_complete, entries_valid, regex_valid, matched)
                .then(|| lane.clone())
        })
        .collect()
}
enum Plan {
    Closed,
    Stale,
    Run(Vec<String>),
}
fn plan(c: &V, r: &mut V, tested: Option<&str>) -> Result<Plan> {
    let pr = positive(&r["number"]);
    let path = format!("pulls/{}", r["number"]);
    let mut count = None;
    if pr {
        let p = get(c, &path)?;
        if r["closed"] == true {
            return Ok(if p["state"] == "closed" {
                Plan::Closed
            } else {
                Plan::Stale
            });
        }
        ensure!(
            p["head"]["sha"] != r["before"],
            "GitHub still shows the revision before it"
        );
        if p["state"] != "open" || p["head"]["sha"] != r["sha"] {
            return Ok(Plan::Stale);
        }
        ensure!(
            same(c, &p["head"]["repo"])
                && same(c, &p["base"]["repo"])
                && (c["branch"].is_null() || p["head"]["ref"] == c["branch"])
                && !text(&p["user"]["login"]).is_empty(),
            "scope"
        );
        authorize(c, r, text(&p["head"]["ref"]), text(&p["user"]["login"]))?;
        ensure!(p["mergeable"] != false, "conflict");
        ensure!(
            sha(&p["base"]["sha"]) && sha(&p["merge_commit_sha"]),
            "merge"
        );
        let m = get(c, &format!("git/commits/{}", text(&p["merge_commit_sha"])))?;
        let parents = arr(&m["parents"]);
        ensure!(
            scheduler::github::merge_commit_valid(
                m["sha"] == p["merge_commit_sha"],
                u32::try_from(parents.len()).unwrap_or(u32::MAX),
                parents
                    .first()
                    .is_some_and(|x| x["sha"] == p["base"]["sha"]),
                parents.get(1).is_some_and(|x| x["sha"] == r["sha"]),
            ),
            "merge"
        );
        r["main"] = json!(p["base"]["ref"] == "main");
        r["base"] = p["base"]["sha"].clone();
        r["merge"] = m["sha"].clone();
        count = p["changed_files"].as_u64();
    } else {
        let tip = get(c, "git/ref/heads/main")?["object"]["sha"].take();
        ensure!(
            tip != r["base"],
            "GitHub still shows the revision before it"
        );
        if tip != r["sha"] {
            return Ok(Plan::Stale);
        }
        authorize(c, r, "main", text(&r["sender"]))?;
    }
    let selected = if c["workflow"].is_string() {
        vec![]
    } else {
        lanes(c, changed(c, r, count, tested).ok())
    };
    if pr {
        let p = get(c, &path)?;
        if p["state"] != "open" || p["head"]["sha"] != r["sha"] {
            return Ok(Plan::Stale);
        }
        ensure!(
            p["base"]["sha"] == r["base"] && p["merge_commit_sha"] == r["merge"],
            "merge"
        );
    }
    Ok(Plan::Run(selected))
}

pub(super) fn compile(c: &V, r: &V) -> Result<V> {
    let expected = match text(&r["event"]) {
        "workflow_dispatch" => &c["manual"][text(&r["key"])]["workflow"],
        "schedule" => &c["schedule"],
        _ => &c["workflow"],
    };
    let cfg_path_ok = expected.is_string();
    let row_path_eq = *expected == r["workflow"];
    ensure!(cfg_path_ok && row_path_eq, "Workflow changed");
    let revision = if r["merge"].is_null() {
        &r["sha"]
    } else {
        &r["merge"]
    };
    let rev_ok = sha(revision);
    let sha_ok = sha(&r["sha"]);
    ensure!(rev_ok && sha_ok, "Invalid revision");
    let file = get(
        c,
        &format!("contents/{}?ref={}", text(expected), text(revision)),
    )?;
    let size = if positive(&file["size"]) {
        u32::try_from(num(&file["size"])).unwrap_or(u32::MAX)
    } else {
        0
    };
    let bytes = B64.decode(
        text(&file["content"])
            .split_whitespace()
            .collect::<String>(),
    )?;
    let decoded_len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    ensure!(
        scheduler::github::workflow_file_valid(scheduler::github::WorkflowFileCheck {
            cfg_path_ok,
            row_path_eq,
            rev_ok,
            sha_ok,
            is_file: file["type"] == "file",
            resp_path_eq: file["path"] == *expected,
            is_b64: file["encoding"] == "base64",
            size,
            decoded_len,
        }),
        "Invalid workflow file"
    );
    let mut p = crate::workflow::parse(std::str::from_utf8(&bytes)?, &json!({"event":r["event"]}))?;
    for j in list(&mut p["jobs"])? {
        j["repo"] = c["repo"].clone();
        j["sourceId"] = c["id"].clone();
        for k in ["sha", "base", "merge", "number", "event", "receivedAt"] {
            if !r[k].is_null() {
                j[k] = r[k].clone();
            }
        }
        if !j["secrets"].is_null() {
            j["workflowPath"] = expected.clone();
        }
    }
    let name = if positive(&r["number"]) {
        format!("PR #{}", r["number"])
    } else {
        "main".into()
    };
    p["name"] = json!(format!(
        "{} · {name} · {} · {}",
        text(&c["repo"]),
        &text(&r["sha"])[..8],
        text(&p["name"])
    )
    .chars()
    .take(128)
    .collect::<String>());
    Ok(p)
}

fn submit(c: &V, r: &V, p: V, f: &mut Fleet) -> Result<()> {
    let has_fallback = c["prFallback"].is_string();
    let is_pr = positive(&r["number"]);
    let targets_main = r["main"] == true;
    let all_compatible = arr(&p["jobs"]).iter().all(|j| {
        j["localOnly"] == true
            && j["checkout"] == true
            && j["os"] == "linux"
            && arr(&j["needs"]).is_empty()
            && arr(&j["volumes"]).is_empty()
            && j["services"].as_object().is_none_or(|m| m.is_empty())
            && j["requires"]["gpuMemory"].is_null()
            && j["arch"].is_null()
            && j["device"].is_null()
    });
    let fits_locally = if has_fallback && is_pr && targets_main && all_compatible {
        let mut preview = f.clone();
        preview.overflow = None;
        preview.workflow(p.clone(), text(&r["id"])).is_ok()
            && preview
                .jobs()
                .iter()
                .filter(|j| j.spec.step.workflow.as_deref() == r["id"].as_str())
                .all(|j| j.state.status == Status::Running)
    } else {
        true
    };
    match scheduler::github::pr_submit_mode(
        has_fallback,
        is_pr,
        targets_main,
        all_compatible,
        fits_locally,
    ) {
        scheduler::github::PrSubmitMode::HostedPrFallback => {
            let field = |v: &V| v.as_str().map(str::to_owned);
            let (id, at) = (uid(), now());
            f.workflows_mut()?.insert(
                0,
                json!({"id":r["id"],"name":p["name"],"created":at,"status":"running","jobs":[id]}),
            );
            f.insert_job(Job {
                id,
                state: crate::job::Lifecycle {
                    created: Some(at),
                    placed_at: Some(at),
                    status: Status::Running,
                    ..Default::default()
                },
                spec: crate::job::JobSpec {
                    name: Some("PR checks · GitHub".into()),
                    command: Some("Run the approved pull request workflow".into()),
                    step: crate::job::WorkflowStep {
                        workflow: field(&r["id"]),
                        key: Some("hosted".into()),
                        needs: Some(vec![]),
                        ..Default::default()
                    },
                    budget: crate::job::Budget {
                        cpu: Some(1.),
                        ram: Some(1.),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                placement: crate::job::Placement {
                    device: HOSTED_ID.into(),
                    provider: Some(HOSTED_ID.to_owned()),
                    ..Default::default()
                },
                source: crate::job::Source {
                    repo: field(&c["repo"]),
                    source_id: c["id"].as_u64(),
                    checkout: Some(true),
                    sha: field(&r["sha"]),
                    base: field(&r["base"]),
                    merge: field(&r["merge"]),
                    number: r["number"].as_u64(),
                    event: field(&r["event"]),
                    received_at: field(&r["receivedAt"]),
                    ..Default::default()
                },
                other: [("prFallback".to_owned(), c["prFallback"].clone())]
                    .into_iter()
                    .collect(),
                ..Job::default()
            });
            Ok(())
        }
        scheduler::github::PrSubmitMode::LocalWorkflow => {
            f.workflow(p, text(&r["id"]))?;
            Ok(())
        }
    }
}

pub(super) fn save(db: &Connection, id: i64, r: &V, done: bool) -> Result<()> {
    db.execute(
        "UPDATE repository_events SET body=?,done=? WHERE rowid=?",
        params![r.to_string(), done, id],
    )?;
    Ok(())
}

// Report the assignment only after the inbox entry, push policy and actual
// workflow have committed together. process() saves r again on retry, so the
// caller's copy must also stay unassigned on any failure.
pub(super) fn assign(
    s: &Shared,
    id: i64,
    r: &mut V,
    policy: Option<(i64, (bool, u64))>,
    admit: impl FnOnce(&mut Fleet, &V) -> Result<()>,
) -> Result<()> {
    let mut assigned = r.clone();
    assigned["assigned"] = json!(true);
    lock(s)?.edit_fleet_with(
        |fleet| admit(fleet, r),
        |db| {
            if let Some((repo, (cancel_in_progress, cooldown_ms))) = policy {
                ensure!(db.execute(
                    "UPDATE repository_refs SET cancel_in_progress=?, cooldown_ms=? WHERE repo=? AND number=0 AND id=?",
                    params![i64::from(cancel_in_progress), i64::try_from(cooldown_ms)?, repo, text(&r["id"])],
                )? == 1, "Push superseded before assignment");
            }
            let saved = db.execute(
                "UPDATE repository_events SET body=? WHERE rowid=? AND done=0 AND json_extract(body,'$.id')=?",
                params![assigned.to_string(), id, text(&r["id"])],
            )?;
            ensure!(saved == 1, "Event no longer pending");
            Ok(())
        },
    )?;
    *r = assigned;
    Ok(())
}

// An earlier version may have persisted the workflow without its receipt.
// Reconcile that record without creating a second workflow.
pub(super) fn acknowledge(s: &Shared, id: i64, r: &mut V) -> Result<()> {
    if r["assigned"] != true {
        let mut assigned = r.clone();
        assigned["assigned"] = json!(true);
        save(&lock(s)?.store.db, id, &assigned, false)?;
        *r = assigned;
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct RefOwner {
    id: String,
    sha: String,
    base: String,
    cancel_in_progress: bool,
    cooldown_ms: u64,
    ended: u64,
    manual_cancelled: bool,
    tested: String,
    rules: String,
}
impl RefOwner {
    /// Nothing counts as tested once the rules that choose lanes have changed.
    fn tested(&self, fleet: &Fleet, rules: &str) -> &str {
        if self.tested == "unknown" || self.rules != rules {
            return "";
        }
        let passed = fleet
            .workflow_by_id(&json!(self.id))
            .is_some_and(|w| w["status"] == "succeeded");
        if passed {
            &self.sha
        } else {
            &self.tested
        }
    }
}

fn owner(db: &Connection, c: &V, r: &V) -> Result<Option<RefOwner>> {
    Ok(db
        .query_row(
            "SELECT id,sha,base,cancel_in_progress,cooldown_ms,ended,manual_cancelled,tested,rules FROM repository_refs WHERE repo=? AND number=?",
            params![num(&c["id"]), num(&r["number"])],
            |v| {
                Ok(RefOwner {
                    id: v.get(0)?,
                    sha: v.get(1)?,
                    base: v.get(2)?,
                    cancel_in_progress: v.get::<_, i64>(3)? != 0,
                    cooldown_ms: u64::try_from(v.get::<_, i64>(4)?.max(0)).unwrap_or(0),
                    ended: u64::try_from(v.get::<_, i64>(5)?.max(0)).unwrap_or(0),
                    manual_cancelled: v.get::<_, i64>(6)? != 0,
                    tested: v.get(7)?,
                    rules: v.get(8)?,
                })
            },
        )
        .optional()?)
}

fn prev_ref_state(
    fleet: &Fleet,
    prev: Option<&RefOwner>,
    is_push: bool,
    now_ms: u64,
) -> (bool, bool, u64) {
    let Some(prev) = prev else {
        return (false, true, 0);
    };
    let live = fleet.workflow_by_id(&json!(prev.id));
    let (prev_active, ended_ms, manual_cancelled) = match live {
        Some(w) if w["ended"].is_null() => (true, 0u64, false),
        Some(w) => (
            false,
            u64::try_from(num(&w["ended"]).max(0)).unwrap_or(0),
            w["status"] == "cancelled",
        ),
        None => (false, prev.ended, prev.manual_cancelled),
    };
    if !is_push {
        return (prev_active, true, 0);
    }
    let remaining_ms = scheduler::github::push_cooldown_remaining_ms(
        prev.cancel_in_progress,
        manual_cancelled,
        prev_active,
        ended_ms,
        prev.cooldown_ms,
        now_ms,
    );
    (prev_active, prev.cancel_in_progress, remaining_ms)
}

fn defer_until(prev_active: bool, remaining_ms: u64) -> i64 {
    let wait = if prev_active {
        3_000
    } else {
        i64::try_from(remaining_ms).unwrap_or(30_000).max(1)
    };
    now() + wait
}

fn configured_push_policy(v: &V, yaml_keys: bool) -> (bool, u64) {
    if v.is_null() {
        (true, 0)
    } else if yaml_keys {
        (
            v["cancelInProgress"].as_bool().unwrap_or(true),
            u64::try_from(num(&v["cooldownMs"]).max(0)).unwrap_or(0),
        )
    } else {
        crate::workflow::parse_push_policy(v, false).unwrap_or((true, 0))
    }
}

fn finish_superseded_pushes(db: &Connection, repo_id: i64, admitted_rowid: i64) -> Result<()> {
    let mut q = db.prepare(
        "SELECT rowid,body FROM repository_events WHERE repo=? AND done=0 AND rowid < ?",
    )?;
    let rows = q
        .query_map(params![repo_id, admitted_rowid], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (older_id, body) in rows {
        if let Ok(v) = serde_json::from_str::<V>(&body) {
            if v["event"] == "push" && v["admitted"] != true {
                db.execute(
                    "UPDATE repository_events SET done=1 WHERE rowid=?",
                    [older_id],
                )?;
            }
        }
    }
    Ok(())
}
fn publisher(db: &Connection, c: &V, r: &V) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT id FROM repository_status WHERE repo=? AND sha=?",
            params![num(&c["id"]), text(&r["sha"])],
            |v| v.get(0),
        )
        .optional()?)
}
pub(super) fn cancel(h: &mut Hub, id: &str) -> Result<()> {
    if h.fleet.active_workflow_is_cancellable(id) {
        h.edit_fleet(|fleet| fleet.cancel_workflow(id))?;
    }
    Ok(())
}
pub(super) fn outcome(w: &V) -> &'static str {
    match text(&w["status"]) {
        "succeeded" => "success",
        "failed" => "failure",
        _ => "error",
    }
}
pub(super) fn link(c: &V, r: &V) -> Option<String> {
    c["dashboard"]
        .as_str()
        .map(|d| format!("{d}/#workflow-{}", text(&r["id"])))
}
fn summary(w: &V, r: &V) -> String {
    let lanes = items(&r["lanes"]).join(", ");
    if lanes.is_empty() {
        return "No applicable checks".into();
    }
    format!(
        "Hydra {} · {lanes}",
        w["status"].as_str().unwrap_or("lost the workflow")
    )
}
/// Pull requests may share a head commit, which has one status for all of them.
/// It passes once every one of them has, and otherwise tells about one that
/// failed or is still running.
fn report(s: &Shared, c: &V, r: &V, status: &str, description: &str) -> Result<()> {
    let runs: Vec<V> = {
        let h = lock(s)?;
        let mut q = h
            .store
            .db
            .prepare("SELECT id FROM repository_refs WHERE repo=? AND sha=?")?;
        let ids = q
            .query_map(params![num(&c["id"]), text(&r["sha"])], |v| v.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        let mine = r["id"].as_str();
        if publisher(&h.store.db, c, r)?.as_deref() != mine
            && !ids.iter().any(|id| Some(id.as_str()) == mine)
        {
            return Ok(());
        }
        ids.iter()
            .filter(|id| Some(id.as_str()) != mine)
            .filter_map(|id| h.fleet.workflow_by_id(&json!(id)).cloned())
            .collect()
    };
    let url = (r["assigned"] == true).then(|| link(c, r)).flatten();
    let mut said = (status, description.to_owned(), url);
    let rank = |status: &str| match status {
        "success" => 0,
        "pending" => 1,
        _ => 2,
    };
    for w in &runs {
        let state = if w["ended"].is_null() {
            "pending"
        } else {
            outcome(w)
        };
        if rank(state) > rank(said.0) {
            said = (
                state,
                format!("{} · {}", text(&w["name"]), text(&w["status"])),
                link(c, w),
            );
        }
    }
    publish(c, r, "Hydra CI", said.0, &said.1, said.2.as_deref())
}
pub(super) fn step(s: &Shared, c: &V, id: i64, r: &mut V) -> Result<bool> {
    let is_push = r["number"] == 0;
    if r["admitted"] != true {
        let rules = json_digest(&c["lanes"]);
        let tested = {
            let h = lock(s)?;
            let previous = owner(&h.store.db, c, r)?;
            if is_push {
                let now_u64 = u64::try_from(now().max(0)).unwrap_or(0);
                let (prev_active, cancel_in_progress, remaining_ms) =
                    prev_ref_state(&h.fleet, previous.as_ref(), true, now_u64);
                let same_id = previous.as_ref().is_some_and(|p| p.id == text(&r["id"]));
                let same_rev = previous
                    .as_ref()
                    .is_some_and(|p| p.sha == text(&r["sha"]) && p.base == text(&r["base"]));
                if scheduler::github::push_should_defer_before_plan(
                    true,
                    previous.is_some(),
                    same_id,
                    same_rev,
                    cancel_in_progress,
                    prev_active,
                    remaining_ms > 0,
                ) {
                    r["next"] = json!(defer_until(prev_active, remaining_ms));
                    return Ok(false);
                }
            }
            previous
                .filter(|_| is_push && c["workflow"].is_null())
                .map(|p| p.tested(&h.fleet, &rules).to_owned())
                .filter(|sha| !sha.is_empty())
        };
        let selection = plan(c, r, tested.as_deref())?;
        let mut h = lock(s)?;
        let previous = owner(&h.store.db, c, r)?;
        let (is_stale, is_closed, lanes) = match selection {
            Plan::Stale => (true, false, vec![]),
            Plan::Closed => (false, true, vec![]),
            Plan::Run(l) => (false, false, l),
        };
        let tested = previous
            .as_ref()
            .map(|p| p.tested(&h.fleet, &rules).to_owned())
            .unwrap_or_default();
        let now_u64 = u64::try_from(now().max(0)).unwrap_or(0);
        let (prev_active, cancel_in_progress, remaining_ms) =
            prev_ref_state(&h.fleet, previous.as_ref(), is_push, now_u64);
        let same_id = previous.as_ref().is_some_and(|p| p.id == text(&r["id"]));
        let same_sha = previous.as_ref().is_some_and(|p| p.sha == text(&r["sha"]));
        let same_base = previous
            .as_ref()
            .is_some_and(|p| p.base == text(&r["base"]));
        match scheduler::github::repo_admit_ref(scheduler::github::RepoAdmitRefInput {
            is_stale,
            is_closed,
            has_prev: previous.is_some(),
            same_id,
            same_sha,
            same_base,
            prev_active,
            cancel_in_progress,
            cooldown_active: remaining_ms > 0,
        }) {
            scheduler::github::RefAdmitAction::FinishStale
            | scheduler::github::RefAdmitAction::DedupeSameRev => return Ok(true),
            scheduler::github::RefAdmitAction::Defer => {
                r["next"] = json!(defer_until(prev_active, remaining_ms));
                return Ok(false);
            }
            scheduler::github::RefAdmitAction::CancelDeleteClosed => {
                if let Some(prev) = previous {
                    cancel(&mut h, &prev.id)?;
                }
                h.store.db.execute(
                    "DELETE FROM repository_refs WHERE repo=? AND number=?",
                    params![num(&c["id"]), num(&r["number"])],
                )?;
                return Ok(true);
            }
            scheduler::github::RefAdmitAction::SupersedeAndAdmit => {
                if let Some(prev) = previous {
                    cancel(&mut h, &prev.id)?;
                }
            }
            scheduler::github::RefAdmitAction::AdmitFresh => {}
        }
        let (next_cancel, next_cooldown_ms) = if is_push && c["workflow"].is_null() {
            configured_push_policy(&c["pushPolicy"], false)
        } else {
            (true, 0)
        };
        let db = &h.store.db;
        db.execute(
            "INSERT OR REPLACE INTO repository_refs(repo,number,id,sha,base,cancel_in_progress,cooldown_ms,ended,manual_cancelled,tested,rules) VALUES (?,?,?,?,?,?,?,0,0,?,?)",
            params![
                num(&c["id"]),
                num(&r["number"]),
                text(&r["id"]),
                text(&r["sha"]),
                text(&r["base"]),
                i64::from(next_cancel),
                i64::try_from(next_cooldown_ms).unwrap_or(0),
                tested,
                rules,
            ],
        )?;
        db.execute(
            "INSERT OR REPLACE INTO repository_status VALUES (?,?,?)",
            params![num(&c["id"]), text(&r["sha"]), text(&r["id"])],
        )?;
        if is_push {
            finish_superseded_pushes(db, num(&c["id"]), id)?;
        }
        r["workflow"] = c["workflow"].clone();
        r["lanes"] = json!(lanes);
        r["admitted"] = json!(true);
        save(db, id, r, false)?;
    }
    let current = owner(&lock(s)?.store.db, c, r)?;
    if current.as_ref().map(|x| x.id.as_str()) != r["id"].as_str() {
        // The next push may be admitted before this row is looked at again. A
        // run that had already ended still gets its own result.
        let ended = lock(s)?
            .fleet
            .workflow_by_id(&r["id"])
            .filter(|w| !w["ended"].is_null() && w["status"] != "cancelled")
            .cloned();
        if let Some(w) = ended {
            report(s, c, r, outcome(&w), &summary(&w, r))?;
        } else {
            report(s, c, r, "error", "Hydra cancelled this revision")?;
        }
        return Ok(true);
    }
    if r["assigned"] != true {
        let exists = lock(s)?.fleet.workflow_by_id(&r["id"]).is_some();
        if !exists && r["failure"].is_null() {
            if r["workflow"].is_null() {
                let mut row = r.clone();
                row["repo"] = c["repo"].clone();
                row["repoId"] = c["id"].clone();
                assign(s, id, r, None, |fleet, _| fleet.repository(row).map(drop))?;
            } else {
                let mut loaded = false;
                let attempt = compile(c, r).and_then(|p| {
                    loaded = true;
                    let policy = if is_push {
                        Some(configured_push_policy(&p["pushPolicy"], true))
                    } else {
                        None
                    };
                    r["lanes"] = json!(arr(&p["jobs"])
                        .iter()
                        .map(|j| j["key"].clone())
                        .collect::<Vec<_>>());
                    assign(
                        s,
                        id,
                        r,
                        policy.map(|rules| (num(&c["id"]), rules)),
                        |fleet, event| submit(c, event, p, fleet),
                    )
                });
                if let Err(e) = attempt {
                    if num(&r["tries"]) < 4 {
                        return Err(e);
                    }
                    r["failure"] = json!(format!(
                        "Hydra could not {} {}: {e:#}",
                        if loaded {
                            "schedule jobs in"
                        } else {
                            "load or validate"
                        },
                        text(&r["workflow"])
                    ));
                    save(&lock(s)?.store.db, id, r, false)?;
                }
            }
        }
        if let Some(reason) = r["failure"].as_str() {
            report(s, c, r, "error", reason)?;
            return Ok(true);
        }
        acknowledge(s, id, r)?;
    }
    let run = lock(s)?.fleet.workflow_by_id(&r["id"]).cloned();
    if run.as_ref().is_none_or(|w| !w["ended"].is_null()) {
        let w = run.unwrap_or_default();
        if is_push {
            let ended_ms = w["ended"].as_i64().unwrap_or_else(now).max(0);
            let manual_cancelled = i64::from(w["status"] == "cancelled");
            lock(s)?.store.db.execute(
                "UPDATE repository_refs SET ended=?1, manual_cancelled=?2, tested=CASE WHEN ?3 AND tested<>'unknown' THEN sha ELSE tested END WHERE repo=?4 AND number=0 AND id=?5",
                params![
                    ended_ms,
                    manual_cancelled,
                    w["status"] == "succeeded",
                    num(&c["id"]),
                    text(&r["id"])
                ],
            )?;
        }
        report(s, c, r, outcome(&w), &summary(&w, r))?;
        return Ok(true);
    }
    if r["pending"] != true {
        let lanes = items(&r["lanes"]).join(", ");
        report(s, c, r, "pending", &format!("Hydra · {lanes}"))?;
        r["pending"] = json!(true);
    }
    Ok(false)
}
fn recover(s: &Shared, c: &V) -> Result<()> {
    let path = format!("hooks/{}/deliveries", c["hookId"]);
    let deliveries = get(c, &format!("{path}?per_page=100"))?;
    for d in arr(&deliveries) {
        let status = &d["status_code"];
        let status_code = status
            .as_u64()
            .map_or(200, |n| u32::try_from(n).unwrap_or(u32::MAX));
        let age_ms = when(&d["delivered_at"])
            .map(|t| u64::try_from((now() - t).max(0)).unwrap_or(0))
            .unwrap_or(0);
        let is_redelivery = d["redelivery"] == true;
        let id_valid = valid_id(&d["id"]);
        let has_redelivery = arr(&deliveries)
            .iter()
            .any(|r| r["redelivery"] == true && r["guid"] == d["guid"]);
        let id = id_str(&d["id"]);
        let already_retried = lock(s)?
            .store
            .db
            .query_row(
                "SELECT 1 FROM repository_retries WHERE repo=? AND delivery=?",
                params![num(&c["id"]), id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !scheduler::github::retry_webhook_delivery(scheduler::github::RetryDeliveryInput {
            is_redelivery,
            id_valid,
            status_null: status.is_null(),
            status_code,
            age_ms,
            has_redelivery,
            already_retried,
        }) {
            continue;
        }
        post(c, &format!("{path}/{id}/attempts"), json!({}))?;
        lock(s)?.store.db.execute(
            "INSERT OR IGNORE INTO repository_retries VALUES (?,?)",
            params![num(&c["id"]), id],
        )?;
    }
    Ok(())
}
fn process(s: &Shared, c: &V, id: i64) -> Result<()> {
    let body: Option<String> = lock(s)?
        .store
        .db
        .query_row(
            "SELECT body FROM repository_events WHERE rowid=? AND done=0",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(body) = body else { return Ok(()) };
    let mut r: V = serde_json::from_str(&body)?;
    if num(&r["next"]) > now() {
        return Ok(());
    }
    let result = match text(&r["event"]) {
        "workflow_dispatch" => schedule::manual(s, c, id, &mut r),
        "schedule" => schedule::step(s, c, id, &mut r),
        _ => step(s, c, id, &mut r),
    };
    let mut done = false;
    match result {
        Ok(v) => done = v,
        Err(e) => {
            let tries = num(&r["tries"]) + 1;
            let tries_u32 = u32::try_from(tries.max(0)).unwrap_or(u32::MAX);
            r["tries"] = json!(tries);
            r["next"] = json!(
                now()
                    + i64::from(scheduler::github::repo_backoff_ms(
                        r["event"] == "schedule",
                        tries_u32,
                    ))
            );
            let admitted = r["admitted"] == true;
            let is_pr_or_push = matches!(text(&r["event"]), "pull_request" | "push");
            let closed = r["closed"] == true;
            let has_publisher = if !admitted && tries_u32 >= 5 && is_pr_or_push && !closed {
                let h = lock(s)?;
                match publisher(&h.store.db, c, &r)? {
                    Some(id) => h.store.db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM repository_events WHERE repo=? AND done=0 AND json_extract(body,'$.id')=?)",
                        params![num(&c["id"]), id],
                        |row| row.get(0),
                    )?,
                    None => false,
                }
            } else {
                false
            };
            match scheduler::github::repo_error_action(
                admitted,
                tries_u32,
                is_pr_or_push,
                closed,
                has_publisher,
            ) {
                scheduler::github::RepoErrAction::Retry => {}
                scheduler::github::RepoErrAction::FinishSilent => done = true,
                scheduler::github::RepoErrAction::PublishError => {
                    let error = e.to_string();
                    let reason = match error.as_str() {
                        x @ ("access" | "scope" | "provenance" | "merge" | "conflict") => x.into(),
                        _ => format!("this revision: {e:#}"),
                    };
                    done = publish(
                        c,
                        &r,
                        "Hydra CI",
                        "error",
                        &format!("Hydra could not verify {reason}"),
                        None,
                    )
                    .is_ok();
                }
            }
        }
    }
    save(&lock(s)?.store.db, id, &r, done)
}
pub(super) fn start(s: Shared, c: V) {
    if positive(&c["hookId"]) {
        let s = s.clone();
        let c = c.clone();
        periodic(
            format!("{} webhook recovery", text(&c["repo"])),
            300,
            move || recover(&s, &c),
        );
    }
    if c["schedule"].is_string() {
        let s = s.clone();
        let c = c.clone();
        let mut cache = None;
        periodic(format!("{} schedule", text(&c["repo"])), 60, move || {
            schedule::discover(&s, &c, &mut cache)
        });
    }
    let tasks = Tasks::default();
    periodic(format!("{} events", text(&c["repo"])), 1, move || {
        let records = {
            let h = lock(&s)?;
            let mut q=h.store.db.prepare("SELECT rowid,body FROM repository_events WHERE repo=? AND done=0 ORDER BY rowid DESC")?;
            let rows = q
                .query_map([num(&c["id"])], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for (id, body) in records {
            let r: V = serde_json::from_str(&body)?;
            if num(&r["next"]) > now() {
                continue;
            }
            if r["event"] == "workflow_dispatch" || r["event"] == "schedule" {
                let s = s.clone();
                let c = c.clone();
                tasks.run(id.to_string(), move || process(&s, &c, id))
            } else {
                process(&s, &c, id)?;
            }
        }
        Ok(())
    })
}

#[test]
fn pr_fallback_persists_the_provider_and_approved_workflow() -> Result<()> {
    let mut fleet = Fleet::new(json!({}), json!({}))?;
    let config = json!({"repo":"org/repo","id":7,"prFallback":"checks.yml"});
    let event = json!({"id":"pr-check","main":true,"number":7,"event":"pull_request",
        "sha":"1".repeat(40),"base":"2".repeat(40),"merge":"3".repeat(40)});
    let plan = json!({"name":"checks","jobs":[{"localOnly":true,"checkout":true,"os":"linux"}]});
    submit(&config, &event, plan, &mut fleet)?;
    let row = fleet.jobs()[0].to_json();
    assert_eq!(row["device"], HOSTED_ID);
    assert_eq!(row["provider"], HOSTED_ID);
    assert_eq!(row["prFallback"], "checks.yml");
    assert!(row.get("hosted").is_none());
    let restored = Job::from_json(&row)?;
    validate_dispatch(&restored)?;
    assert!(super::capacity::accepts(&config, &restored));
    Ok(())
}
