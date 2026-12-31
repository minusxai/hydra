use super::*;

#[test]
fn a_job_over_its_limit_fails_even_when_its_device_never_answers() -> Result<()> {
    let minute = 60_000;
    for (limit, minutes) in [(json!({"timeoutMinutes":5}), 5), (json!({}), 360)] {
        let mut f = fleet();
        launch(
            &mut f,
            json!([
                spec("slow", limit),
                spec("after", json!({"needs":["slow"]}))
            ]),
        )?;
        heartbeat(&mut f, "pc", json!({}));
        let start = job(&f, "slow")["started"].as_i64().unwrap();
        f.set_seen("pc", start + minutes * minute);
        f.expire(start + minutes * minute - 1)?;
        assert_eq!(job(&f, "slow")["status"], "running");
        f.expire(start + minutes * minute)?;
        assert_eq!(job(&f, "slow")["status"], "cancelling");
        // The device stops the container and reports how it ended.
        finish(&mut f, "slow", 137);
        assert_eq!(job(&f, "slow")["status"], "failed");
        assert_eq!(
            job(&f, "slow")["error"],
            format!("Timed out after {minutes} minutes")
        );
        assert_eq!(job(&f, "after")["status"], "skipped");
        assert_eq!(f.data["workflows"][0]["status"], "failed");
    }
    // Nothing waits for a device that is gone, whether the job timed out or was cancelled.
    for (cancel, status) in [(false, "failed"), (true, "cancelled")] {
        let mut f = fleet();
        let run = launch(&mut f, json!([spec("slow", json!({"timeoutMinutes":1}))]))?;
        heartbeat(&mut f, "pc", json!({}));
        if cancel {
            f.cancel_workflow(s(&run["id"]))?;
        }
        f.set_seen("pc", 0);
        let start = job(&f, "slow")["started"].as_i64().unwrap();
        f.expire(start + 1)?;
        assert_eq!(truth(&job(&f, "slow")["ended"]), cancel);
        f.expire(start + minute)?;
        assert_eq!(job(&f, "slow")["status"], status);
        assert_eq!(f.device("pc")?["free"], 4);
        assert!(arr(&heartbeat(&mut f, "pc", json!({}))["jobs"]).is_empty());
    }
    Ok(())
}

#[test]
fn a_job_ends_when_an_online_device_never_reports_it() -> Result<()> {
    let minute = 60_000;
    let start = |f: &mut Fleet| -> Result<i64> {
        launch(f, json!([spec("slow", json!({"timeoutMinutes":5}))]))?;
        heartbeat(f, "pc", json!({}));
        Ok(job(f, "slow")["started"].as_i64().unwrap())
    };
    let mut f = fleet();
    let limit = start(&mut f)? + 5 * minute;
    f.set_seen("pc", limit + 2 * minute);
    f.expire(limit + 2 * minute - 1)?;
    assert_eq!(job(&f, "slow")["status"], "cancelling");
    f.expire(limit + 2 * minute + 1)?;
    assert_eq!(job(&f, "slow")["status"], "failed");

    // After a hub restart the device first gets the time to report a result.
    let mut f = fleet();
    let limit = start(&mut f)? + 5 * minute;
    f.nodes.clear();
    f.started = limit;
    f.expire(limit)?;
    assert_eq!(job(&f, "slow")["status"], "running");
    f.expire(limit + 90_000)?;
    assert_eq!(job(&f, "slow")["status"], "failed");

    // Losing a service explains the end better than the limit does.
    let mut f = fleet();
    let limit = start(&mut f)? + 5 * minute;
    f.jobs[0].state.service_error = Some("Service lost".into());
    f.jobs[0].state.status = Status::Cancelling;
    f.set_seen("pc", 0);
    f.expire(limit)?;
    assert_eq!(job(&f, "slow")["status"], "interrupted");
    assert_eq!(job(&f, "slow")["error"], "Service lost");

    // A refusal that crossed the cancellation is the last word on the job.
    let mut f = fleet();
    start(&mut f)?;
    let run = f.data["workflows"][0]["id"].clone();
    f.cancel_workflow(s(&run))?;
    let id = s(&job(&f, "slow")["id"]).to_owned();
    heartbeat(
        &mut f,
        "pc",
        json!({"runs":{id:{"incompatible":"No such tool"}}}),
    );
    assert_eq!(job(&f, "slow")["status"], "cancelled");
    Ok(())
}

