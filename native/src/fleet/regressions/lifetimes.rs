use super::*;

#[test]
fn persistent_service_lends_idle_cpu_but_never_memory_to_volume_jobs() -> Result<()> {
    let mut f = fleet();
    let id = ready_volume(&mut f)?;
    let intent = persistent(&id, false, 0.);
    let offer = heartbeat(&mut f, "pc", json!({"persistent":[intent]}));
    assert_eq!(offer["persistent"], json!([intent["id"]]));
    assert_eq!(f.device("pc")?["reserved"], 2);
    assert_eq!(f.device("pc")?["lendable"], 0);

    heartbeat(
        &mut f,
        "pc",
        json!({"persistent":[persistent(&id,true,1.)]}),
    );
    let task = f.submit(&json!({"volume":id,"command":"true","cpu":3,"ram":2}))?;
    assert_eq!(task["status"], "running");
    assert_eq!(task["borrowed"], 1);
    for (usage, limit) in [(1.25, 2.75), (2., 2.), (0., 3.)] {
        heartbeat(
            &mut f,
            "pc",
            json!({"persistent":[persistent(&id,true,usage)]}),
        );
        assert_eq!(f.jobs[0].placement.limit, Some(limit));
        let d = f.device("pc")?;
        assert!(n(&d["used"]) <= 4.);
        assert_eq!(d["ramFree"], 1);
        assert_eq!(d["diskFree"], 5);
    }
    let queued = f.submit(&json!({"device":"pc","command":"true","cpu":1,"ram":2}))?;
    assert_eq!(queued["status"], "queued");
    heartbeat(
        &mut f,
        "pc",
        json!({"persistent":[persistent(&id,true,1.)],
        "runs":{(s(&task["id"])):{"exit":0}}}),
    );
    assert_eq!(f.jobs[0].state.status, Status::Running);
    assert_eq!(f.resources()["services"][0]["status"], "ready");
    Ok(())
}

#[test]
fn model_assignment_is_atomic_and_can_move_a_flexible_service_to_another_gpu() -> Result<()> {
    let mut f = fleet();
    let mut j = consumer("test");
    j["services"]["restricted"] = model();
    j["services"]["restricted"]["requires"] = json!({"gpu":"metal","gpuMemory":16});
    assert!(launch(&mut f, json!([j])).is_err());
    assert_eq!(f.device("mac")?["gpuReserved"], 0);
    assert!(f.leases.is_empty());
    f.config["other"] = json!({"cpu":4,"ram":4,"disk":10});
    let mut cuda = worker("mac");
    cuda["capabilities"]["accelerator"]["gpu"] = json!("cuda");
    f.report("other", &cuda, "")?;
    launch(&mut f, json!([j]))?;
    assert_eq!(
        job(&f, "test")["serviceDevices"],
        json!({"model":"other","restricted":"mac"})
    );
    assert_eq!(f.device("mac")?["gpuReserved"], 16);
    assert_eq!(f.device("other")?["gpuReserved"], 24);
    Ok(())
}

#[test]
fn live_gpu_availability_and_teardown_ack_gate_new_workflows() -> Result<()> {
    let mut f = fleet();
    let mut low = worker("mac");
    low["capabilities"]["accelerator"]["freeGpuMemory"] = json!(23);
    f.report("mac", &low, "")?;
    assert_eq!(launch(&mut f, json!([consumer("a")]))?["status"], "queued");
    let lease = heartbeat(&mut f, "mac", json!({}))["leases"][0]["id"].clone();
    assert!(lease.is_string());
    let second = launch(&mut f, json!([consumer("b")]))?;
    assert_eq!(second["status"], "queued");
    heartbeat(
        &mut f,
        "mac",
        json!({"serviceReports":{(s(&lease)):{"error":true}}}),
    );
    assert_eq!(job(&f, "a")["status"], "interrupted");
    assert_eq!(job(&f, "b")["status"], "queued");
    heartbeat(&mut f, "mac", json!({}));
    assert_eq!(job(&f, "b")["status"], "queued");
    heartbeat(&mut f, "mac", json!({"serviceReports":{}}));
    assert_eq!(job(&f, "b")["status"], "running");
    assert_eq!(job(&f, "a")["attempt"], 1);
    f.cancel_workflow(s(&second["id"]))?;
    assert_eq!(heartbeat(&mut f, "mac", json!({}))["leases"], json!([]));
    assert_eq!(f.device("mac")?["gpuReserved"], 24);
    heartbeat(&mut f, "mac", json!({"serviceReports":{}}));
    assert_eq!(f.device("mac")?["gpuReserved"], 0);
    Ok(())
}

