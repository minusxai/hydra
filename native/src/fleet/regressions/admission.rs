use super::*;

#[test]
fn throttling_rounds_down_to_available_hundredths_of_a_core() {
    for i in 0..=500 {
        let cores = i as f64 / 100.;
        assert_eq!(throttle(6., cores), cores);
    }
    assert_eq!(throttle(1., 0.009), 0.);
}

#[test]
fn parallel_parents_must_both_finish_across_restart_before_join_runs() -> Result<()> {
    let mut f = fleet();
    launch(
        &mut f,
        json!([
            spec("join", json!({"needs":["left","right"]})),
            spec("left", json!({"arch":"x64"})),
            spec("right", json!({"arch":"arm64"}))
        ]),
    )?;
    assert_eq!(job(&f, "left")["device"], "pc");
    assert_eq!(job(&f, "right")["device"], "mac");
    finish(&mut f, "left", 0);
    assert_eq!(job(&f, "join")["status"], "queued");
    let mut f = Fleet::new(f.config.clone(), stored(&f)).unwrap();
    finish(&mut f, "right", 0);
    assert_eq!(job(&f, "join")["status"], "running");
    finish(&mut f, "join", 0);
    assert_eq!(f.data["workflows"][0]["status"], "succeeded");
    Ok(())
}

#[test]
fn cancelling_one_run_waits_for_delivered_work_and_leaves_other_runs_alone() -> Result<()> {
    let mut f = fleet();
    let first = launch(
        &mut f,
        json!([
            spec("build", json!({})),
            spec("publish", json!({"needs":["build"]}))
        ]),
    )?;
    heartbeat(&mut f, "pc", json!({}));
    launch(&mut f, json!([spec("other", json!({}))]))?;
    f.cancel_workflow(s(&first["id"]))?;
    assert_eq!(job(&f, "build")["status"], "cancelling");
    assert_eq!(job(&f, "publish")["status"], "cancelled");
    finish(&mut f, "build", 137);
    assert_eq!(f.data["workflows"][1]["status"], "cancelled");
    assert_eq!(job(&f, "other")["status"], "running");
    Ok(())
}

#[test]
fn disconnect_moves_only_undelivered_work() -> Result<()> {
    let mut f = fleet();
    launch(&mut f, json!([spec("build", json!({}))]))?;
    assert_eq!(job(&f, "build")["device"], "pc");
    f.set_seen("pc", 0);
    f.expire(now())?;
    assert_eq!(job(&f, "build")["device"], "mac");
    heartbeat(&mut f, "mac", json!({}));
    f.set_seen("mac", 0);
    heartbeat(&mut f, "pc", json!({}));
    f.expire(now())?;
    assert_eq!(job(&f, "build")["device"], "mac");
    assert_eq!(job(&f, "build")["attempt"], 1);
    Ok(())
}

#[test]
fn all_image_preflights_rejected_ends_the_workflow() -> Result<()> {
    let mut f = fleet();
    launch(
        &mut f,
        json!([spec("build", json!({"services":{"db":{"image":"db"}}}))]),
    )?;
    for id in ["pc", "mac"] {
        let offer = heartbeat(&mut f, id, json!({}));
        assert_eq!(offer["jobs"][0]["key"], "build");
        heartbeat(
            &mut f,
            id,
            json!({"runs":{(s(&offer["jobs"][0]["id"])):{"incompatible":"wrong image"}}}),
        );
    }
    assert_eq!(job(&f, "build")["status"], "interrupted");
    let build = job(&f, "build");
    let reason = s(&build["error"]);
    assert!(reason.contains("pc") && reason.contains("mac") && reason.contains("wrong image"));
    assert_eq!(f.data["workflows"][0]["status"], "failed");
    Ok(())
}

#[test]
fn docker_services_and_volumes_compete_for_disk_only() -> Result<()> {
    let mut f = fleet();
    let fields = json!({"device":"pc","services":{"db":{"image":"db","requires":{"cpu":2,"ram":2,"disk":2}}}});
    launch(
        &mut f,
        json!([spec("a", fields.clone()), spec("b", fields)]),
    )?;
    let d = f.device("pc")?;
    assert_eq!(d["serviceCpu"], 2);
    assert_eq!(d["free"], 1);
    assert_eq!(d["ramFree"], 2);
    assert_eq!(d["diskFree"], 7);
    f.create(&json!({"name":"dev","device":"pc","disk":1}))?;
    let d = f.device("pc")?;
    assert_eq!(d["diskFree"], 6);
    assert_eq!(d["free"], 1);
    assert_eq!(d["ramFree"], 2);
    assert_eq!(job(&f, "b")["status"], "queued");
    finish(&mut f, "a", 0);
    assert_eq!(job(&f, "b")["status"], "running");
    Ok(())
}

