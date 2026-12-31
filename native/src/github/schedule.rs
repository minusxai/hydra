// Schedule one UTC inbox entry per day. Secret jobs stay held until their
// dependencies finish and main passes a second check.
use super::*;
use repository::{acknowledge, assign, cancel, compile, insert, link, outcome, save};

fn day() -> String {
    Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .date()
        .to_string()
}
pub(super) fn discover(s: &Shared, c: &V, cache: &mut Option<(V, i64)>) -> Result<()> {
    let date = day();
    let signature = format!("schedule-{date}");
    let exists=lock(s)?.store.db.query_row("SELECT 1 FROM repository_events WHERE repo=? AND (signature=? OR (signature LIKE 'schedule-%' AND done=0)) LIMIT 1",params![num(&c["id"]),signature],|_|Ok(())).optional()?;
    if exists.is_some() {
        return Ok(());
    }
    let repo = get(c, "")?;
    let repo_ok = same(c, &repo) && repo["default_branch"] == "main";
    ensure!(repo_ok, "Invalid scheduled repository");
    let reference = get(c, "git/ref/heads/main")?;
    let rev = &reference["object"]["sha"];
    let main_ok = reference["ref"] == "refs/heads/main"
        && reference["object"]["type"] == "commit"
        && sha(rev);
    ensure!(main_ok, "Invalid main revision");
    let r = json!({"id":uid(),"event":"schedule","workflow":c["schedule"],"requireMain":c["requireMain"],"number":0,"sha":rev,"receivedAt":iso(),"date":date});
    let minute = if let Some((_, m)) = cache.as_ref().filter(|(v, _)| v == rev) {
        *m
    } else {
        let m = compile(c, &r)?["schedule"]
            .as_i64()
            .context("Missing schedule")?;
        ensure!((0..1440).contains(&m), "Invalid schedule");
        *cache = Some((rev.clone(), m));
        m
    };
    let clock = Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::UTC);
    if scheduler::github::schedule_enqueue(scheduler::github::ScheduleEnqueueInput {
        exists_today_or_open: exists.is_some(),
        repo_ok,
        main_ok,
        scheduled_min: u32::try_from(minute).unwrap_or(u32::MAX),
        same_day: day() == date,
        hour: clock.hour() as u32,
        minute: clock.minute() as u32,
    }) {
        insert(&lock(s)?.store.db, c, &signature, &r)?;
    }
    Ok(())
}
/// Whether main's own checks on the scheduled commit have passed.
pub(super) fn gate(
    c: &V,
    r: &V,
    fetch: impl FnOnce(&V, &str) -> Result<V>,
) -> Result<scheduler::github::GateState> {
    let required = c["requireMain"] == true;
    let (repo_ok, state) = if required {
        let result = fetch(
            c,
            &format!("commits/{}/status?per_page=100", text(&r["sha"])),
        )?;
        let state = arr(&result["statuses"])
            .iter()
            .find(|status| status["context"] == "Hydra CI")
            .map(|status| text(&status["state"]).to_owned());
        (
            same(c, &result["repository"]) && result["sha"] == r["sha"],
            state,
        )
    } else {
        (same(c, &fetch(c, "")?), None)
    };
    Ok(scheduler::github::schedule_gate(
        scheduler::github::ScheduleGateInput {
            has_req_wf: required,
            repo_ok,
            run_found: state.is_some(),
            run_id_ok: repo_ok,
            completed: state.as_deref().is_some_and(|state| state != "pending"),
            success: state.as_deref() == Some("success"),
        },
    ))
}
fn flow(s: &Shared, r: &V) -> Result<Option<V>> {
    Ok(lock(s)?.fleet.workflow_by_id(&r["id"]).cloned())
}
fn report(s: &Shared, c: &V, r: &V, state: &str, msg: &str) -> Result<()> {
    let url = flow(s, r)?.and_then(|_| link(c, r));
    publish(c, r, "Hydra nightly", state, msg, url.as_deref())
}
fn stop(s: &Shared, c: &V, id: i64, r: &mut V, reason: &str) -> Result<bool> {
    r["stopped"] = json!(reason);
    {
        let mut h = lock(s)?;
        save(&h.store.db, id, r, false)?;
        cancel(&mut h, text(&r["id"]))?;
    }
    report(s, c, r, "error", reason)?;
    Ok(true)
}
fn wait(r: &mut V) -> Result<bool> {
    r["next"] = json!(now() + 30000);
    Ok(false)
}