#[test]
fn service_loss_invalidates_credentials_and_cancels_delivered_consumers() -> Result<()> {
    for cause in ["disappeared", "replaced", "disconnected"] {
        let mut f = fleet();
        launch(&mut f, json!([consumer("a"), consumer("b")]))?;
        let lease = heartbeat(&mut f, "mac", json!({}))["leases"][0]["id"].clone();
        let mut ready = json!({"serviceReports":{(s(&lease)):{"endpoint":endpoint()}}});
        heartbeat(&mut f, "mac", ready.clone());
        let jobs = heartbeat(&mut f, "pc", json!({}));
        assert_eq!(arr(&jobs["jobs"]).len(), 2);
        assert_eq!(f.endpoints.len(), 1);
        match cause {
            "disappeared" => {
                heartbeat(&mut f, "mac", json!({}));
            }
            "replaced" => {
                ready["serviceReports"][s(&lease)]["endpoint"]["token"] = json!("b".repeat(64));
                heartbeat(&mut f, "mac", ready);
            }
            _ => {
                f.set_seen("pc", now() + 91_000);
                f.expire(now() + 91_000)?;
            }
        }
        assert!(f.endpoints.is_empty());
        assert!(f.jobs.iter().all(|j| j.state.status == Status::Cancelling));
        finish(&mut f, "a", 137);
        finish(&mut f, "b", 137);
        assert_eq!(f.data["workflows"][0]["status"], "failed");
    }
    Ok(())
}

#[test]
fn inference_worker_only_receives_leases_and_cannot_redirect_the_endpoint() -> Result<()> {
    let mut f = fleet();
    f.config["mac"]["inferenceOwner"] = json!(2);
    let mut node = worker("mac");
    merge(
        &mut node,
        json!({"runner":"example/project","ci":[{"name":"fake"}]}),
    );
    f.report("mac", &node, "")?;
    assert!(f.jobs.is_empty());
    let d = f.device("mac")?;
    assert!(f
        .reserve(&d, ProfileId::try_from("a".repeat(64)).unwrap(), None)
        .is_err());
    assert!(f
        .submit(&json!({"device":"mac","command":"true","cpu":1,"ram":1}))
        .is_err());
    assert!(f
        .create(&json!({"device":"mac","name":"dev","disk":1}))
        .is_err());
    launch(&mut f, json!([consumer("test")]))?;
    let out = f.report("mac", &node, "")?;
    assert_eq!(out["jobs"], json!([]));
    assert_eq!(out["volumes"], json!([]));
    assert_eq!(arr(&out["leases"]).len(), 1);
    node["serviceReports"] = json!({(s(&out["leases"][0]["id"])):{"endpoint":endpoint()}});
    assert!(f.report("mac", &node, "100.65.0.2").is_err());
    assert!(f.endpoints.is_empty());
    f.report("mac", &node, "100.65.0.1")?;
    assert_eq!(
        heartbeat(&mut f, "pc", json!({}))["jobs"][0]["endpoints"]["model"],
        endpoint()
    );
    Ok(())
}

