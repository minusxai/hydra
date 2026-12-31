use super::*;

#[test]
fn execution_reports_are_bound_to_a_delivery_across_restart() -> Result<()> {
    let mut f = fleet();
    let job = f.submit(&json!({"command":"true","device":"pc"}))?;
    assert_eq!(
        (job["cpu"].as_u64(), job["ram"].as_u64()),
        (Some(1), Some(1))
    );
    let id = s(&job["id"]);
    let job_offer = heartbeat(&mut f, "pc", json!({"executionVersion":1}));
    let ticket = job_offer["jobs"][0]["execution"]["ticket"].clone();
    assert!(ticket["id"].is_string());
    let progress =
        json!({"executionVersion":1,"tickets":{(id):ticket},"runs":{(id):{"log":"one"}}});
    let next = heartbeat(&mut f, "pc", progress);
    let latest = next["jobs"][0]["execution"]["ticket"].clone();
    assert_eq!(latest["revision"], 1);
    let mut f = Fleet::new(f.config.clone(), stored(&f)).unwrap();
    for stale in [ticket, json!({"id":"other","revision":1}), Value::Null] {
        heartbeat(
            &mut f,
            "pc",
            json!({"tickets":{(id):stale},"runs":{(id):{"exit":1,"log":"old"}}}),
        );
        assert_eq!(f.job(id).unwrap().output.log.as_deref(), Some("one"));
        assert_eq!(f.job(id).unwrap().state.status, Status::Running);
    }
    f.cancel(id)?;
    let ack = json!({"tickets":{(id):latest},"runs":{(id):{"exit":137}}});
    heartbeat(&mut f, "pc", ack.clone());
    heartbeat(&mut f, "pc", ack);
    assert_eq!(f.job(id).unwrap().state.status, Status::Cancelled);
    assert!(
        f.job(id)
            .unwrap()
            .state
            .execution
            .as_ref()
            .unwrap()
            .finished
    );
    Ok(())
}

#[test]
fn offline_deadline_finishes_workflow_but_keeps_stop_until_ack() -> Result<()> {
    let mut f = fleet();
    launch(
        &mut f,
        json!([spec("slow", json!({"timeoutMinutes":1,"device":"pc"}))]),
    )?;
    let offer = heartbeat(&mut f, "pc", json!({"executionVersion":1}));
    let id = offer["jobs"][0]["id"].as_str().unwrap();
    let ticket = &offer["jobs"][0]["execution"]["ticket"];
    f.set_seen("pc", 0);
    f.expire(now() + 61000)?;
    assert_eq!(f.job(id).unwrap().state.status, Status::Failed);
    let mut f = Fleet::new(f.config.clone(), stored(&f)).unwrap();
    let offer = heartbeat(&mut f, "pc", json!({"runs":{(id):{"exit":0}}}));
    assert_eq!(offer["jobs"][0]["status"], "cancelling");
    assert_eq!(f.device("pc")?["pendingStops"], 1);
    assert!(f.state().get("pendingStops").is_none());
    let offer = heartbeat(
        &mut f,
        "pc",
        json!({"tickets":{(id):ticket},"runs":{(id):{"exit":137}}}),
    );
    assert_eq!(offer["jobs"], json!([]));
    assert_eq!(f.device("pc")?["online"], true);
    assert_eq!(f.resources()["jobs"][0]["observed"], "exited");
    assert_eq!(f.job(id).unwrap().state.status, Status::Failed);
    Ok(())
}