#[test]
fn small_jobs_cannot_keep_an_older_large_one_waiting() -> Result<()> {
    let mut f = fleet();
    let on_pc = |key: &str, cpu: u32| spec(key, json!({"device":"pc","cpu":cpu}));
    launch(&mut f, json!([on_pc("first", 2)]))?;
    launch(&mut f, json!([on_pc("large", 3)]))?;
    // Two cores are free, and only one of them is of no use to the large job.
    launch(&mut f, json!([on_pc("medium", 2)]))?;
    launch(&mut f, json!([on_pc("small", 1)]))?;
    assert_eq!(job(&f, "large")["status"], "queued");
    assert_eq!(job(&f, "small")["status"], "running");
    assert_eq!(job(&f, "medium")["status"], "queued");
    assert!(s(&job(&f, "medium")["waiting"]).contains("Leaves room for large"));
    finish(&mut f, "first", 0);
    assert_eq!(job(&f, "large")["status"], "running");
    assert_eq!(job(&f, "medium")["status"], "queued");
    finish(&mut f, "large", 0);
    assert_eq!(job(&f, "medium")["status"], "running");
    // A job that no online device could take holds nobody up.
    f.set_seen("mac", 1);
    launch(
        &mut f,
        json!([spec("away", json!({"device":"mac","cpu":4}))]),
    )?;
    launch(&mut f, json!([on_pc("last", 1)]))?;
    assert_eq!(job(&f, "last")["status"], "running");
    Ok(())
}

#[test]
fn queue_claim_counts_the_compute_a_volume_job_will_release() -> Result<()> {
    let mut f = fleet();
    let id = ready_volume(&mut f)?;
    let first = f.submit(&json!({"volume":id,"command":"true","cpu":2,"ram":3}))?;
    let on_pc = |key: &str, cpu, ram| spec(key, json!({"device":"pc","cpu":cpu,"ram":ram}));
    launch(&mut f, json!([on_pc("large", 3, 4)]))?;
    launch(&mut f, json!([on_pc("medium", 2, 2)]))?;
    launch(&mut f, json!([on_pc("small", 1, 1)]))?;
    assert_eq!(job(&f, "large")["status"], "queued");
    assert_eq!(job(&f, "medium")["status"], "queued");
    assert_eq!(job(&f, "small")["status"], "running");
    heartbeat(&mut f, "pc", json!({}));
    heartbeat(&mut f, "pc", json!({"runs":{(s(&first["id"])):{"exit":0}}}));
    assert_eq!(job(&f, "large")["status"], "running");
    assert_eq!(f.device("pc")?["diskFree"], 3);
    Ok(())
}

#[test]
fn queue_claim_cannot_wait_for_a_volume_to_release_its_disk() -> Result<()> {
    let mut f = fleet();
    let volume = f.create(&json!({"name":"files","device":"pc","disk":10}))?;
    let id = s(&volume["id"]);
    heartbeat(&mut f, "pc", json!({"volumes":{(id):{"ready":true}}}));
    launch(&mut f, json!([spec("build", json!({"device":"pc"}))]))?;
    let read = f.submit(&json!({"volume":id,"command":"true"}))?;
    assert_eq!(read["status"], "running");
    assert_eq!(job(&f, "build")["status"], "queued");
    heartbeat(&mut f, "pc", json!({}));
    heartbeat(&mut f, "pc", json!({"runs":{(s(&read["id"])):{"exit":0}}}));
    f.remove_volume(id)?;
    heartbeat(&mut f, "pc", json!({"volumes":{(id):{"removed":true}}}));
    assert_eq!(job(&f, "build")["status"], "running");
    Ok(())
}

#[test]
fn queue_claim_cannot_wait_for_a_persistent_service_to_stop() -> Result<()> {
    for (need, usage) in [
        (json!({"ram":4}), 2.),
        (json!({"cpu":3}), 2.),
        // The service's idle cores can run a command but cannot be re-reserved.
        (
            json!({"services":{"db":{"image":"db","requires":{"cpu":3}}}}),
            0.,
        ),
    ] {
        let mut f = fleet();
        let id = ready_volume(&mut f)?;
        heartbeat(
            &mut f,
            "pc",
            json!({"persistent":[persistent(&id,true,usage)]}),
        );
        let mut step = spec("large", json!({"device":"pc"}));
        merge(&mut step, need);
        launch(&mut f, json!([step]))?;
        let small = f.submit(&json!({"device":"pc","command":"true"}))?;
        assert_eq!(small["status"], "running");
        assert_eq!(job(&f, "large")["status"], "queued");
        heartbeat(
            &mut f,
            "pc",
            json!({"persistent":[persistent(&id,true,usage)]}),
        );
        heartbeat(
            &mut f,
            "pc",
            json!({"persistent":[],"runs":{(s(&small["id"])):{"exit":0}}}),
        );
        assert_eq!(job(&f, "large")["status"], "running");
    }
    Ok(())
}

