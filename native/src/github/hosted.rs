// Persist the dispatch nonce before sending anything. A lost response is
// reconciled by title and exact identity, never by sending a second dispatch.
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
struct Hosted {
    nonce: String,
    repo: String,
    id: u64,
    at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    run: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cancelled: bool,
}

impl Hosted {
    // Only an undelivered job with no dispatch record can be sent. Corrupt
    // records must never be interpreted as an invitation to dispatch again.
    fn read(j: &Job) -> Result<Option<Self>> {
        if let Some(name) = j.other.get("prFallback") {
            ensure!(
                repository::WORKFLOW_FILE.is_match(text(name))
                    && j.source.source_id.is_some_and(|id| id > 0),
                "Invalid stored PR fallback"
            );
        }
        let Some(value) = j.other.get("hosted") else {
            ensure!(!j.state.delivered, "Missing GitHub dispatch record");
            return Ok(None);
        };
        let h = Self::deserialize(value).context("Malformed GitHub dispatch record")?;
        ensure!(
            !h.nonce.trim().is_empty()
                && !h.repo.trim().is_empty()
                && h.at > 0
                && h.id > 0
                && j.source.source_id.is_none_or(|id| id == h.id)
                && j.source.repo.as_ref().is_none_or(|repo| *repo == h.repo)
                && h.run.as_deref().is_none_or(valid_id_str),
            "Invalid GitHub dispatch identity"
        );
        Ok(Some(h))
    }

    fn save(&self, j: &mut Job) {
        j.other.insert("hosted".into(), json!(self));
    }
}

pub(crate) fn validate_dispatch(j: &Job) -> Result<()> {
    ensure!(j.placement.device == HOSTED_ID, "Invalid GitHub placement");
    Hosted::read(j).map(|_| ())
}

// A validated run can confirm termination without reporting a process exit
// code. A dispatch nonce, a stale running status or an interrupted poll cannot.
pub(crate) fn confirmed_completion(j: &Job) -> bool {
    j.placement.device == HOSTED_ID
        && matches!(Hosted::read(j), Ok(Some(h)) if h.run.is_some() && h.status.as_deref() == Some("completed"))
}

fn handles(c: &V, j: &Job) -> bool {
    j.active()
        && j.placement.provider.as_deref() == Some(HOSTED_ID)
        && j.placement.device == HOSTED_ID
        && match j.other.get("prFallback") {
            Some(name) => {
                name.is_string()
                    && c["prFallback"] == *name
                    && c["id"].as_u64() == j.source.source_id
            }
            None => !c["prFallback"].is_string(),
        }
}

