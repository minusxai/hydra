// Exercise the hub's public report path, including the worker offers returned
// after a lost response and the rows that survive history trimming.
use super::*;

fn report(f: &mut Fleet, patch: Value) -> Value {
    let mut worker = json!({"arch":"x64","workflowVersion":1,"executionVersion":1});
    merge(&mut worker, patch);
    f.report("pc", &worker, "").unwrap()
}

fn observe(f: &mut Fleet, offer: &Value, run: Value) -> Value {
    let id = s(&offer["id"]);
    report(
        f,
        json!({"tickets":{(id):offer["execution"]["ticket"]},"runs":{(id):run}}),
    )["jobs"][0]
        .clone()
}

fn fleet() -> Fleet {
    let mut f = Fleet::new(json!({"pc":{"cpu":4,"ram":4,"disk":10}}), json!({})).unwrap();
    report(&mut f, json!({}));
    f
}

fn step(f: &mut Fleet) -> Value {
    f.workflow(
        json!({"name":"build","jobs":[{"key":"check","name":"test","command":"true",
        "os":"linux","cpu":1,"ram":1,"services":{},"needs":[],"timeoutMinutes":1}]}),
        "",
    )
    .unwrap();
    let offer = report(f, json!({}))["jobs"][0].clone();
    assert!(offer["execution"]["ticket"]["id"].is_string());
    offer
}

#[test]
fn malformed_evidence_does_not_advance_or_close_a_ticket() {
    let mut f = fleet();
    let offer = step(&mut f);
    for malformed in [
        json!({"error":true}),
        json!({"error":{}}),
        json!({"error":" "}),
        json!({"error":"still alive","running":true}),
        json!({"prepared":"false"}),
        json!({"exit":"0"}),
        json!({"incompatible":""}),
        json!({"running":true,"incompatible":"too late"}),
    ] {
        let response = observe(&mut f, &offer, malformed.clone());
        assert_eq!(response["execution"], offer["execution"], "{malformed}");
    }
    assert!(observe(&mut f, &offer, json!({"exit":0})).is_null());
    assert_eq!(f.jobs[0].state.status, Status::Succeeded);
}

#[test]
fn running_closes_preflight_retry_and_refusal_cannot_confirm_a_stop_after_restart() {
    let mut f = fleet();
    let first = step(&mut f);
    let running = observe(&mut f, &first, json!({"running":true}));
    let late = observe(
        &mut f,
        &running,
        json!({"incompatible":"wrong architecture"}),
    );
    assert_eq!(late["execution"]["ticket"], running["execution"]["ticket"]);
    f.set_seen("pc", 0);
    f.expire(now() + 61_000).unwrap();
    assert_eq!(f.jobs[0].state.status, Status::Failed);
    let mut restored = Fleet::new(f.config.clone(), f.durable_data()).unwrap();
    assert!(restored.jobs.is_empty());
    for invalid in [
        json!({"error":[]}),
        json!({"incompatible":"wrong architecture"}),
    ] {
        let stop = observe(&mut restored, &running, invalid);
        assert_eq!(stop["status"], "cancelling");
        assert_eq!(restored.device("pc").unwrap()["pendingStops"], 1);
    }
    assert!(observe(&mut restored, &running, json!({"exit":137})).is_null());
    assert_eq!(restored.device("pc").unwrap()["online"], true);
}

#[test]
fn stale_or_missing_listener_evidence_cannot_lend_exclusive_capacity() {
    let mut f = fleet();
    let first = report(&mut f, json!({"runner":"example/project"}))["jobs"][0].clone();
    let live = observe(&mut f, &first, json!({"runnerState":"idle"}));
    assert!(f.busy("pc", true));
    let second = observe(&mut f, &live, json!({"runnerState":"idle","running":true}));
    assert!(!f.busy("pc", true));
    observe(&mut f, &first, json!({"runnerState":"idle","running":true}));
    assert!(f.busy("pc", true));
    let third = observe(
        &mut f,
        &second,
        json!({"runnerState":"idle","running":true}),
    );
    assert!(!f.busy("pc", true));
    report(&mut f, json!({}));
    assert!(f.busy("pc", true));
    let fourth = observe(&mut f, &third, json!({"runnerState":"busy"}));
    report(&mut f, json!({}));
    observe(
        &mut f,
        &fourth,
        json!({"runnerState":"idle","running":true}),
    );
    assert_eq!(f.jobs[0].listener.runner_state, Some(RunnerState::Busy));
}