pub(super) fn step(s: &Shared, c: &V, id: i64, r: &mut V) -> Result<bool> {
    if let Some(reason) = r["stopped"].as_str().map(String::from) {
        return stop(s, c, id, r, &reason);
    }
    if r["workflow"] != c["schedule"] || r["requireMain"] != c["requireMain"] {
        return stop(s, c, id, r, "Scheduled workflow configuration changed");
    }
    if r["assigned"] != true {
        if flow(s, r)?.is_none() {
            if r["date"] != day() {
                return stop(s, c, id, r, "Scheduled run expired before admission");
            }
            match gate(c, r, get)? {
                scheduler::github::GateState::Pending => {
                    if r["waiting"] != true {
                        report(s, c, r, "pending", "Waiting for main to pass")?;
                        r["waiting"] = json!(true);
                    }
                    return wait(r);
                }
                scheduler::github::GateState::Fail => {
                    return stop(s, c, id, r, "Main did not pass")
                }
                scheduler::github::GateState::Pass => {}
            }
            let mut p = compile(c, r)?;
            for j in list(&mut p["jobs"])? {
                if !j["secrets"].is_null() && c["requireMain"] == true {
                    j["waitForMain"] = json!(true);
                }
            }
            let outcome = assign(s, id, r, None, |fleet, event| {
                fleet.workflow(p, text(&event["id"])).map(drop)
            });
            if let Err(e) = outcome {
                if flow(s, r)?.is_some() || !e.to_string().starts_with("No workflow client fits") {
                    return Err(e);
                }
                if r["capacity"] != true {
                    report(s, c, r, "pending", "Waiting for a compatible worker")?;
                    r["capacity"] = json!(true);
                }
                return wait(r);
            }
        }
        acknowledge(s, id, r)?;
    }
    let w = flow(s, r)?.unwrap_or_default();
    let jobs: Vec<Job> = lock(s)?
        .fleet
        .jobs()
        .iter()
        .filter(|j| j.spec.step.workflow.as_deref() == r["id"].as_str())
        .cloned()
        .collect();
    if w.is_null() || !w["ended"].is_null() {
        let failed = jobs
            .iter()
            .filter(|j| matches!(j.state.status, Status::Failed | Status::Interrupted))
            .filter_map(|j| j.spec.step.key.as_deref())
            .collect::<Vec<_>>()
            .join(", ");
        let mut description = format!(
            "Nightly {}",
            w["status"].as_str().unwrap_or("lost the workflow")
        );
        if !failed.is_empty() {
            description.push_str(&format!(" · {failed}"));
        }
        report(s, c, r, outcome(&w), &description)?;
        return Ok(true);
    }
    if r["pending"] != true {
        report(s, c, r, "pending", "Scheduled workflow running")?;
        r["pending"] = json!(true);
        save(&lock(s)?.store.db, id, r, false)?;
    }
    let held: Vec<_> = jobs
        .iter()
        .filter(|j| {
            j.spec.step.wait_for_main
                && j.state.status == Status::Queued
                && j.spec.step.needs.iter().flatten().all(|k| {
                    jobs.iter().any(|a| {
                        a.spec.step.key.as_ref() == Some(k) && a.state.status == Status::Succeeded
                    })
                })
        })
        .collect();
    let gate_state = if held.is_empty() {
        scheduler::github::GateState::Pending
    } else {
        gate(c, r, get)?
    };
    match scheduler::github::held_secret_release(!held.is_empty(), gate_state) {
        scheduler::github::HeldRelease::None => {}
        scheduler::github::HeldRelease::WaitGate => return wait(r),
        scheduler::github::HeldRelease::StopFailedGate => {
            return stop(s, c, id, r, "Main no longer passes")
        }
        scheduler::github::HeldRelease::Release => {
            lock(s)?.edit_fleet(|fleet| {
                for j in held {
                    let entry = fleet.job_mut(&j.id)?;
                    if entry.state.status == Status::Queued {
                        entry.spec.step.wait_for_main = false;
                    }
                }
                fleet.place();
                Ok(())
            })?;
        }
    }
    Ok(false)
}