#[test]
fn unavailable_docker_cannot_release_a_container_or_acknowledge_its_cancellation() -> Result<()> {
    let mut f = fleet();
    launch(&mut f, json!([spec("check", json!({"cpu":4, "ram":3}))]))?;
    let offer = heartbeat(&mut f, "pc", json!({"executionVersion":1}));
    let assigned = &offer["jobs"][0];
    assert_eq!(assigned["key"], "check");
    let id = s(&assigned["id"]);
    let ticket = &assigned["execution"]["ticket"];
    let run = f.data["workflows"][0]["id"].clone();
    f.repository(
        json!({"id":"check","repoId":7,"repo":"example/project","sha":"a".repeat(40),
        "event":"push","number":0,"lanes":["build"]}),
    )?;
    f.cancel_workflow(s(&run))?;

    // Neither a timeout nor an explicit CLI failure proves a container stopped.
    for fault in [
        json!({"linuxError":"Command timed out"}),
        json!({"linuxError":"Cannot connect to the Docker daemon","engineDown":true}),
    ] {
        let response = heartbeat(&mut f, "pc", fault);
        assert_eq!(response["jobs"][0]["id"], id);
        assert_eq!(response["jobs"][0]["execution"]["ticket"], *ticket);
        f.expire(now())?;
        let d = f.device("pc")?;
        assert_eq!(d["used"], 4);
        assert_eq!(d["ramFree"], 2);
        assert_eq!(d["diskFree"], 9);
        assert!(f.busy("pc", true));
        assert_eq!(job(&f, "check")["status"], "cancelling");
        assert_eq!(job(&f, "build")["status"], "queued");
        // The same ticket and cancellation must survive a hub restart.
        let mut checkpoint = stored(&f);
        checkpoint["nodes"] = json!({});
        f = Fleet::new(f.config.clone(), checkpoint)?;
    }
    heartbeat(
        &mut f,
        "pc",
        json!({
            "executionVersion":1, "tickets":{id:ticket}, "runs":{id:{"exit":137}}
        }),
    );
    assert_eq!(job(&f, "check")["status"], "cancelled");
    assert_eq!(job(&f, "build")["status"], "running");
    Ok(())
}

#[test]
fn a_cancelled_command_does_not_wait_for_a_device_that_is_gone() -> Result<()> {
    let mut f = fleet();
    f.submit(&json!({"command":"true","device":"pc","cpu":1,"ram":1}))?;
    let id = f.jobs[0].id.clone();
    heartbeat(&mut f, "pc", json!({}));
    f.expire(now() + 86_400_000 * 2)?;
    assert_eq!(
        f.jobs[0].state.status,
        Status::Running,
        "a command has no limit"
    );
    f.cancel(&id)?;
    f.set_seen("pc", now());
    f.expire(now())?;
    assert_eq!(f.jobs[0].state.status, Status::Cancelling);
    f.set_seen("pc", 0);
    f.expire(now())?;
    assert_eq!(f.jobs[0].state.status, Status::Cancelled);
    Ok(())
}

#[test]
fn a_refused_job_waits_for_devices_that_have_not_reported_since_a_restart() -> Result<()> {
    let mut f = fleet();
    launch(&mut f, json!([spec("test", json!({}))]))?;
    f.jobs[0].requeue();
    f.jobs[0]
        .placement
        .rejected
        .insert("mac".into(), "No such tool".into());
    f.nodes.clear();
    heartbeat(&mut f, "mac", json!({}));
    assert_eq!(job(&f, "test")["status"], "queued");
    heartbeat(&mut f, "pc", json!({}));
    assert_eq!(job(&f, "test")["device"], "pc");
    Ok(())
}

#[test]
fn an_upgrade_ends_jobs_of_kinds_that_no_longer_exist() -> Result<()> {
    let data = json!({"nodes":{},"volumes":[],
        "workflows":[{"id":"w","managed":true,"status":"running","jobs":["b"]}],
        "jobs":[{"id":"a","lease":true,"status":"running","device":"pc"},
            {"id":"b","workflow":"w","nativeMain":true,"status":"queued"}]});
    let mut f = Fleet::new(fleet().config, data).unwrap();
    heartbeat(&mut f, "pc", json!({}));
    assert!(f.jobs.iter().all(|j| j.state.status == Status::Interrupted));
    assert_eq!(f.data["workflows"][0]["status"], "interrupted");
    assert_eq!(f.device("pc")?["free"], 4);
    Ok(())
}

#[test]
fn an_unreadable_queued_job_ends_only_its_own_run() -> Result<()> {
    let mut f = fleet();
    let after = |key: &str| json!({"needs":[key]});
    for key in ["open", "ended", "fine"] {
        launch(
            &mut f,
            json!([
                spec(key, json!({"waitForMain":key == "open"})),
                spec(&format!("{key}-next"), after(key))
            ]),
        )?;
    }
    finish(&mut f, "ended", 0);
    let mut data = stored(&f);
    for j in list(&mut data["jobs"]) {
        match s(&j["key"]) {
            "open" => j["cpu"] = json!("one"),
            "ended" => j["exit"] = json!("zero"),
            _ => {}
        }
    }
    let mut f = Fleet::new(f.config, data).unwrap();
    assert!(f
        .jobs
        .iter()
        .all(|j| j.spec.step.key.as_deref() != Some("ended")));
    assert_eq!(job(&f, "open")["status"], "interrupted");
    assert!(s(&job(&f, "open")["error"]).contains("(cpu)"));
    heartbeat(&mut f, "pc", json!({}));
    finish(&mut f, "fine", 0);
    assert_eq!(job(&f, "open-next")["status"], "skipped");
    assert_eq!(
        job(&f, "ended-next")["status"],
        "running",
        "it had been placed already"
    );
    finish(&mut f, "ended-next", 0);
    finish(&mut f, "fine-next", 0);
    let status: Vec<_> = f.workflows().iter().map(|w| s(&w["status"])).collect();
    assert_eq!(status, ["succeeded", "failed", "failed"]);
    Ok(())
}
