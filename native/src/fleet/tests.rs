// End-to-end scheduler inputs are worker reports and trusted plans. Exercise
// the transition kernel together with its JSON adapter and endpoint isolation.
use super::*;

fn worker(id: &str) -> Value {
    let mut d = json!({"volumeVersion":1,"workflowVersion":1,"arch":"x64","capabilities":{"version":2,"transport":true}});
    if id == "mac" {
        d["arch"] = json!("arm64");
        merge(
            &mut d["capabilities"],
            json!({"volumes":["models"],"tart":{"arch":"arm64","xcode":"26.6"},"accelerator":{"gpu":"metal","gpuMemory":32,"freeGpuMemory":24,"llama":true,"models":["models:/a.gguf"]}}),
        )
    }
    d
}
fn fleet() -> Fleet {
    let mut f = Fleet::new(
        json!({"pc":{"cpu":4,"ram":5,"disk":10,"repositoryIds":[7]},"mac":{"cpu":4,"ram":4,"disk":10,"guest":{"cpu":4,"ram":8}}}),
        json!({}),
    ).unwrap();
    for id in ["pc", "mac"] {
        f.report(id, &worker(id), "").unwrap();
    }
    f
}
fn job(key: &str) -> Value {
    json!({"key":key,"name":key,"command":"npm test","cpu":1,"ram":1,"requires":{"cpu":1,"ram":1},"services":{},"os":"linux","needs":[]})
}
/// What `workflow` makes of a compiled job.
pub(super) fn typed(mut spec: Value) -> Job {
    merge(&mut spec, json!({"id":"j","status":"queued"}));
    Job::from_json(&spec).unwrap()
}
fn submit(f: &mut Fleet, plan: Value) -> Value {
    f.call("workflow", json!({"plan":{"name":"sample","jobs":plan}}))
        .unwrap()
}
fn report(f: &mut Fleet, id: &str, extra: Value) -> Value {
    let mut d = worker(id);
    merge(&mut d, extra);
    f.report(id, &d, "").unwrap()
}

#[test]
fn workload_fingerprints_and_decisions_match_prior_hub() {
    let mut f = fleet();
    let spec = job("lint");
    let j = typed(spec.clone());
    let pc = identity(&j, &worker_with_id("pc"));
    let mac = identity(&j, &worker_with_id("mac"));
    assert_eq!(
        pc,
        "39b2f3c2e8819db782f3bf16c82fabc4cf17f00850dc349c812f4c1c0d595e90"
    );
    assert_eq!(
        mac,
        "bdcf225d230c0e4edf18f12f21deae54334862832360b7a9e9d3eb935a1127bc"
    );
    f.learning.insert(
        pc,
        json!({"samples":1,"runtime":12000,"wait":100,"failures":5}),
    );
    f.learning.insert(
        mac,
        json!({"samples":1,"runtime":4000,"wait":100,"failures":0}),
    );
    let (device, a) = f.decide(&j, &json!(1)).unwrap();
    assert_eq!(device, "mac");
    assert_eq!(a.mode, Some(crate::job::AllocationMode::Estimate));
    assert_eq!(a.draw, Some(1803989619));
    assert_eq!(a.options()[0].cost, Some(12700));
    submit(&mut f, json!([spec]));
    assert_eq!(f.jobs[0].placement.device, "mac");
    fn worker_with_id(id: &str) -> Value {
        let mut d = worker(id);
        d["id"] = json!(id);
        d
    }
}