fn job(s: &Shared, id: &str) -> Result<Job> {
    lock(s)?
        .fleet
        .job(id)
        .cloned()
        .context("Unknown hosted job")
}
fn change(s: &Shared, id: &str, update: impl FnOnce(&mut Job)) -> Result<()> {
    let mut h = lock(s)?;
    h.edit_fleet(|fleet| {
        let j = fleet.job_mut(id)?;
        if j.state.ended.is_some() {
            return Ok(());
        }
        update(j);
        if j.state.ended.is_some() {
            if let Some(late) = j
                .stop_reason()
                .filter(|_| j.state.status == Status::Cancelled)
            {
                j.state.status = Status::Failed;
                j.output.error = Some(late);
            }
            fleet.place();
        }
        Ok(())
    })
}
fn cancelled(s: &Shared, id: &str) -> Result<()> {
    change(s, id, |j| j.end(Status::Cancelled, now()))
}
fn interrupt(s: &Shared, id: &str, why: &str) -> Result<()> {
    change(s, id, |j| {
        j.end(Status::Interrupted, now());
        j.output.error = Some(why.to_owned());
    })
}
fn identify(j: &mut Job, hosted: &mut Hosted, run: &V) {
    let id = id_str(run);
    let url = format!("https://github.com/{}/actions/runs/{id}", hosted.repo);
    hosted.run = Some(id);
    hosted.save(j);
    j.output.log = Some(format!("GitHub Actions · {url}"));
    j.output.url = Some(url);
}
fn valid_run(c: &V, j: &Job, h: &Hosted, r: &V, path: &str) -> bool {
    scheduler::github::hosted_run_valid(scheduler::github::HostedRunCheck {
        id_valid: valid_id(&r["id"]),
        run_matches_or_null: h.run.as_ref().is_none_or(|run| *run == id_str(&r["id"])),
        title_ok: r["display_title"] == format!("Hydra {}", h.nonce),
        main_branch: r["head_branch"] == "main",
        is_dispatch: r["event"] == "workflow_dispatch",
        attempt_one: r["run_attempt"] == 1,
        path_ok: r["path"] == path,
        is_pr_fallback: j.other.contains_key("prFallback"),
        head_eq_base: r["head_sha"].as_str() == j.source.base.as_deref(),
        private_repo: r["repository"]["private"] == true,
        repo_id_eq: r["repository"]["id"] == h.id,
        repo_name_eq: r["repository"]["full_name"] == c["repo"],
    })
}
fn dispatch(s: &Shared, c: &V, id: &str, j: &Job, workflow: &str, path: &str) -> Result<()> {
    let cancelling = j.state.status == Status::Cancelling;
    let eligible = if cancelling {
        false
    } else {
        super::capacity::accepts(c, j)
    };
    let (repo, repo_ok, workflow_ok) = if !cancelling && eligible {
        let repo = get(c, "")?;
        let executor = get(c, workflow)?;
        let repo_ok = positive(&repo["id"])
            && repo["private"] == true
            && repo["full_name"] == c["repo"]
            && repo["default_branch"] == "main"
            && (c["id"].is_null() || c["id"] == repo["id"])
            && j.source.source_id.is_none_or(|id| repo["id"] == id);
        let workflow_ok = executor["path"] == path && executor["state"] == "active";
        (Some(repo), repo_ok, workflow_ok)
    } else {
        (None, false, false)
    };
    match scheduler::github::hosted_preflight(cancelling, eligible, repo_ok, workflow_ok) {
        scheduler::github::HostedPreflight::Cancel => return cancelled(s, id),
        scheduler::github::HostedPreflight::InterruptUnsupported => {
            return interrupt(s, id, "Unsupported hosted job")
        }
        scheduler::github::HostedPreflight::InterruptRepo => {
            return interrupt(s, id, "Hosted repository identity or privacy changed")
        }
        scheduler::github::HostedPreflight::InterruptWorkflow => {
            return interrupt(s, id, "Hosted workflow unavailable")
        }
        scheduler::github::HostedPreflight::Send => {}
    }
    // The run would use whatever main is now, and only the approved base may run.
    if j.other.contains_key("prFallback")
        && get(c, "git/ref/heads/main")?["object"]["sha"].as_str() != j.source.base.as_deref()
    {
        return interrupt(
            s,
            id,
            "Main moved. Push again to check against its new revision.",
        );
    }
    let repo = repo.unwrap();
    let mut hosted = Hosted {
        nonce: uid(),
        repo: text(&c["repo"]).to_owned(),
        id: repo["id"].as_u64().context("Missing repository id")?,
        at: now(),
        ..Hosted::default()
    };
    {
        let mut h = lock(s)?;
        let live = h.fleet.job_mut(id)?;
        if !handles(c, live) {
            return Ok(());
        }
        use scheduler::HostedDispatch;
        match scheduler::hosted_dispatch(
            live.state.ended.is_some(),
            live.state.delivered || live.other.contains_key("hosted"),
            live.state.status == Status::Cancelling,
        ) {
            HostedDispatch::Ignore => return Ok(()),
            HostedDispatch::Cancel => {
                drop(h);
                return cancelled(s, id);
            }
            HostedDispatch::Send => {}
        }
        h.edit_fleet(|fleet| {
            let live = fleet.job_mut(id)?;
            hosted.save(live);
            if !live.spec.environment.caches.is_empty() {
                live.output.cache_results = Some(
                    live.spec
                        .environment
                        .caches
                        .iter()
                        .map(|x| json!({"key":x.key,"hit":"miss","saved":false}))
                        .collect(),
                );
            }
            live.state.delivered = true;
            live.output.log = Some("Dispatching to GitHub Actions".into());
            Ok(())
        })?;
    }
    let nonce = &hosted.nonce;
    let inputs = if j.other.contains_key("prFallback") {
        let pr = j.source.number.unwrap_or_default().to_string();
        json!({"nonce":nonce,"pr":pr,"head":j.source.sha,"base":j.source.base,"merge":j.source.merge,"received_at":j.source.received_at})
    } else {
        let revision = if j.source.checkout != Some(true) {
            None
        } else if j.source.event.as_deref() == Some("pull_request") {
            j.source.merge.as_deref()
        } else {
            j.source.sha.as_deref()
        };
        let count = |v: Option<f64>| v.unwrap_or_default().to_string();
        let command = B64.encode(j.spec.command.as_deref().unwrap_or(""));
        json!({"nonce":nonce,"revision":revision.unwrap_or(""),"cpu":count(j.spec.budget.cpu),"ram":count(j.spec.budget.ram),"command":command})
    };
    let reply = post(
        c,
        &format!("{workflow}/dispatches"),
        json!({"ref":"main","inputs":inputs}),
    )?;
    if valid_id(&reply["workflow_run_id"]) {
        change(s, id, |j| {
            identify(j, &mut hosted, &reply["workflow_run_id"])
        })?;
    }
    Ok(())
}
fn step(s: &Shared, c: &V, id: &str) -> Result<()> {
    let j = job(s, id)?;
    if j.state.ended.is_some() || !handles(c, &j) {
        return Ok(());
    }
    let name = c["prFallback"].as_str().unwrap_or("hydra.yml");
    let workflow = format!("actions/workflows/{name}");
    let path = format!(".github/workflows/{name}");
    let mut h = match Hosted::read(&j) {
        Ok(Some(h)) => h,
        Ok(None) => return dispatch(s, c, id, &j, &workflow, &path),
        Err(e) => return interrupt(s, id, &format!("{e}. Check GitHub before retrying.")),
    };
    if c["repo"] != h.repo || (!c["id"].is_null() && c["id"] != h.id) {
        return interrupt(
            s,
            id,
            "Hosted repository changed. Check the original run before retrying.",
        );
    }
    let run = if let Some(run) = &h.run {
        get(c, &format!("actions/runs/{run}"))?
    } else {
        let runs = get(
            c,
            &format!("{workflow}/runs?event=workflow_dispatch&branch=main&per_page=100"),
        )?;
        let title = format!("Hydra {}", h.nonce);
        let matches: Vec<_> = arr(&runs["workflow_runs"])
            .iter()
            .filter(|r| r["display_title"] == title)
            .collect();
        let match_count = u32::try_from(matches.len()).unwrap_or(u32::MAX);
        let age_ms = u64::try_from((now() - h.at).max(0)).unwrap_or(0);
        match scheduler::github::hosted_reconcile(match_count, age_ms) {
            scheduler::github::ReconcileOutcome::Wait => return Ok(()),
            scheduler::github::ReconcileOutcome::InterruptTimeout => {
                return interrupt(s, id, "Dispatch unconfirmed. Check GitHub before retrying.");
            }
            scheduler::github::ReconcileOutcome::InterruptAmbiguous => {
                return interrupt(s, id, "Ambiguous hosted assignment");
            }
            scheduler::github::ReconcileOutcome::Bind => matches[0].clone(),
        }
    };
    if !valid_run(c, &j, &h, &run, &path) {
        // Its title carries this job's nonce, so it is ours and still costs minutes.
        if run["display_title"] == format!("Hydra {}", h.nonce) && active(&run) {
            post(
                c,
                &format!("actions/runs/{}/cancel", id_str(&run["id"])),
                json!({}),
            )?;
        }
        return interrupt(s, id, "Unexpected hosted run identity");
    }
    let status = run["status"].as_str();
    let completed = status == Some("completed");
    if h.run.is_none() || h.status.as_deref() != status || completed {
        change(s, id, |live| {
            h.status = status.map(str::to_owned);
            identify(live, &mut h, &run["id"]);
            if completed {
                let conclusion = text(&run["conclusion"]);
                let url = live.output.url.as_deref().unwrap_or("");
                live.output.log = Some(format!("GitHub Actions · {conclusion} · {url}"));
                let code = scheduler::github::hosted_completion(
                    live.state.status == Status::Cancelling,
                    gh_conclusion(conclusion),
                );
                live.end(Status::from_kernel(code), now());
                if live.state.status == Status::Interrupted {
                    live.output.error = Some("Check hosted run outcome".into());
                }
            }
        })?;
    }
    if scheduler::github::hosted_should_cancel(
        completed,
        j.state.status == Status::Cancelling,
        h.cancelled,
    ) {
        post(
            c,
            &format!("actions/runs/{}/cancel", id_str(&run["id"])),
            json!({}),
        )?;
        change(s, id, |j| {
            h.cancelled = true;
            h.save(j);
        })?;
    }
    Ok(())
}
pub(super) fn start(s: Shared, c: V) {
    let tasks = Tasks::default();
    let every = if c["prFallback"].is_string() { 1 } else { 5 };
    periodic(
        format!("{} hosted jobs", text(&c["repo"])),
        every,
        move || {
            let ids: Vec<_> = lock(&s)?
                .fleet
                .jobs()
                .iter()
                .filter(|j| handles(&c, j))
                .map(|j| j.id.clone())
                .collect();
            for id in ids {
                let c = c.clone();
                let s = s.clone();
                tasks.run(id.clone(), move || {
                    if let Err(e) = step(&s, &c, &id) {
                        let j = job(&s, &id)?;
                        let hosted = Hosted::read(&j)?;
                        let since = hosted.as_ref().map_or(j.state.placed_at, |h| Some(h.at));
                        let age_ms =
                            u64::try_from(now().saturating_sub(since.unwrap_or(0))).unwrap_or(0);
                        match scheduler::github::hosted_error_action(hosted.is_some(), age_ms) {
                            scheduler::github::HostedErrAction::RetryPreflight => {
                                change(&s, &id, |j| {
                                    j.output.log =
                                        Some(format!("Waiting for GitHub Actions · {e:#}"))
                                })?;
                            }
                            scheduler::github::HostedErrAction::InterruptPreflight => {
                                let why = format!(
                                    "Could not verify hosted repository or workflow: {e:#}"
                                );
                                return interrupt(&s, &id, &why);
                            }
                            scheduler::github::HostedErrAction::InterruptExpired => {
                                return interrupt(
                                    &s,
                                    &id,
                                    "GitHub unavailable. Verify the run before retrying.",
                                );
                            }
                            scheduler::github::HostedErrAction::KeepConfirming => {
                                change(&s, &id, |j| {
                                    j.output.log = Some("Confirming GitHub Actions run".into())
                                })?;
                            }
                        }
                    }
                    Ok(())
                })
            }
            Ok(())
        },
    )
}