fn manual_ok(c: &V, r: &V, j: &V, run: &V) -> bool {
    same(c, &run["repository"])
        && same(c, &run["head_repository"])
        && run["id"] == j["run_id"]
        && run["run_attempt"] == j["run_attempt"]
        && run["path"] == ".github/workflows/ci.yml"
        && run["event"] == "workflow_dispatch"
        && run["head_branch"] == "main"
        && active(run)
        && run["head_sha"] == j["head_sha"]
        && sha(&run["head_sha"])
        && (r["sha"].is_null() || r["sha"] == run["head_sha"])
}
fn trusted(c: &V, run: &V) -> Result<bool> {
    let actor = text(&run["actor"]["login"]);
    let triggering = text(&run["triggering_actor"]["login"]);
    let check = |name: &str| -> Result<bool> {
        if name.is_empty() {
            return Ok(false);
        }
        let g = get(c, &format!("collaborators/{}/permission", encoded(name)))?;
        Ok(scheduler::github::actor_authorized(
            !name.is_empty(),
            g["user"]["login"] == name,
            collaborator_role(text(&g["permission"])),
        ))
    };
    let actor_ok = check(actor)?;
    let triggering_ok = if !actor_ok {
        false
    } else if triggering == actor {
        actor_ok
    } else {
        check(triggering)?
    };
    let is_main_tip = if actor_ok && triggering_ok {
        get(c, "git/ref/heads/main")?["object"]["sha"] == run["head_sha"]
    } else {
        false
    };
    Ok(scheduler::github::manual_trusted(
        actor_ok,
        triggering_ok,
        is_main_tip,
    ))
}
pub(super) fn manual(s: &Shared, c: &V, id: i64, r: &mut V) -> Result<bool> {
    let stop = |r: &V| -> Result<bool> {
        let mut h = lock(s)?;
        cancel(&mut h, text(&r["id"]))?;
        Ok(true)
    };
    let key = text(&r["key"]).to_string();
    let m = &c["manual"][&key];
    let j = get(c, &format!("actions/jobs/{}", r["job"]))?;
    if m.is_null()
        || j["id"] != r["job"]
        || j["status"] != "queued"
        || j["name"] != m["name"]
        || arr(&j["labels"]).len() != 1
        || j["labels"][0] != r["label"]
        || !positive(&j["run_id"])
        || !positive(&j["run_attempt"])
        || r["label"] != format!("hydra-manual-{key}-{}-{}", j["run_id"], j["run_attempt"])
    {
        return stop(r);
    }
    let run = get(c, &format!("actions/runs/{}", j["run_id"]))?;
    if !manual_ok(c, r, &j, &run) {
        return stop(r);
    }
    r["sha"] = run["head_sha"].clone();
    if r["assigned"] != true && r["result"].is_null() {
        if flow(s, r)?.is_none() {
            if !trusted(c, &run)? {
                r["result"] = json!("error");
            } else {
                let mut copy = r.clone();
                copy["workflow"] = m["workflow"].clone();
                if let Err(e) = compile(c, &copy).and_then(|p| {
                    assign(s, id, r, None, |fleet, event| {
                        fleet.workflow(p, text(&event["id"])).map(drop)
                    })
                }) {
                    if num(&r["tries"]) < 4 {
                        return Err(e);
                    }
                    r["result"] = json!("error");
                }
            }
        }
        acknowledge(s, id, r)?;
    }
    let w = flow(s, r)?.unwrap_or_default();
    if !w.is_null() && w["ended"].is_null() {
        r["next"] = json!(now() + 10000);
        return Ok(false);
    }
    if r["result"].is_null() {
        r["result"] = json!(outcome(&w));
    }
    save(&lock(s)?.store.db, id, r, false)?;
    reporter::send(c, &run, text(&r["result"]), &format!("manual-{key}"))?;
    Ok(true)
}