#[test]
fn volumes_reserve_only_disk_and_serialize_writers_until_exit() -> Result<()> {
    let mut f = fleet();
    let v = f.call("create", json!({"device":"pc","disk":10,"name":" dev "}))?;
    let id = s(&v["id"]);
    assert_eq!(v["name"], "dev");
    assert!(f
        .call("create", json!({"device":"pc","disk":1,"name":"extra"}))
        .is_err());
    report(&mut f, "pc", json!({"volumes":{(id):{"ready":true}}}));
    let disk_only = json!({"name":"dev","id":id,"device":"pc","disk":10,"status":"ready"});
    assert_eq!(f.state()["volumes"][0], disk_only);
    assert_eq!(f.durable_data()["volumes"][0], disk_only);
    let d = f.device("pc")?;
    assert_eq!(d["free"], 4);
    assert_eq!(d["ramFree"], 5);
    assert_eq!(d["diskFree"], 0);
    assert_eq!(d["reserved"], 0);

    // No scratch disk is needed when /work is already reserved by the volume.
    let task = f.call(
        "submit",
        json!({"volume":id,"command":"true","cpu":2,"ram":3}),
    )?;
    assert_eq!(task["status"], "running");
    let next = f.call("submit", json!({"volume":id,"command":"true"}))?;
    assert_eq!(next["status"], "queued");
    let d = f.device("pc")?;
    assert_eq!(d["free"], 2);
    assert_eq!(d["ramFree"], 2);
    assert_eq!(d["diskFree"], 0);
    assert!(f.call("remove", json!({"id":id})).is_err());
    assert_eq!(report(&mut f, "pc", json!({}))["jobs"][0]["id"], task["id"]);
    let offer = report(&mut f, "pc", json!({"runs":{(s(&task["id"])):{"exit":0}}}));
    assert_eq!(arr(&offer["jobs"]).len(), 1);
    assert_eq!(offer["jobs"][0]["id"], next["id"]);
    assert_eq!(offer["jobs"][0]["cpu"], 1);
    assert_eq!(offer["jobs"][0]["ram"], 1);
    report(&mut f, "pc", json!({"runs":{(s(&next["id"])):{"exit":0}}}));
    let d = f.device("pc")?;
    assert_eq!(d["free"], 4);
    assert_eq!(d["ramFree"], 5);
    assert_eq!(d["diskFree"], 0);
    f.call("remove", json!({"id":id}))?;
    assert_eq!(f.device("pc")?["diskFree"], 0);
    report(&mut f, "pc", json!({"volumes":{(id):{"removed":true}}}));
    assert!(f.volumes.is_empty());
    assert_eq!(f.device("pc")?["diskFree"], 10);
    Ok(())
}

#[test]
fn reverse_order_dag_skips_only_descendants_and_retains_whole_runs() {
    let mut f = fleet();
    let mut leaf = job("leaf");
    leaf["needs"] = json!(["mid"]);
    let mut mid = job("mid");
    mid["needs"] = json!(["root"]);
    let mut plan = json!([leaf, mid, job("root"), job("independent")]);
    for j in list(&mut plan) {
        j["device"] = json!("pc")
    }
    let flow = submit(&mut f, plan);
    let offer = report(&mut f, "pc", json!({}));
    assert_eq!(arr(&offer["jobs"]).len(), 2);
    let mut runs = json!({});
    for j in arr(&offer["jobs"]) {
        runs[s(&j["id"])] = json!({"exit":if j["key"]=="root"{1}else{0}})
    }
    report(&mut f, "pc", json!({"runs":runs}));
    assert_eq!(f.data["workflows"][0]["status"], "failed");
    assert_eq!(f.jobs[0].state.status, Status::Succeeded);
    assert_eq!(f.jobs[1].state.status, Status::Failed);
    assert_eq!(f.jobs[2].state.status, Status::Skipped);
    assert_eq!(f.jobs[3].state.status, Status::Skipped);
    assert_eq!(
        f.workflow(json!({}), s(&flow["id"])).unwrap()["status"],
        "failed"
    );
    trim(&mut f.data, &mut f.jobs);
    assert_eq!(f.jobs.len(), 4);
}

#[test]
fn image_preflight_can_requeue_but_started_command_cannot_move() {
    let mut f = fleet();
    submit(&mut f, json!([job("worker")]));
    let id = f.jobs[0].id.clone();
    report(&mut f, "pc", json!({}));
    report(
        &mut f,
        "pc",
        json!({"runs":{(&id):{"incompatible":"foreign image"}}}),
    );
    assert_eq!(f.jobs[0].placement.device, "mac");
    assert_eq!(f.jobs[0].placement.rejected["pc"], "foreign image");
    report(&mut f, "mac", json!({}));
    report(
        &mut f,
        "mac",
        json!({"runs":{(&id):{"prepared":true,"incompatible":"too late"}}}),
    );
    f.set_seen("mac", 0);
    f.expire(now()).unwrap();
    assert_eq!(f.jobs[0].placement.device, "mac");
    assert_eq!(f.jobs[0].state.status, Status::Running);
}

