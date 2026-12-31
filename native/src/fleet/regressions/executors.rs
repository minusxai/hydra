use super::*;

#[test]
fn macos_uses_guest_architecture_numeric_xcode_and_one_isolated_guest() -> Result<()> {
    let mut f = fleet();
    let guest = json!({"arch":"x64","linux":{"arch":"x64","runtime":"linux/amd64"}});
    heartbeat(&mut f, "mac", guest.clone());
    let mut build = spec(
        "build",
        json!({"os":"macos","cpu":4,"ram":8,"requires":{"arch":"arm64","xcode":"26.10"}}),
    );
    assert!(launch(&mut f, json!([build])).is_err());
    build["requires"]["xcode"] = json!("26.5");
    launch(&mut f, json!([build]))?;
    assert_eq!(job(&f, "build")["executionArch"], "arm64");
    assert_eq!(job(&f, "build")["limit"], 4);
    let d = f.device("mac")?;
    assert_eq!(d["guestBusy"], true);
    assert_eq!(d["ramFree"], 4);
    assert_eq!(launch(&mut f, json!([build]))?["status"], "queued");
    assert_eq!(arr(&heartbeat(&mut f, "mac", guest)["jobs"]).len(), 1);
    Ok(())
}

#[test]
fn a_broken_container_engine_stops_only_container_work() -> Result<()> {
    let down = json!({"linuxError":"Docker is not running","runner":"example/project"});
    let mut f = fleet();
    heartbeat(&mut f, "mac", down.clone());
    heartbeat(&mut f, "pc", down.clone());
    assert_eq!(f.device("pc")?["online"], true);
    assert!(f.jobs.is_empty(), "no Actions listener");
    assert!(f
        .create(&json!({"name":"dev","device":"pc","disk":1}))
        .is_err());
    // Accepted, because the engine may well come back, but not placed.
    launch(&mut f, json!([spec("test", json!({}))]))?;
    assert_eq!(job(&f, "test")["status"], "queued");
    assert!(s(&job(&f, "test")["waiting"]).contains("Containers unavailable on pc"));
    // A repository's guest and a macOS VM do not need it.
    f.repository(
        json!({"id":"check","repoId":7,"repo":"example/project","sha":"a".repeat(40),
        "event":"push","number":0,"lanes":["build"]}),
    )?;
    assert_eq!(job(&f, "build")["device"], "pc");
    launch(&mut f, json!([spec("app", json!({"os":"macos"}))]))?;
    assert_eq!(job(&f, "app")["device"], "mac");
    let offer = heartbeat(&mut f, "pc", json!({"linuxError":"Docker is not running"}));
    assert_eq!(offer["jobs"][0]["key"], "build");
    finish(&mut f, "build", 0);
    heartbeat(&mut f, "pc", json!({}));
    assert_eq!(job(&f, "test")["device"], "pc");
    Ok(())
}

#[test]
fn undelivered_container_work_leaves_a_device_whose_engine_fails() -> Result<()> {
    let mut f = fleet();
    launch(&mut f, json!([spec("moved", json!({}))]))?;
    assert_eq!(job(&f, "moved")["device"], "pc");
    f.nodes
        .get_mut("pc")
        .unwrap()
        .details
        .insert("linuxError".into(), json!("Docker is not running"));
    f.expire(now())?;
    assert_eq!(job(&f, "moved")["device"], "mac");
    Ok(())
}

#[test]
fn a_guest_job_shares_the_device_that_offers_its_lane() -> Result<()> {
    let mut f = fleet();
    let own = json!({"checkout":true,"localOnly":true,"sourceId":7,"repo":"example/project",
        "sha":"a".repeat(40),"event":"push"});
    let mut guest = own.clone();
    merge(&mut guest, json!({"lane":"main","cpu":2,"ram":1}));
    let mut second = guest.clone();
    merge(&mut second, json!({"lane":"other","cpu":1}));
    let jobs = json!([spec("main", guest), spec("suite", own)]);
    assert!(launch(&mut f, jobs.clone()).is_err());
    let mut node = worker("pc");
    node["capabilities"]["guestLanes"] = json!({"7":["other"]});
    f.report("pc", &node, "")?;
    assert!(launch(&mut f, jobs.clone()).is_err());
    node["capabilities"]["guestLanes"] = json!({"7":["other","main"]});
    f.report("pc", &node, "")?;
    launch(&mut f, jobs)?;
    // The container job runs beside it, and each takes what it asked for.
    for key in ["main", "suite"] {
        assert_eq!(
            (
                job(&f, key)["status"].clone(),
                job(&f, key)["device"].clone()
            ),
            (json!("running"), json!("pc")),
            "{key}"
        );
    }
    let d = f.devices().into_iter().find(|d| d["id"] == "pc").unwrap();
    assert_eq!(
        (d["exclusive"].clone(), d["used"].clone()),
        (json!(false), json!(3))
    );
    // A second lane waits for the guest, and keeps no room from others while it does.
    launch(&mut f, json!([spec("other", second)]))?;
    assert_eq!(job(&f, "other")["status"], "queued");
    assert!(s(&job(&f, "other")["waiting"]).contains("Another lane runs in the guest of pc"));
    launch(&mut f, json!([spec("beside", json!({"device":"pc"}))]))?;
    assert_eq!(job(&f, "beside")["status"], "running");
    f.report("pc", &node, "")?;
    node["runs"] = json!({(s(&job(&f, "main")["id"])):{"exit":0}});
    f.report("pc", &node, "")?;
    assert_eq!(job(&f, "other")["status"], "running");
    Ok(())
}