#[test]
fn persistent_reservation_survives_restart_and_releases_only_on_confirmed_removal() -> Result<()> {
    let mut f = fleet();
    let id = ready_volume(&mut f)?;
    let intent = persistent(&id, false, 0.);
    heartbeat(&mut f, "pc", json!({"persistent":[intent]}));
    let scan = json!({"persistent":[persistent(&id,true,0.5)]});
    heartbeat(&mut f, "pc", scan.clone());
    let services = &f.resources()["services"];
    assert_eq!(f.state()["services"], *services);
    let service = &services[0];
    assert_eq!(service["lifetime"], "persistent");
    assert_eq!(service["id"], intent["id"]);
    assert_eq!(service["node"], "pc");
    assert_eq!(service["volume"], id);
    assert_eq!(service["name"], "editor");
    assert_eq!(service["cpu"], 2);
    assert_eq!(service["ram"], 2);
    assert_eq!(service["status"], "ready");
    assert_eq!(f.device("pc")?["lendable"], 1.5);

    // A failed snapshot cannot confirm removal, even if it includes an empty list.
    for incomplete in [json!({}), json!({"engineDown":true,"persistent":[]})] {
        let offer = heartbeat(&mut f, "pc", incomplete);
        assert_eq!(offer["persistent"], json!([]));
        assert_eq!(f.resources()["services"][0]["status"], "unavailable");
        assert_eq!(f.device("pc")?["reserved"], 2);
        assert_eq!(f.device("pc")?["lendable"], 0);
        heartbeat(&mut f, "pc", scan.clone());
        assert_eq!(f.resources()["services"][0]["status"], "ready");
    }

    let mut f = Fleet::new(f.config.clone(), f.durable_data())?;
    heartbeat(&mut f, "pc", json!({}));
    assert_eq!(f.resources()["services"][0]["status"], "unavailable");
    assert_eq!(f.device("pc")?["lendable"], 0);
    heartbeat(&mut f, "mac", json!({"persistent":[]}));
    assert_eq!(f.device("pc")?["reserved"], 2);
    assert_eq!(f.device("pc")?["ramFree"], 3);
    assert!(f.call("remove", json!({"id":id})).is_err());
    heartbeat(&mut f, "pc", scan);
    assert_eq!(f.resources()["services"][0]["status"], "ready");
    assert_eq!(f.device("pc")?["reserved"], 2);
    heartbeat(&mut f, "pc", json!({"persistent":[]}));
    assert_eq!(f.resources()["services"], json!([]));
    let d = f.device("pc")?;
    assert_eq!(d["free"], 4);
    assert_eq!(d["ramFree"], 5);
    assert_eq!(d["diskFree"], 5);
    assert_eq!(f.state()["volumes"][0]["status"], "ready");
    f.call("remove", json!({"id":id}))?;
    Ok(())
}

#[test]
fn persistent_service_grant_waits_for_real_capacity_and_uses_the_exact_container() -> Result<()> {
    for busy in [json!({"cpu":3,"ram":1}), json!({"cpu":1,"ram":4})] {
        let mut f = fleet();
        let id = ready_volume(&mut f)?;
        let mut command = json!({"device":"pc","command":"true"});
        merge(&mut command, busy);
        let job = f.submit(&command)?;
        let mut intent = persistent(&id, false, 0.);
        let offer = heartbeat(&mut f, "pc", json!({"persistent":[intent]}));
        assert_eq!(offer["persistent"], json!([]));
        assert_eq!(f.resources()["services"][0]["status"], "pending");
        assert_eq!(f.device("pc")?["reserved"], 0);
        assert!(f.call("remove", json!({"id":id})).is_err());
        // The operator can replace an unstarted container before room opens up.
        intent["id"] = json!("b".repeat(64));
        heartbeat(
            &mut f,
            "pc",
            json!({"persistent":[intent],"runs":{(s(&job["id"])):{"exit":0}}}),
        );
        let offer = heartbeat(&mut f, "pc", json!({"persistent":[intent]}));
        assert_eq!(offer["persistent"], json!([intent["id"]]));
        assert_eq!(f.device("pc")?["reserved"], 2);
        assert_eq!(f.resources()["services"][0]["status"], "starting");
    }
    Ok(())
}

#[test]
fn last_consumer_releases_only_its_on_demand_service() -> Result<()> {
    let mut f = fleet();
    let v = f.create(&json!({"name":"files","device":"mac","disk":1}))?;
    let id = s(&v["id"]);
    heartbeat(&mut f, "mac", json!({"volumes":{(id):{"ready":true}}}));
    heartbeat(
        &mut f,
        "mac",
        json!({"persistent":[persistent(id,false,0.)]}),
    );
    let scan = json!({"persistent":[persistent(id,true,1.)]});
    heartbeat(&mut f, "mac", scan.clone());
    launch(&mut f, json!([consumer("generate")]))?;
    let offer = heartbeat(&mut f, "mac", scan.clone());
    let lease = s(&offer["leases"][0]["id"]);
    assert!(!lease.is_empty());
    let mut ready = scan.clone();
    ready["serviceReports"] = json!({(lease):{"endpoint":endpoint()}});
    heartbeat(&mut f, "mac", ready);
    let inventory = f.resources();
    assert_eq!(arr(&inventory["services"]).len(), 2);
    for service in arr(&inventory["services"]) {
        assert_eq!(service["status"], "ready");
        assert_eq!(service["node"], "mac");
    }
    heartbeat(&mut f, "pc", json!({}));
    finish(&mut f, "generate", 0);
    let mut removed = scan;
    removed["serviceReports"] = json!({});
    let stopped = heartbeat(&mut f, "mac", removed);
    assert_eq!(stopped["leases"], json!([]));
    assert_eq!(stopped["persistent"], offer["persistent"]);
    let remaining = &f.resources()["services"];
    assert_eq!(arr(remaining).len(), 1);
    assert_eq!(remaining[0]["lifetime"], "persistent");
    assert_eq!(remaining[0]["status"], "ready");
    assert_eq!(f.device("mac")?["ramFree"], 2);
    Ok(())
}