#[test]
fn missing_or_invalid_dispatch_records_never_become_pending() -> Result<()> {
    let row = json!({"id":"job","status":"running","device":HOSTED_ID,"sourceId":7});
    assert!(Hosted::read(&Job::from_json(&row)?)?.is_none());
    assert!(!handles(&json!({}), &Job::from_json(&row)?));
    for bad in [
        json!({"delivered":true}),
        json!({"hosted":null}),
        json!({"hosted":{"nonce":"n"}}),
        json!({"hosted":{"nonce":"n","repo":"org/repo","id":7,"at":1,"run":"../x"}}),
        json!({"hosted":{"nonce":"n","repo":"org/repo","id":8,"at":1}}),
        json!({"prFallback":true}),
        json!({"prFallback":"../other.yml"}),
    ] {
        let mut stored = row.clone();
        stored
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        assert!(
            validate_dispatch(&Job::from_json(&stored)?).is_err(),
            "{bad}"
        );
    }
    Ok(())
}

#[test]
fn interrupted_dispatch_is_unknown_without_a_confirmed_terminal_run() -> Result<()> {
    for (run, status, expected) in [
        (None, "completed", "unknown"),
        (Some("11"), "in_progress", "unknown"),
        (Some("11"), "completed", "exited"),
    ] {
        let fleet = Fleet::new(
            json!({}),
            json!({"jobs":[{
                "id":"job","status":"interrupted","device":HOSTED_ID,"provider":HOSTED_ID,
                "started":1,"ended":3,"delivered":true,
                "hosted":{"nonce":"n","repo":"org/repo","id":7,"at":2,"run":run,"status":status}
            }]}),
        )?;
        assert_eq!(fleet.resources()["jobs"][0]["observed"], expected);
    }
    Ok(())
}