#[test]
fn pending_stop_survives_history_trimming_and_blocks_new_work() -> Result<()> {
    let mut f = fleet();
    let volume = ready_volume(&mut f)?;
    let j = f.submit(&json!({"command":"sleep 60","volume":volume}))?;
    let id = s(&j["id"]);
    let initial = heartbeat(&mut f, "pc", json!({"executionVersion":1}));
    let ticket = &initial["jobs"][0]["execution"]["ticket"];
    f.cancel(id)?;
    f.set_seen("pc", 0);
    f.expire(now() + 61000)?;
    f.jobs.clear();
    let mut f = Fleet::new(f.config.clone(), stored(&f)).unwrap();
    let next = f.submit(&json!({"command":"true","device":"pc"}))?;
    let stale = heartbeat(
        &mut f,
        "pc",
        json!({"executionVersion":1,"tickets":{(id):{"id":ticket["id"],"revision":7}},"runs":{(id):{"exit":0}}}),
    );
    assert_eq!(stale["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(stale["jobs"][0]["status"], "cancelling");
    assert!(stale["jobs"][0].get("command").is_none());
    assert_eq!(f.job(s(&next["id"])).unwrap().state.status, Status::Queued);
    assert!(f.call("remove", json!({"id":volume})).is_err());
    let ack = heartbeat(
        &mut f,
        "pc",
        json!({"executionVersion":1,"tickets":{(id):ticket},"runs":{(id):{"exit":137}}}),
    );
    assert_eq!(ack["jobs"][0]["id"], next["id"]);
    assert_ne!(ack["jobs"][0]["execution"]["ticket"]["id"], ticket["id"]);
    f.call("remove", json!({"id":volume}))?;
    Ok(())
}

#[test]
fn versioned_worker_cannot_complete_an_undelivered_job() -> Result<()> {
    let mut f = fleet();
    heartbeat(&mut f, "pc", json!({"executionVersion":1}));
    let job = f.submit(&json!({"command":"true","device":"pc"}))?;
    let id = s(&job["id"]);
    let offer = heartbeat(
        &mut f,
        "pc",
        json!({"executionVersion":1,"runs":{(id):{"exit":0,"log":"premature"}}}),
    );
    assert_eq!(offer["jobs"][0]["id"], id);
    assert_ne!(f.job(id).unwrap().output.log.as_deref(), Some("premature"));
    Ok(())
}

#[test]
fn inventory_distinguishes_placement_from_delivery_and_stale_acknowledgements() -> Result<()> {
    let mut f = fleet();
    launch(&mut f, json!([spec("build", json!({"device":"pc"}))]))?;
    let id = f.jobs[0].id.clone();
    let check = |f: &Fleet, status: &str, desired: &str, observed: &str| {
        let row = &f.resources()["jobs"][0];
        assert_eq!(row["status"], status);
        assert_eq!(row["desired"], desired);
        assert_eq!(row["observed"], observed);
    };
    check(&f, "running", "run", "assigned");
    let mut cancelled = f.clone();
    cancelled.cancel(&id)?;
    check(&cancelled, "cancelled", "stop", "neverStarted");
    let offer = heartbeat(&mut f, "pc", json!({"executionVersion":1}));
    let ticket = &offer["jobs"][0]["execution"]["ticket"];
    f.jobs[0].state.execution.as_mut().unwrap().offered_at = 0;
    check(&f, "running", "run", "unknown");
    let next = heartbeat(
        &mut f,
        "pc",
        json!({"executionVersion":1,"tickets":{(&id):ticket},"runs":{(&id):{"prepared":true}}}),
    );
    check(&f, "running", "run", "acknowledged");
    f.cancel(&id)?;
    check(&f, "cancelling", "stop", "acknowledged");
    f.jobs[0].state.execution.as_mut().unwrap().observed_at = Some(0);
    check(&f, "cancelling", "stop", "unknown");
    let latest = &next["jobs"][0]["execution"]["ticket"];
    heartbeat(
        &mut f,
        "pc",
        json!({"executionVersion":1,"tickets":{(&id):latest},"runs":{(&id):{"exit":137}}}),
    );
    check(&f, "cancelled", "stop", "exited");
    Ok(())
}

#[test]
fn requeue_discards_attempt_state_but_preserves_the_request_and_exclusions() -> Result<()> {
    let mut job = Job::from_json(&json!({
        "id":"j","command":"make","status":"running","workflow":"w",
        "created":5,"started":7,"attempt":1,"device":"pc","limit":2,"borrowed":1,
        "log":"old","telemetry":{"elapsed":10},"cacheResults":[{}],
        "rejected":{"pc":"wrong image"},"leases":{"db":"lease"},
        "serviceDevices":{"db":"pc"},"waitingSince":6,
        "sourceId":7,"futureField":true
    }))?;
    job.state.deliver(true, true);
    let first = job.state.execution.as_ref().unwrap().ticket.id.clone();
    job.requeue();
    assert_eq!(
        job.to_json(),
        json!({
            "id":"j","command":"make","status":"queued","workflow":"w",
            "created":5,"attempt":0,"device":"","borrowed":0,"log":"",
            "rejected":{"pc":"wrong image"},"sourceId":7,"futureField":true
        })
    );
    job.state.deliver(true, true);
    assert_ne!(first, job.state.execution.as_ref().unwrap().ticket.id);
    Ok(())
}

#[test]
fn positive_running_evidence_requires_a_current_ticket_and_a_fresh_worker() -> Result<()> {
    let mut f = fleet();
    let job = f.submit(&json!({"command":"true","device":"pc"}))?;
    let id = s(&job["id"]);
    let report = |f: &mut Fleet, ticket: &Value, run: Value| {
        let offer = heartbeat(
            f,
            "pc",
            json!({"executionVersion":1,"tickets":{(id):ticket},"runs":{(id):run}}),
        );
        offer["jobs"][0]["execution"]["ticket"].clone()
    };
    let observed = |f: &Fleet| f.resources()["jobs"][0]["observed"].clone();
    let first = report(&mut f, &Value::Null, json!({"running":true}));
    assert_eq!(observed(&f), "assigned");
    let next = report(&mut f, &first, json!({"prepared":true}));
    assert_eq!(observed(&f), "acknowledged");
    assert_eq!(report(&mut f, &first, json!({"running":true})), next);
    assert_eq!(observed(&f), "acknowledged");
    let last = report(&mut f, &next, json!({"running":true}));
    assert_eq!(observed(&f), "running");
    let mut restored = Fleet::new(f.config.clone(), stored(&f))?;
    assert_eq!(observed(&restored), "acknowledged");
    f.set_seen("pc", 0);
    assert_eq!(observed(&f), "unknown");
    report(&mut restored, &last, json!({"exit":0,"running":true}));
    assert_eq!(observed(&restored), "exited");
    Ok(())
}