#[test]
fn what_ran_before_a_job_had_to_wait_counts_as_room_to_come() -> Result<()> {
    let mut f = fleet();
    let on_pc = |key: &str, cpu: u32| spec(key, json!({"device":"pc","cpu":cpu}));
    launch(&mut f, json!([on_pc("running", 2)]))?;
    launch(&mut f, json!([on_pc("large", 3)]))?;
    // As if the large job were older and had waited for another job until now.
    f.jobs.swap(0, 1);
    f.jobs[0].state.placed_at = Some(1);
    launch(&mut f, json!([on_pc("small", 1)]))?;
    assert_eq!(job(&f, "large")["status"], "queued");
    assert_eq!(job(&f, "small")["status"], "running");
    Ok(())
}

#[test]
fn incompatible_toolchains_and_service_images_reject_the_whole_plan() {
    let mut f = fleet();
    heartbeat(
        &mut f,
        "pc",
        json!({"linux":{"arch":"x64","runtime":"linux/amd64","tools":{"7":"linux/arm64"}}}),
    );
    for (bad, reason) in [
        (
            json!({"checkout":true,"localOnly":true,"sourceId":7}),
            "toolchain linux/arm64",
        ),
        (
            json!({"services":{"db":{"image":"db","requires":{"arch":"arm64"}}}}),
            "db needs arm64",
        ),
    ] {
        let mut build = spec("build", bad);
        build["device"] = json!("pc");
        let err = launch(&mut f, json!([spec("valid", json!({})), build])).unwrap_err();
        assert!(err.to_string().contains(reason));
        assert!(f.jobs.is_empty());
        assert!(arr(&f.data["workflows"]).is_empty());
    }
}

#[test]
fn separate_owner_compute_accepts_compatible_jobs_and_persistent_volumes() -> Result<()> {
    let mut f = Fleet::new(
        json!({"mac":{"workerOwner":2,"cpu":4,"ram":4,"disk":10}}),
        json!({}),
    )
    .unwrap();
    heartbeat(&mut f, "mac", json!({}));
    assert!(launch(&mut f, json!([spec("wrong", json!({"arch":"x64"}))])).is_err());
    launch(&mut f, json!([spec("right", json!({"arch":"arm64"}))]))?;
    assert_eq!(
        heartbeat(&mut f, "mac", json!({}))["jobs"][0]["executionArch"],
        "arm64"
    );
    finish(&mut f, "right", 0);
    let w = f.create(&json!({"device":"mac","name":"dev","disk":1}))?;
    heartbeat(
        &mut f,
        "mac",
        json!({"volumes":{(s(&w["id"])):{"error":"Docker did not answer"}}}),
    );
    assert_eq!(f.volumes[0].status, VolumeStatus::Error);
    heartbeat(
        &mut f,
        "mac",
        json!({"volumes":{(s(&w["id"])):{"ready":true}}}),
    );
    assert!(f.volumes[0].error.is_none());
    f.submit(&json!({"volume":w["id"],"command":"true"}))?;
    assert_eq!(
        heartbeat(&mut f, "mac", json!({}))["jobs"][0]["volume"],
        w["id"]
    );
    Ok(())
}

#[test]
fn a_declared_image_goes_only_to_devices_that_build_for_that_event() -> Result<()> {
    let mut f = fleet();
    let own = json!({"image":{"dockerfile":"Dockerfile","inputs":["lock"]},"checkout":true,
        "localOnly":true,"sourceId":7,"repo":"example/project","sha":"a".repeat(40)});
    let with = |event: &str| {
        let mut fields = own.clone();
        fields["event"] = json!(event);
        json!([spec("build", fields)])
    };
    assert!(launch(&mut f, with("push")).is_err());
    let mut node = worker("pc");
    node["capabilities"]["imageBuilds"] = json!({"7":["push"]});
    // The operator's own image being absent does not matter to a declared one.
    node["linux"] = json!({"arch":"x64","runtime":"linux/amd64","tools":{"7":"missing"}});
    f.report("pc", &node, "")?;
    assert!(launch(&mut f, with("pull_request")).is_err());
    launch(&mut f, with("schedule"))?;
    assert_eq!(job(&f, "build")["device"], "pc");
    Ok(())
}
