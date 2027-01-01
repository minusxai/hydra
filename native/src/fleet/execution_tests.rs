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

#[test]
fn interleaved_tickets_reject_stale_swapped_and_duplicate_reports_across_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cfg = json!({"db":dir.path().join("hub.db"),"devices":{"pc":{"cpu":4,"ram":4,"disk":10}}});
    let progress = |log: &str| json!({"running":true,"log":log});
    let exit = |code: i32, log: &str| json!({"exit":code,"log":log});
    let send = |h: &mut crate::Hub, updates: &[(&String, &Value, Value)]| -> Result<Value> {
        let mut body = json!({"arch":"x64","workflowVersion":1,"executionVersion":1});
        for (id, ticket, run) in updates {
            body["tickets"][*id] = (*ticket).clone();
            body["runs"][*id] = run.clone();
        }
        h.apply("report", json!({"id":"pc","body":body}))
    };
    let submit = |h: &mut crate::Hub, n: u64| -> Result<String> {
        let req = json!({"command":"true","device":"pc","cpu":n,"ram":n});
        Ok(s(&h.apply("submit", req)?["id"]).to_owned())
    };
    let ticket_of = |reply: &Value, id: &str| -> Value {
        arr(&reply["jobs"]).iter().find(|j| j["id"] == id).unwrap()["execution"]["ticket"].clone()
    };
    let check_job = |h: &crate::Hub, id: &str, st: Status, exit: Option<i64>, log: &str| {
        let j = h.fleet.job(id).unwrap();
        assert_eq!((j.state.status, j.output.exit), (st, exit));
        assert_eq!(j.output.log.as_deref(), Some(log));
    };
    let check_cap = |h: &crate::Hub, used: f64, free: f64, ram: f64, disk: f64| -> Result<()> {
        let d = h.fleet.device("pc")?;
        assert_eq!([&d["used"], &d["free"]], [&num(used), &num(free)]);
        assert_eq!([&d["ramFree"], &d["diskFree"]], [&num(ram), &num(disk)]);
        let want = json!({"cpu":num(free),"ram":num(ram),"disk":num(disk)});
        assert_eq!(h.fleet.resources()["nodes"][0]["available"], want);
        Ok(())
    };

    let mut hub = crate::Hub::open(cfg.clone())?;
    send(&mut hub, &[])?;
    // Two 2c/2g jobs saturate pc; a 3c/3g sentinel only fits once both finish (or on double-release).
    let a = submit(&mut hub, 2)?;
    let b = submit(&mut hub, 2)?;
    let c = submit(&mut hub, 3)?;
    check_cap(&hub, 4., 0., 0., 8.)?;
    let offered = send(&mut hub, &[])?;
    let (a0, b0) = (ticket_of(&offered, &a), ticket_of(&offered, &b));
    assert!(a0["id"].is_string() && a0["id"] != b0["id"]);
    assert_eq!((&a0["revision"], &b0["revision"]), (&json!(0), &json!(0)));

    // Interleave progress: advance A to rev 1, then mix stale A rev 0 with valid B rev 0.
    let a1 = ticket_of(&send(&mut hub, &[(&a, &a0, progress("a1"))])?, &a);
    let mixed = send(
        &mut hub,
        &[(&a, &a0, progress("old")), (&b, &b0, progress("b1"))],
    )?;
    let b1 = ticket_of(&mixed, &b);
    assert_eq!(ticket_of(&mixed, &a), a1);
    assert_eq!((&a1["revision"], &b1["revision"]), (&json!(1), &json!(1)));
    check_job(&hub, &a, Status::Running, None, "a1");
    check_job(&hub, &b, Status::Running, None, "b1");

    // Restart with both tickets in flight. Reject swapped, stale and future revisions.
    drop(hub);
    let mut hub = crate::Hub::open(cfg.clone())?;
    check_cap(&hub, 4., 0., 0., 8.)?;
    let exec_a = hub.fleet.job(&a).unwrap().state.execution.as_ref().unwrap();
    assert!(!exec_a.running);
    let future = |t: &Value| json!({"id":t["id"],"revision":2});
    for bad in [
        [(&a, &b1, exit(0, "swap")), (&b, &a1, exit(1, "swap"))],
        [(&a, &a0, exit(0, "old")), (&b, &b0, progress("old"))],
        [
            (&a, &future(&a1), json!({"exit":0})),
            (&b, &future(&b1), json!({"exit":0})),
        ],
    ] {
        let reply = send(&mut hub, &bad)?;
        assert_eq!(ticket_of(&reply, &a), a1);
        assert_eq!(ticket_of(&reply, &b), b1);
        check_job(&hub, &a, Status::Running, None, "a1");
        check_job(&hub, &b, Status::Running, None, "b1");
        check_job(&hub, &c, Status::Queued, None, "");
        check_cap(&hub, 4., 0., 0., 8.)?;
    }

    // Complete A alongside valid progress on B: capacity releases once and sentinel C stays queued.
    let done_a = send(
        &mut hub,
        &[(&a, &a1, exit(0, "a-done")), (&b, &b1, progress("b2"))],
    )?;
    let b2 = ticket_of(&done_a, &b);
    let a_ended = hub.fleet.job(&a).unwrap().state.ended.expect("A ended");
    assert_eq!(arr(&done_a["jobs"]).len(), 1);
    assert_eq!(b2["revision"], 2);
    check_job(&hub, &a, Status::Succeeded, Some(0), "a-done");
    check_job(&hub, &c, Status::Queued, None, "");
    check_cap(&hub, 2., 2., 2., 9.)?;

    // Restart with A archived and B in flight. Replays must not release capacity twice.
    drop(hub);
    let mut hub = crate::Hub::open(cfg.clone())?;
    check_cap(&hub, 2., 2., 2., 9.)?;
    for dup in [
        [
            (&a, &a1, json!({"exit":1,"error":"dup","log":"a-dup"})),
            (&b, &b1, exit(1, "b-old")),
        ],
        [(&a, &a0, exit(2, "a-old")), (&b, &a1, exit(0, "a-on-b"))],
    ] {
        let reply = send(&mut hub, &dup)?;
        assert_eq!(arr(&reply["jobs"]).len(), 1);
        assert_eq!(ticket_of(&reply, &b), b2);
        check_job(&hub, &a, Status::Succeeded, Some(0), "a-done");
        assert_eq!(hub.fleet.job(&a).unwrap().state.ended, Some(a_ended));
        check_job(&hub, &b, Status::Running, None, "b2");
        check_job(&hub, &c, Status::Queued, None, "");
        check_cap(&hub, 2., 2., 2., 9.)?;
    }

    // Complete B alongside duplicate terminal for A: only now does C fit with a fresh ticket.
    let done_b = send(
        &mut hub,
        &[(&a, &a1, exit(9, "ignored")), (&b, &b2, exit(0, "b-done"))],
    )?;
    let c0 = ticket_of(&done_b, &c);
    assert!(c0["id"].is_string() && c0["id"] != a0["id"] && c0["id"] != b0["id"]);
    assert_eq!(c0["revision"], 0);
    let b_ended = hub.fleet.job(&b).unwrap().state.ended.expect("B ended");
    check_cap(&hub, 3., 1., 1., 9.)?;

    // A and B are closed. Neither can finish C, even when reported under C's ID.
    let replay = send(
        &mut hub,
        &[
            (&a, &a1, exit(1, "")),
            (&b, &b2, exit(1, "")),
            (&c, &b2, exit(0, "bad")),
        ],
    )?;
    assert_eq!(ticket_of(&replay, &c), c0);
    check_job(&hub, &c, Status::Running, None, "");
    check_cap(&hub, 3., 1., 1., 9.)?;
    let done_c = send(&mut hub, &[(&c, &c0, exit(0, "c-done"))])?;
    assert_eq!(done_c["jobs"], json!([]));
    let c_ended = hub.fleet.job(&c).unwrap().state.ended.expect("C ended");
    let replay = send(
        &mut hub,
        &[
            (&a, &a1, exit(1, "")),
            (&b, &b2, exit(1, "")),
            (&c, &c0, exit(1, "")),
        ],
    )?;
    assert_eq!(replay["jobs"], json!([]));
    check_cap(&hub, 0., 4., 4., 10.)?;

    drop(hub);
    let hub = crate::Hub::open(cfg)?;
    check_cap(&hub, 0., 4., 4., 10.)?;
    for (id, log, ended) in [
        (&a, "a-done", a_ended),
        (&b, "b-done", b_ended),
        (&c, "c-done", c_ended),
    ] {
        check_job(&hub, id, Status::Succeeded, Some(0), log);
        let j = hub.fleet.job(id).unwrap();
        assert_eq!(j.state.ended, Some(ended));
        assert!(j.state.execution.as_ref().unwrap().finished);
        let row = hub.store.query(&json!({"kind":"jobs","id":id}))?;
        assert_eq!(row["item"]["log"], log);
    }
    Ok(())
}