#[test]
fn each_executor_reports_its_own_platform_and_health() {
    let mut f = fleet();
    heartbeat(
        &mut f,
        "mac",
        json!({"os":"darwin","linux":{"arch":"x64","runtime":"linux/amd64"},
        "profiles":[{"name":"private profile"}],"linuxError":"engine unavailable"}),
    );
    let inventory = f.resources();
    let node = arr(&inventory["nodes"])
        .iter()
        .find(|d| d["id"] == "mac")
        .unwrap();
    let probes = &node["executors"];
    assert_eq!(
        probes[0],
        json!({"capabilities":{"backend":"container","os":"linux","arch":"x64"},"ready":false})
    );
    assert_eq!(
        probes[1],
        json!({"capabilities":{"backend":"guest","os":"macos","arch":"arm64","xcode":"26.6"},"ready":true})
    );
    assert_eq!(probes[2]["capabilities"]["backend"], "approvedHost");
    assert!(!inventory.to_string().contains("private profile"));
    f.set_seen("mac", 0);
    assert!(
        arr(&json!(capabilities::inventory(&f.device("mac").unwrap())))
            .iter()
            .all(|v| v["ready"] == false)
    );
}

#[test]
fn transient_engine_failure_does_not_deliver_or_bind_an_unstarted_shell() -> Result<()> {
    let mut f = fleet();
    let job = f.submit(&json!({"command":"true","device":"pc"}))?;
    let id = s(&job["id"]);
    let offer = heartbeat(
        &mut f,
        "pc",
        json!({"executionVersion":1,"linuxError":"unavailable"}),
    );
    assert_eq!(offer["jobs"], json!([]));
    assert!(!f.job(id).unwrap().state.delivered);
    assert!(f.job(id).unwrap().state.execution.is_none());
    let offer = heartbeat(&mut f, "pc", json!({"executionVersion":1}));
    assert_eq!(offer["jobs"][0]["id"], id);
    assert_eq!(offer["jobs"][0]["execution"]["ticket"]["revision"], 0);
    Ok(())
}

#[test]
fn profile_id_requires_approval_on_the_selected_device_and_survives_restart() -> Result<()> {
    let mut f = fleet();
    let id = digest(&json!({"name":"build","args":["build"]}));
    let report = json!({"profiles":[{"name":"build","id":id}]});
    heartbeat(&mut f, "pc", report.clone());
    for rejected in ["", "build", &"a".repeat(64)] {
        assert!(f
            .call("profile", json!({"device":"pc","profile":rejected}))
            .is_err());
    }
    assert!(f
        .call("profile", json!({"device":"mac","profile":id}))
        .is_err());
    let job = f.call("profile", json!({"device":"pc","profile":id}))?;
    assert_eq!(job["name"], "build");
    assert_eq!(job["profile"], id);
    assert!(job.get("profileId").is_none());

    let mut f = Fleet::new(f.config.clone(), stored(&f))?;
    assert!(f.call("cancel", json!({"id":job["id"]})).is_err());
    let offer = heartbeat(&mut f, "pc", report);
    assert_eq!(offer["jobs"][0]["id"], job["id"]);
    assert_eq!(offer["jobs"][0]["profile"], id);
    Ok(())
}

#[test]
fn unsupported_host_report_is_not_a_supported_execution_target() {
    let mut f = fleet();
    heartbeat(&mut f, "pc", json!({"arch":"unsupported"}));
    assert_eq!(f.device("pc").unwrap()["arch"], "unsupported");
    let j = typed(spec("build", json!({"arch":"x64"})));
    assert!(!compatible(&f.device("pc").unwrap(), &j));
    let inventory = f.resources();
    let pc = arr(&inventory["nodes"])
        .iter()
        .find(|n| n["id"] == "pc")
        .unwrap();
    assert_eq!(pc["executors"][0]["capabilities"]["arch"], "");
}