#[test]
fn concurrent_service_requests_cannot_spend_the_same_capacity_twice() -> Result<()> {
    let mut f = fleet();
    let first = ready_volume(&mut f)?;
    let v = f.create(&json!({"name":"other","device":"pc","disk":1}))?;
    let second = s(&v["id"]);
    heartbeat(&mut f, "pc", json!({"volumes":{(second):{"ready":true}}}));
    let mut a = persistent(&first, false, 0.);
    a["cpu"] = json!(3);
    let b = json!({"id":"b".repeat(64),"volume":second,"name":"db","cpu":3,"ram":2,
        "state":"created","usage":0.});
    let offer = heartbeat(&mut f, "pc", json!({"persistent":[a,b]}));
    assert_eq!(arr(&offer["persistent"]).len(), 1);
    assert_eq!(f.device("pc")?["reserved"], 3);
    let retry = heartbeat(&mut f, "pc", json!({"persistent":[b,a]}));
    assert_eq!(retry["persistent"], offer["persistent"]);
    let (mut running, waiting) = if offer["persistent"][0] == a["id"] {
        (a, b)
    } else {
        (b, a)
    };
    // A job may borrow idle cores. Another persistent grant cannot.
    running["state"] = json!("running");
    let idle = heartbeat(&mut f, "pc", json!({"persistent":[waiting,running]}));
    assert_eq!(idle["persistent"], json!([]));
    assert_eq!(f.device("pc")?["lendable"], 3);
    let next = heartbeat(&mut f, "pc", json!({"persistent":[waiting]}));
    assert_eq!(next["persistent"], json!([waiting["id"]]));
    assert_eq!(f.device("pc")?["reserved"], 3);
    Ok(())
}

#[test]
fn persistent_claims_are_bound_to_the_volume_owner() -> Result<()> {
    let mut f = fleet();
    let id = ready_volume(&mut f)?;
    let mut report = worker("mac");
    report["persistent"] = json!([persistent(&id, false, 0.)]);
    assert!(f.report("mac", &report, "").is_err());
    assert_eq!(f.resources()["services"], json!([]));
    assert_eq!(f.device("mac")?["reserved"], 0);

    let intent = persistent(&id, false, 0.);
    heartbeat(&mut f, "pc", json!({"persistent":[intent]}));
    let mut malformed = worker("pc");
    malformed["persistent"] = json!([intent, intent]);
    assert!(f.report("pc", &malformed, "").is_err());
    malformed["persistent"] = json!([intent]);
    malformed["persistent"][0]["cpu"] = json!(1);
    assert!(f.report("pc", &malformed, "").is_err());
    assert_eq!(f.device("pc")?["reserved"], 2);
    Ok(())
}

#[test]
fn exited_service_is_unavailable_and_never_receives_a_start_grant() -> Result<()> {
    for was_granted in [false, true] {
        let mut f = fleet();
        let id = ready_volume(&mut f)?;
        let mut intent = persistent(&id, false, 0.);
        if was_granted {
            heartbeat(&mut f, "pc", json!({"persistent":[intent]}));
        }
        intent["state"] = json!("unavailable");
        let offer = heartbeat(&mut f, "pc", json!({"persistent":[intent]}));
        assert_eq!(offer["persistent"], json!([]));
        assert_eq!(f.resources()["services"][0]["status"], "unavailable");
        assert_eq!(f.resources()["services"][0]["reserved"], was_granted);
        assert_eq!(f.device("pc")?["reserved"], if was_granted { 2 } else { 0 });
        heartbeat(&mut f, "pc", json!({"persistent":[]}));
        assert_eq!(f.device("pc")?["reserved"], 0);
    }
    Ok(())
}