#[test]
fn restart_interrupts_corrupt_legacy_jobs_before_checkpointing_again() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = json!({"db":dir.path().join("state.db"),"devices":{}});
    // Inject the legacy rows directly. Re-serializing them first drops null
    // fields and would turn a corrupt record into an apparent first dispatch.
    let checkpoint = json!({"jobs":[
        {"id":"missing","status":"running","device":HOSTED_ID,"delivered":true},
        {"id":"invalid","status":"running","device":HOSTED_ID,"hosted":{"nonce":"n"}},
        {"id":"null","status":"running","device":HOSTED_ID,"hosted":null},
        {"id":"fallback","status":"running","device":HOSTED_ID,"prFallback":false},
        {"id":"mismatch","status":"running","device":"local","provider":HOSTED_ID},
        {"id":"pending","status":"running","device":HOSTED_ID}
    ]});
    Hub::open(config.clone())?.store.db.execute(
        "UPDATE fleet SET body=? WHERE id=1",
        [checkpoint.to_string()],
    )?;
    for _ in 0..2 {
        let hub = Hub::open(config.clone())?;
        for id in ["missing", "invalid", "null", "fallback", "mismatch"] {
            let j = hub.fleet.job(id).unwrap();
            assert_eq!(j.state.status, Status::Interrupted, "{id}");
            assert!(j.state.ended.is_some());
        }
        let pending = hub.fleet.job("pending").unwrap();
        assert!(handles(&json!({}), pending));
        assert!(Hosted::read(pending)?.is_none());
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn restart_reconciles_a_lost_dispatch_reply_without_resending() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir()?;
    let gh = dir.path().join("gh");
    fs::write(
        &gh,
        r#"#!/bin/sh
case "$4" in
  repos/org/repo) echo '{"id":7,"private":true,"full_name":"org/repo","default_branch":"main"}' ;;
  */hydra.yml) echo '{"path":".github/workflows/hydra.yml","state":"active"}' ;;
  */dispatches) cat >> "$0.sent"; exit 1 ;;
  */runs\?*) cat "$0.runs" ;;
  *) exit 1 ;;