#[test]
fn a_lost_stop_response_cannot_reopen_the_previous_revision() {
    let mut f = fleet();
    let offer = step(&mut f);
    f.set_seen("pc", 0);
    f.expire(now() + 61_000).unwrap();
    let next = observe(&mut f, &offer, json!({"running":true}));
    assert_eq!(next["execution"]["ticket"]["revision"], 1);
    assert_eq!(
        f.jobs[0].state.execution.as_ref().unwrap().ticket.revision,
        1
    );
    let mut restored = Fleet::new(f.config.clone(), f.durable_data()).unwrap();
    let current = observe(&mut restored, &offer, json!({"exit":137}));
    assert_eq!(current["execution"], next["execution"]);
    assert_eq!(current["status"], "cancelling");
    assert!(observe(&mut restored, &current, json!({"exit":137})).is_null());
}

#[test]
fn omitting_the_protocol_version_cannot_close_an_unoffered_placement() {
    let mut f = fleet();
    let job = f.submit(&json!({"device":"pc","command":"true"})).unwrap();
    let id = s(&job["id"]);
    let offer = f
        .report("pc", &json!({"runs":{(id):{"exit":0}}}), "")
        .unwrap();
    assert_eq!(offer["jobs"][0]["id"], id);
    assert!(f.job(id).unwrap().active());
}

#[test]
fn unreadable_delivery_stops_startup_without_replacing_the_checkpoint() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("hub.db");
    let cfg = json!({"db":db,"devices":{"pc":{"cpu":4,"ram":4,"disk":10}}});
    let mut f = fleet();
    let offer = step(&mut f);
    let mut snapshot = f.durable_data();
    snapshot["jobs"] = json!([offer]);
    let conn = crate::history::Store::open(db.to_str().unwrap())?.db;
    for patch in [
        json!({"cpu":"private-value"}),
        json!({"status":"cancelling","ram":null}),
        json!({"execution":{"ticket":"private-value"}}),
        json!({"status":"queued"}),
        json!({"delivered":false}),
        json!({"device":""}),
        json!({"status":"private-value"}),
    ] {
        let mut damaged = snapshot.clone();
        merge(&mut damaged["jobs"][0], patch.clone());
        let body = damaged.to_string();
        conn.execute("INSERT OR REPLACE INTO fleet VALUES(1,?)", [&body])?;
        let Err(error) = crate::Hub::open(cfg.clone()) else {
            panic!("Unexpectedly accepted {patch}");
        };
        let why = format!("{error:#}");
        assert!(
            why.contains("jobs[0]") && why.contains("checkpoint"),
            "{why}"
        );
        assert!(!why.contains("private-value"), "{why}");
        let after: String =
            conn.query_row("SELECT body FROM fleet WHERE id=1", [], |r| r.get(0))?;
        assert_eq!(after, body);
    }
    conn.execute("UPDATE fleet SET body=? WHERE id=1", [snapshot.to_string()])?;
    let mut h = crate::Hub::open(cfg)?;
    let retry = report(&mut h.fleet, json!({}));
    assert_eq!(retry["jobs"][0]["execution"], offer["execution"]);
    Ok(())
}