#[test]
fn only_consumers_receive_reusable_secret_endpoints_and_teardown_releases_gpu() {
    let mut f = fleet();
    let mut j = job("one");
    j["services"]["model"] = json!({"image":"native://llama","model":"models:/a.gguf","volumes":["models:/models:ro"],"requires":{"gpuMemory":24,"arch":"arm64"},"reuse":true});
    let mut next = j.clone();
    next["key"] = json!("two");
    submit(&mut f, json!([j, next]));
    assert_eq!(f.device("mac").unwrap()["gpuReserved"], 24);
    assert_eq!(report(&mut f, "pc", json!({}))["jobs"], json!([]));
    let leases = report(&mut f, "mac", json!({}))["leases"].clone();
    assert_eq!(arr(&leases).len(), 1);
    let service = |f: &Fleet| {
        let inventory = f.resources();
        assert_eq!(inventory["services"], f.state()["services"]);
        assert_eq!(arr(&inventory["services"]).len(), 1);
        let service = &inventory["services"][0];
        assert_eq!(service["id"], leases[0]["id"]);
        assert_eq!(service["name"], "model");
        assert_eq!(service["lifetime"], "onDemand");
        assert_eq!(service["node"], "mac");
        assert!(service["volume"].is_null());
        service.clone()
    };
    assert_eq!(service(&f)["status"], "starting");
    let endpoint = json!({"host":"100.65.0.1","port":12345,"token":"a".repeat(64)});
    let r = json!({"serviceReports":{(s(&leases[0]["id"])):{"endpoint":endpoint}}});
    report(&mut f, "mac", r.clone());
    assert_eq!(service(&f)["status"], "ready");
    assert_eq!(service(&f)["reserved"], true);
    assert!(!f.resources().to_string().contains(s(&endpoint["token"])));
    let mut unrelated = job("unrelated");
    unrelated["device"] = json!("pc");
    submit(&mut f, json!([unrelated]));
    let jobs = report(&mut f, "pc", json!({}))["jobs"].clone();
    assert_eq!(arr(&jobs).len(), 3);
    assert!(jobs[0].get("endpoints").is_none());
    assert_eq!(jobs[1]["endpoints"]["model"], endpoint);
    assert_eq!(jobs[2]["endpoints"]["model"], endpoint);
    assert!(!format!("{} {:?}", f.data, f.jobs).contains(s(&endpoint["token"])));
    assert!(!f.state().to_string().contains(s(&endpoint["token"])));
    for i in [1, 2] {
        report(
            &mut f,
            "pc",
            json!({"runs":{(s(&jobs[i]["id"])):{"exit":0}}}),
        );
        assert_eq!(
            service(&f)["status"],
            if i == 1 { "ready" } else { "stopping" }
        );
        assert_eq!(
            arr(&report(&mut f, "mac", r.clone())["leases"]).len(),
            2 - i
        );
    }
    assert_eq!(f.device("mac").unwrap()["gpuReserved"], 24);
    report(&mut f, "mac", json!({}));
    assert_eq!(service(&f)["status"], "stopping");
    report(&mut f, "mac", json!({"serviceReports":{}}));
    assert!(f.endpoints.is_empty());
    assert_eq!(f.resources()["services"], json!([]));
    assert_eq!(f.device("mac").unwrap()["gpuReserved"], 0);
}

#[test]
fn match_cache_scope_and_persist_removal_until_target_ack() {
    let mut f = fleet();
    let mut spec = job("build");
    spec["caches"] = json!([{"key":"deps-v2","restoreKeys":["deps-"],"paths":["build"]}]);
    let entry = json!({"scope":"manual/linux/arm64","paths":["build"],"key":"deps-v1","id":"stored","bytes":1,"lastUsed":1});
    let cache = json!({"entries":[entry],"budgetBytes":100});
    report(&mut f, "mac", json!({"cache":cache}));
    report(
        &mut f,
        "pc",
        json!({"cache":{"entries":[],"budgetBytes":100}}),
    );
    submit(&mut f, json!([spec]));
    assert_eq!(f.jobs[0].placement.device, "mac");
    assert_eq!(
        f.jobs[0].placement.cache_scope.as_deref(),
        Some("manual/linux/arm64")
    );
    f.call("manageCache", json!({"device":"mac","entry":"stored"}))
        .unwrap();
    let mut ack = cache.clone();
    ack["ack"] = f.data["cachePolicies"]["mac"]["command"]["id"].clone();
    report(&mut f, "pc", json!({"cache":ack}));
    assert_eq!(f.device("mac").unwrap()["cachePolicy"]["pending"], true);
    report(&mut f, "mac", json!({"cache":ack}));
    assert_eq!(f.device("mac").unwrap()["cachePolicy"]["pending"], false);
}