esac
"#,
    )?;
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700))?;
    let c = json!({"gh":gh,"repo":"org/repo","id":7});
    let config = json!({"db":dir.path().join("state.db"),"devices":{},"hosted":c});
    let open = || -> Result<Shared> { Ok(Arc::new(Mutex::new(Hub::open(config.clone())?))) };
    let s = open()?;
    lock(&s)?.fleet.insert_job(Job::from_json(&json!({
        "id":"job","status":"running","device":HOSTED_ID,"provider":HOSTED_ID,
        "command":"echo ok","cpu":1,"ram":1,"placedAt":now()
    }))?);
    assert!(step(&s, &c, "job").is_err());
    drop(s);

    let s = open()?;
    let sent = gh.with_extension("sent");
    let request: V = serde_json::from_slice(&fs::read(&sent)?)?;
    let nonce = text(&request["inputs"]["nonce"]);
    let stored = job(&s, "job")?.to_json();
    assert_eq!(stored["hosted"]["nonce"], nonce);
    assert_eq!(stored["delivered"], true);
    fs::write(
        gh.with_extension("runs"),
        json!({"workflow_runs":[{
            "id":11,"display_title":format!("Hydra {nonce}"),"head_branch":"main",
            "event":"workflow_dispatch","run_attempt":1,"path":".github/workflows/hydra.yml",
            "repository":{"id":7,"private":true,"full_name":"org/repo"},
            "status":"completed","conclusion":"success"
        }]})
        .to_string(),
    )?;
    step(&s, &c, "job")?;
    let done = job(&s, "job")?.to_json();
    assert_eq!(done["status"], "succeeded");
    assert_eq!(done["hosted"]["run"], "11");
    assert_eq!(done["hosted"]["status"], "completed");
    assert_eq!(lock(&s)?.fleet.resources()["jobs"][0]["observed"], "exited");
    drop(s);
    let restarted = open()?;
    let resource = lock(&restarted)?.fleet.resources()["jobs"][0].clone();
    assert_eq!(resource["observed"], "exited");
    assert_eq!(resource["exit"], V::Null);
    assert_eq!(serde_json::from_slice::<V>(&fs::read(&sent)?)?, request);
    Ok(())
}