#[test]
fn pending_stops_preserve_checkout_and_omit_empty_secrets_while_handling_legacy_stops() {
    let secret_hash = digest(&json!([
        7,
        "example/project",
        ".hydra/ci.yml",
        "publish",
        "TOKEN"
    ]));
    let mut f = Fleet::new(
        json!({"pc":{"cpu":4,"ram":4,"disk":10,"repositoryIds":[7]}}),
        json!({}),
    )
    .unwrap();
    let caps = json!({
        "capabilities": {
            "version": 2,
            "sourceIds": [7],
            "secretJobs": [secret_hash]
        }
    });
    report(&mut f, caps.clone());

    let plain_spec = json!({
        "key":"check","name":"check","command":"true","os":"linux","cpu":1,"ram":1,
        "services":{},"needs":[],"timeoutMinutes":1,"checkout":true,"localOnly":true,
        "repo":"example/project","sourceId":7,"event":"push","workflowPath":".hydra/ci.yml"
    });
    let mut secret_spec = plain_spec.clone();
    secret_spec["key"] = json!("publish");
    secret_spec["secrets"] = json!(["TOKEN"]);
    f.workflow(json!({"name":"build","jobs":[plain_spec, secret_spec]}), "")
        .unwrap();
    let offered = report(&mut f, caps.clone());
    assert_eq!(arr(&offered["jobs"]).len(), 2);
    let job_id = |key: &str| {
        let job = arr(&offered["jobs"])
            .iter()
            .find(|j| j["key"] == key)
            .unwrap();
        s(&job["id"]).to_owned()
    };
    let plain_id = job_id("check");
    let secret_id = job_id("publish");

    f.set_seen("pc", 0);
    f.expire(now() + 61_000).unwrap();

    // New pendingStops preserve checkout=true, keep secrets for secret jobs, and avoid empty [].
    let stops = report(&mut f, caps.clone())["jobs"].clone();
    let find_stop = |jobs: &Value, id: &str| {
        arr(jobs)
            .iter()
            .find(|j| j["id"] == id)
            .cloned()
            .expect("missing pending stop")
    };
    let plain_stop = find_stop(&stops, &plain_id);
    assert_eq!(plain_stop["status"], "cancelling");
    assert_eq!(plain_stop["checkout"], true);
    assert!(plain_stop["secrets"].is_null());
    assert!(!truth(&plain_stop["secrets"]));

    let secret_stop = find_stop(&stops, &secret_id);
    assert_eq!(secret_stop["status"], "cancelling");
    assert_eq!(secret_stop["checkout"], true);
    assert_eq!(secret_stop["secrets"], json!(["TOKEN"]));

    // Simulate a legacy checkpoint whose pendingStops omitted checkout and wrote "secrets": [].
    let mut legacy = f.durable_data();
    let legacy_plain = legacy["pendingStops"]["pc"][&plain_id]
        .as_object_mut()
        .unwrap();
    legacy_plain.shift_remove("checkout");
    legacy_plain.insert("secrets".into(), json!([]));
    let legacy_secret = legacy["pendingStops"]["pc"][&secret_id]
        .as_object_mut()
        .unwrap();
    legacy_secret.shift_remove("checkout");

    let mut restored = Fleet::new(f.config.clone(), legacy.clone()).unwrap();
    let restored_stops = report(&mut restored, caps.clone())["jobs"].clone();
    let restored_plain = find_stop(&restored_stops, &plain_id);
    assert!(restored_plain["secrets"].is_null());
    assert!(!truth(&restored_plain["secrets"]));
    let restored_secret = find_stop(&restored_stops, &secret_id);
    assert_eq!(restored_secret["secrets"], json!(["TOKEN"]));

    // When the archived job is still present, legacy pendingStops also backfill checkout.
    legacy["jobs"] = json!(f.jobs.iter().map(Job::to_json).collect::<Vec<_>>());
    let mut restored_with_jobs = Fleet::new(f.config.clone(), legacy).unwrap();
    let backfilled = report(&mut restored_with_jobs, caps)["jobs"].clone();
    assert_eq!(find_stop(&backfilled, &plain_id)["checkout"], true);
    assert!(find_stop(&backfilled, &plain_id)["secrets"].is_null());
    assert_eq!(find_stop(&backfilled, &secret_id)["checkout"], true);
    assert_eq!(
        find_stop(&backfilled, &secret_id)["secrets"],
        json!(["TOKEN"])
    );
}
