use super::super::*;
use crate::execution::Backend;

fn with(mut base: Value, patch: Value) -> Value {
    merge(&mut base, patch);
    base
}

fn cfg(cpu: i64, ram: i64, disk: i64) -> Value {
    json!({"cpu":cpu,"ram":ram,"disk":disk})
}

fn mac_cfg() -> Value {
    json!({"cpu":4,"ram":4,"disk":10,"guest":{"cpu":4,"ram":8}})
}

fn fleet_of(dev: &str, dev_cfg: Value) -> Result<Fleet> {
    Fleet::new(json!({(dev):dev_cfg}), json!({}))
}

fn tart(v: Value) -> Value {
    json!({"capabilities":{"tart":v}})
}

fn host(dev: &str, extra: Value) -> Value {
    let base = match dev {
        "mac" => json!({"os":"darwin","arch":"arm64","workflowVersion":1,"executionVersion":1,
            "capabilities":{"version":2,"tart":{"arch":"arm64"}}}),
        _ => json!({"os":"win32","arch":"x64","workflowVersion":1,"executionVersion":1}),
    };
    with(base, extra)
}

fn down() -> Value {
    json!({"linuxError":"Docker is not running","engineDown":true})
}

fn ack(job: &Value, run: Value) -> Value {
    let id = s(&job["id"]);
    json!({"tickets":{(id):job["execution"]["ticket"]},"runs":{(id):run}})
}

fn assert_runner(j: &Value, repo: &str, os: &str, label: &str) {
    assert_eq!((s(&j["runner"]), s(&j["os"])), (repo, os), "{label}");
}

fn outcome(f: &Fleet, id: &str) -> (Status, bool) {
    let j = f.job(id).unwrap();
    (j.state.status, j.listener.runner_retired)
}

fn open_runner(f: &Fleet) -> Option<&Job> {
    f.jobs()
        .iter()
        .find(|j| j.kind() == Kind::Runner && j.state.ended.is_none())
}

fn observed(f: &Fleet, id: &str) -> Value {
    arr(&f.resources()["jobs"])
        .iter()
        .find(|j| j["id"] == id)
        .unwrap()["observed"]
        .clone()
}

struct Node(&'static str, Value);

impl Node {
    fn send(&self, f: &mut Fleet, patch: Value) -> Value {
        f.report(self.0, &with(self.1.clone(), patch), "").unwrap()
    }

    fn one(&self, f: &mut Fleet, patch: Value, label: &str) -> Value {
        let offer = self.send(f, patch);
        let jobs = arr(&offer["jobs"]);
        assert_eq!(jobs.len(), 1, "{} {label}", self.0);
        jobs[0].clone()
    }

    fn step(&self, f: &mut Fleet, repo: &str, os: &str, extra: Value) -> Value {
        self.send(f, with(json!({"runner":repo,"runnerOs":os}), extra))
    }

    fn slot(&self, f: &mut Fleet, repo: &str, os: &str, extra: Value, label: &str) -> Value {
        self.one(f, with(json!({"runner":repo,"runnerOs":os}), extra), label)
    }

    fn stage(&self, f: &mut Fleet, hold: [i64; 2], repo: &str, os: &str) -> Result<String> {
        let h = json!({"device":self.0,"cpu":hold[0],"ram":hold[1]});
        let wf = f.workflow(json!({"name":"hold","jobs":[spec("hold", h)]}), "")?;
        assert_eq!(self.step(f, repo, os, down())["jobs"], json!([]));
        let id = open_runner(f).unwrap().id.clone();
        f.cancel(s(&wf["jobs"][0]))?;
        let j = f.job(&id).unwrap();
        assert_eq!(j.state.status, Status::Running);
        assert!(!j.state.delivered);
        Ok(id)
    }
}

fn check_slot(dev: &str, label: &str, host: Value, dev_cfg: Value, ok: bool) -> Result<()> {
    let (os, slot, backend, exclusive) = match dev {
        "mac" => ("macos", [2, 4, 4], Backend::Guest, true),
        _ => ("windows", [1, 2, 4], Backend::ApprovedHost, false),
    };
    let mut f = fleet_of(dev, dev_cfg)?;
    let report = with(host, json!({"runner":"example/project","runnerOs":os}));
    let offer = f.report(dev, &report, "")?;
    let tag = format!("{dev} {label}");
    assert_eq!(arr(&offer["jobs"]).len(), usize::from(ok), "{tag}");
    if !ok {
        assert!(f.jobs().is_empty(), "{tag}");
        return Ok(());
    }
    let j = &offer["jobs"][0];
    assert_runner(j, "example/project", os, &tag);
    assert_eq!(json!([j["cpu"], j["ram"], j["disk"]]), json!(slot), "{tag}");
    assert!(j.get("runnerOs").is_none(), "{tag}");
    let d = f.device(dev)?;
    assert_eq!(d["diskFree"], 0, "{tag}");
    assert_eq!(d["exclusive"], exclusive, "{tag}");
    if !exclusive {
        assert_eq!(json!([d["free"], d["ramFree"]]), json!([0, 0]), "{tag}");
    }
    assert_eq!(f.job(s(&j["id"])).unwrap().backend(), backend, "{tag}");
    let nodes = &f.resources()["nodes"];
    assert!(
        arr(&nodes[0]["executors"])
            .iter()
            .any(|p| p["capabilities"]["backend"] == json!(backend) && p["ready"] == true),
        "{tag}: missing ready executor for issued runner"
    );
    Ok(())
}

#[test]
fn macos_and_windows_listeners_enforce_host_os_tart_budgets_and_engine_independence() -> Result<()>
{
    // Legacy Linux listener without runnerOs defaults to Linux and stays gated on Docker.
    let mut f = fleet();
    let legacy = &heartbeat(&mut f, "pc", json!({"runner":"example/project"}))["jobs"][0];
    assert_runner(legacy, "example/project", "linux", "legacy");
    assert_eq!(json!([legacy["cpu"], legacy["ram"]]), json!([1, 2]));
    assert!(legacy.get("runnerOs").is_none() && legacy.get("disk").is_none());
    assert_eq!(f.job(s(&legacy["id"])).unwrap().load().disk, 1.);

    let fit = cfg(4, 8, 10);
    let err = json!({"error":"worker fault"});
    let tart_ok = json!({"tart":{"arch":"arm64"}});
    let mac = json!({"os":"darwin","arch":"arm64","capabilities":tart_ok});
    // macOS listener requires darwin + arm64 + capabilities.tart arm64 and 2/4/4 budget.
    for (label, patch) in [
        ("linux host os", json!({"os":"linux"})),
        ("x64 host arch", json!({"arch":"x64"})),
        ("macos host os", json!({"os":"macos"})),
        ("null tart", tart(Value::Null)),
        ("no tart arch", tart(json!({"xcode":"26.6"}))),
        ("x64 tart", tart(json!({"arch":"x64"}))),
    ] {
        check_slot("mac", label, with(mac.clone(), patch), fit.clone(), false)?;
    }
    let no_os = json!({"arch":"arm64","capabilities":tart_ok});
    let no_caps = json!({"os":"darwin","arch":"arm64"});
    let guest_low = json!({"cpu":1,"ram":2,"disk":10,"guest":{"cpu":1,"ram":4}});
    let guest_fit = json!({"cpu":1,"ram":2,"disk":4,"guest":{"cpu":2,"ram":4}});
    let mac_down = with(mac.clone(), down());
    let xcode = tart(json!({"arch":"arm64","xcode":"26.6"}));
    for (label, host, dev_cfg, ok) in [
        ("missing os", no_os, fit.clone(), false),
        ("missing caps", no_caps, fit.clone(), false),
        ("low cpu", mac.clone(), cfg(1, 4, 10), false),
        ("low ram", mac.clone(), cfg(2, 3, 10), false),
        ("low disk", mac.clone(), cfg(2, 4, 3), false),
        ("low guest cpu", mac.clone(), guest_low, false),
        ("host error", with(mac, err.clone()), cfg(2, 4, 4), false),
        ("host budget", mac_down.clone(), cfg(2, 4, 4), true),
        ("guest budget", with(mac_down, xcode), guest_fit, true),
    ] {
        check_slot("mac", label, host, dev_cfg, ok)?;
    }

    // Windows listener requires win32 + x64 and 1 CPU / 2 GiB RAM / 4 GiB disk.
    let win = json!({"os":"win32","arch":"x64"});
    for (label, host) in [
        ("linux os", json!({"os":"linux","arch":"x64"})),
        ("arm64 arch", json!({"os":"win32","arch":"arm64"})),
        ("windows os", json!({"os":"windows","arch":"x64"})),
        ("missing os", json!({"arch":"x64"})),
    ] {
        check_slot("win", label, host, fit.clone(), false)?;
    }
    for (label, host, dev_cfg, ok) in [
        ("low ram", win.clone(), cfg(1, 1, 10), false),
        ("low disk", win.clone(), cfg(1, 2, 3), false),
        ("host error", with(win.clone(), err), cfg(1, 2, 4), false),
        ("docker down", with(win, down()), cfg(1, 2, 4), true),
    ] {
        check_slot("win", label, host, dev_cfg, ok)?;
    }
    Ok(())
}

#[test]
fn unknown_or_invalid_runner_os_fails_closed_without_blocking_heartbeats() -> Result<()> {
    let mut f = fleet_of("pc", cfg(4, 8, 10))?;
    let pc = Node("pc", json!({"os":"linux","arch":"x64"}));
    pc.send(&mut f, json!({}));
    for (label, bad_os) in [
        ("unknown os", json!("freebsd")),
        ("host os name", json!("darwin")),
        ("wrong case", json!("Windows")),
        ("empty", json!("")),
        ("number", json!(123)),
        ("object", json!({})),
    ] {
        let patch = json!({"runner":"example/project","runnerOs":bad_os});
        assert_eq!(pc.send(&mut f, patch)["jobs"], json!([]), "os {label}");
        assert!(f.jobs().is_empty(), "os {label}");
        assert!(f.device("pc")?.get("runnerOs").is_none(), "os {label}");
    }
    for (label, bad) in [
        ("empty", json!("")),
        ("no slash", json!("invalid")),
        ("num", json!(123)),
    ] {
        let patch = json!({"runner":bad,"runnerOs":"linux"});
        assert_eq!(pc.send(&mut f, patch)["jobs"], json!([]), "runner {label}");
        assert!(f.jobs().is_empty(), "runner {label}");
    }
    Ok(())
}

#[test]
fn macos_listener_waits_for_tart_recovery_survives_transient_probes_and_blocks_lanes() -> Result<()>
{
    let mut f = fleet_of("mac", with(mac_cfg(), json!({"repositoryIds":[7]})))?;
    let repo = json!({"repositoryIds":[7],"runner":"org/app","runnerOs":"macos"});
    let extra = with(tart(Value::Null), with(down(), repo));
    let mac = Node("mac", host("mac", extra));
    let tart_ok = tart(json!({"arch":"arm64"}));

    // Tart null during startup recovery keeps the slot closed until arm64 Tart probes healthy.
    assert_eq!(mac.send(&mut f, json!({}))["jobs"], json!([]));
    assert!(f.jobs().is_empty());
    let first = mac.one(&mut f, tart_ok.clone(), "initial macos slot");
    let id = s(&first["id"]).to_owned();
    assert_eq!((s(&first["os"]), &first["limit"]), ("macos", &json!(2)));

    // Transient null Tart probe keeps the running slot offered and accepts progress.
    let idle_run = json!({"runnerState":"idle","running":true,"log":"Listening for Jobs"});
    let idle = mac.one(&mut f, ack(&first, idle_run), "transient idle");
    assert_eq!(idle["id"], id);
    assert_eq!(idle["execution"]["ticket"]["revision"], 1);
    assert_eq!(observed(&f, &id), "running");
    let state = f.job(&id).unwrap().listener.runner_state;
    assert_eq!(state, Some(RunnerState::Idle));

    // Exclusive macOS runner blocks repository lanes even while idle.
    let row = json!({"id":"check","repoId":7,"repo":"org/app","sha":"a".repeat(40),
        "event":"pull_request","number":1,"lanes":["build"]});
    assert_eq!(f.repository(row)?["status"], "queued");
    assert!(s(&job(&f, "build")["waiting"]).contains("external runner"));

    // Busy progress and completion apply while Tart is null without launching a replacement.
    let busy_run = json!({"runnerState":"busy","running":true});
    let busy = mac.one(&mut f, ack(&idle, busy_run), "transient busy");
    assert_eq!(busy["execution"]["ticket"]["revision"], 2);
    let done = mac.send(&mut f, ack(&busy, json!({"exit":0})));
    assert_eq!(outcome(&f, &id).0, Status::Succeeded);
    assert_eq!(job(&f, "build")["status"], "running");
    assert!(open_runner(&f).is_none());

    let done_ack = with(tart_ok, ack(&done["jobs"][0], json!({"exit":0})));
    let after = mac.one(&mut f, done_ack, "replenished");
    assert_eq!(after["os"], "macos");
    assert_ne!(after["id"], id);
    Ok(())
}

#[test]
fn runner_keeps_one_slot_per_device_and_avoids_overlap_on_repo_or_os_change() -> Result<()> {
    let mut f = fleet_of("mac", mac_cfg())?;
    let mac = Node("mac", host("mac", json!({})));
    let first = mac.slot(&mut f, "org/one", "linux", json!({}), "initial");
    assert_runner(&first, "org/one", "linux", "initial");

    for (label, repo, os) in [
        ("repo change", "org/two", "linux"),
        ("os change", "org/one", "macos"),
        ("repo and os change", "org/two", "macos"),
    ] {
        let kept = mac.slot(&mut f, repo, os, json!({}), label);
        let open = f.jobs().iter().filter(|j| j.state.ended.is_none()).count();
        assert_eq!((&kept["id"], open), (&first["id"], 1), "{label}");
    }

    // Retiring Linux switches immediately to macOS; switching back waits for macOS completion.
    let retire = with(
        down(),
        ack(&first, json!({"runnerRetired":true,"exit":137})),
    );
    let mac_slot = mac.slot(&mut f, "org/two", "macos", retire, "switch");
    assert_eq!(outcome(&f, s(&first["id"])).0, Status::Cancelled);
    assert_ne!(mac_slot["id"], first["id"]);
    assert_runner(&mac_slot, "org/two", "macos", "switch");

    let waiting = mac.slot(&mut f, "org/one", "linux", json!({}), "wait");
    assert_eq!(waiting["id"], mac_slot["id"]);

    let exit = ack(&mac_slot, json!({"exit":0}));
    let back = mac.slot(&mut f, "org/one", "linux", exit, "switch back");
    assert_eq!(outcome(&f, s(&mac_slot["id"])).0, Status::Succeeded);
    assert_runner(&back, "org/one", "linux", "switch back");
    Ok(())
}

#[test]
fn unissued_listeners_retire_on_disable_reconfigure_or_lost_tart() -> Result<()> {
    let mut f = fleet_of("win", cfg(2, 3, 10))?;
    let win = Node("win", host("win", json!({})));
    win.send(&mut f, json!({}));

    // 1) Queued listener retires (neverStarted) on disable.
    let blocker = f.submit(&json!({"device":"win","command":"true","cpu":1,"ram":2}))?;
    let offer = win.step(&mut f, "org/one", "linux", json!({}));
    assert_eq!(offer["jobs"][0]["id"], blocker["id"]);
    let queued = open_runner(&f).unwrap().id.clone();
    assert_eq!(outcome(&f, &queued).0, Status::Queued);
    win.send(&mut f, json!({}));
    assert_eq!(outcome(&f, &queued), (Status::Cancelled, true));
    assert_eq!(observed(&f, &queued), "neverStarted");

    // 2) Placed-but-undelivered listener retires on reconfigure and delivers only the new target.
    win.send(&mut f, ack(&offer["jobs"][0], json!({"exit":0})));
    let unissued = win.stage(&mut f, [1, 2], "org/one", "windows")?;
    let switched = win.slot(&mut f, "org/two", "windows", down(), "reconfigured");
    assert_eq!(outcome(&f, &unissued).0, Status::Cancelled);
    assert_eq!(observed(&f, &unissued), "neverStarted");
    assert_runner(&switched, "org/two", "windows", "reconfigured");

    // 3) Placed-but-undelivered macOS listener retires if Tart disappears before delivery.
    let mut mac_f = fleet_of("mac", mac_cfg())?;
    let mac = Node("mac", host("mac", json!({})));
    mac.send(&mut mac_f, json!({}));
    let pending = mac.stage(&mut mac_f, [1, 1], "org/app", "macos")?;
    let lost = mac.step(&mut mac_f, "org/app", "macos", tart(Value::Null));
    assert_eq!(lost["jobs"], json!([]));
    assert_eq!(outcome(&mac_f, &pending), (Status::Cancelled, true));
    let resumed = mac.slot(&mut mac_f, "org/app", "macos", json!({}), "resumed");
    assert_ne!(resumed["id"], pending);
    Ok(())
}

#[test]
fn nonlinux_runner_retirement_and_pending_stops() -> Result<()> {
    for (dev, dev_cfg, os) in [
        ("mac", mac_cfg(), "macos"),
        ("win", cfg(2, 4, 10), "windows"),
    ] {
        let mut f = fleet_of(dev, dev_cfg)?;
        let node = Node(dev, host(dev, down()));
        let idle_run = json!({"runnerState":"idle","running":true,"log":"Listening for Jobs"});
        let busy_run = json!({"runnerState":"busy","running":true,"log":"Running job"});
        let retire_run = json!({"runnerRetired":true,"exit":137});

        // Progress reports advance the ticket and mark running despite engineDown.
        let first = node.slot(&mut f, "org/app", os, json!({}), "start");
        let id = s(&first["id"]).to_owned();
        assert_eq!(first["os"], os, "{dev}");
        let idle = node.slot(&mut f, "org/app", os, ack(&first, idle_run), "idle");
        let state = f.job(&id).unwrap().listener.runner_state;
        assert_eq!(idle["execution"]["ticket"]["revision"], 1, "{dev}");
        assert_eq!(observed(&f, &id), "running", "{dev}");
        assert_eq!(state, Some(RunnerState::Idle), "{dev}");
        if dev == "win" {
            assert!(!f.busy(dev, true));
        }

        // Busy listener cannot be retired as idle; exit 137 backs off registration errors.
        let busy = node.slot(&mut f, "org/app", os, ack(&idle, busy_run), "busy");
        assert_eq!(busy["execution"]["ticket"]["revision"], 2, "{dev}");
        assert!(f.busy(dev, true), "{dev}");
        let failed = node.step(&mut f, "org/app", os, ack(&busy, retire_run.clone()));
        assert_eq!(outcome(&f, &id), (Status::Failed, false), "{dev}");
        assert_eq!(failed["jobs"], json!([]), "{dev}");

        // Idle retirement on a fresh repo replaces immediately.
        let next = node.slot(&mut f, "org/next", os, json!({}), "next");
        let next_id = s(&next["id"]).to_owned();
        let third = node.slot(&mut f, "org/next", os, ack(&next, retire_run), "replaced");
        let third_id = s(&third["id"]).to_owned();
        assert_eq!(outcome(&f, &next_id), (Status::Cancelled, true), "{dev}");
        assert_ne!(third_id, next_id, "{dev}");

        // Offline cancel creates a pendingStop preserving runner + os across restart until acked.
        f.cancel(&third_id)?;
        f.set_seen(dev, 0);
        f.expire(now())?;
        let mut restored = Fleet::new(f.config.clone(), f.durable_data())?;
        let pending = node.slot(&mut restored, "org/fresh", os, json!({}), "pending");
        assert_eq!(pending["id"], third_id, "{dev}");
        assert_eq!(pending["status"], "cancelling", "{dev}");
        assert_runner(&pending, "org/next", os, dev);
        assert_eq!(restored.device(dev)?["pendingStops"], 1, "{dev}");
        assert!(restored.jobs().is_empty(), "{dev}");

        let exit = ack(&third, json!({"exit":137}));
        let cleared = node.slot(&mut restored, "org/fresh", os, exit, "cleared");
        assert_eq!(restored.device(dev)?["online"], true, "{dev}");
        assert_runner(&cleared, "org/fresh", os, dev);
    }
    Ok(())
}

#[test]
fn profiles_can_share_only_idle_nonexclusive_listeners() -> Result<()> {
    let profile = digest(&json!({"name":"build","args":["build"]}));
    let repo = "example/project";
    for (dev, os, budget) in [
        ("mac", "macos", mac_cfg()),
        ("mac", "macos", cfg(4, 8, 10)),
        ("win", "windows", cfg(4, 5, 10)),
        ("pc", "linux", cfg(4, 5, 10)),
    ] {
        let mut report = host(dev, json!({"profiles":[{"name":"build","id":profile}]}));
        if dev == "pc" {
            report["os"] = json!("linux");
        }
        let node = Node(dev, report);
        let start_profile =
            |f: &mut Fleet| f.call("profile", json!({"device":dev,"profile":profile}));
        let mut f = fleet_of(dev, budget.clone())?;
        let runner = node.slot(&mut f, repo, os, json!({}), "listener first");
        assert!(f.busy(dev, true));
        assert!(start_profile(&mut f).is_err());
        let idle = ack(
            &runner,
            json!({"runnerState":"idle","running":true,"log":"Listening for Jobs"}),
        );
        let offer = node.slot(&mut f, repo, os, idle, "idle");
        assert_eq!(offer["id"], runner["id"]);
        assert_eq!(
            open_runner(&f).unwrap().listener.runner_state,
            Some(RunnerState::Idle)
        );
        let d = f.device(dev)?;
        let exclusive = os == "macos";
        assert_eq!(d["exclusive"], exclusive);
        assert_eq!(f.busy(dev, true), exclusive);
        assert_eq!(f.can_reserve(&d, true), !exclusive);
        assert!(!f.can_reserve(&d, false));
        if exclusive {
            assert!(start_profile(&mut f).is_err());
            assert_eq!(f.jobs().iter().filter(|j| j.active()).count(), 1);
            assert_eq!(d["guestBusy"], budget.get("guest").is_some());
            assert_eq!(d["free"], if budget.get("guest").is_some() { 4 } else { 2 });
            assert_eq!(d["ramFree"], 4);
            assert_eq!(d["diskFree"], 6);
            launch(
                &mut f,
                json!([
                    spec(
                        "mac-step",
                        json!({"device":dev,"os":"macos","cpu":2,"ram":4})
                    ),
                    spec(
                        "linux-step",
                        json!({"device":dev,"os":"linux","cpu":1,"ram":1})
                    )
                ]),
            )?;
            for key in ["mac-step", "linux-step"] {
                assert_eq!(job(&f, key)["status"], "queued");
            }
            let wf = s(&f.workflows()[0]["id"]).to_owned();
            f.cancel_workflow(&wf)?;
            node.send(&mut f, ack(&offer, json!({"exit":0})));
            assert_eq!(outcome(&f, s(&runner["id"])).0, Status::Succeeded);
        }
        let reserved = start_profile(&mut f)?;
        assert_eq!(reserved["status"], "running");
        if !exclusive {
            assert_eq!(reserved["cpu"], 3);
            assert_eq!(reserved["ram"], 3);
        }
        assert!(start_profile(&mut f).is_err());

        // A profile that arrived first always owns the entire host.
        let mut f = fleet_of(dev, budget)?;
        node.send(&mut f, json!({}));
        let profile = start_profile(&mut f)?;
        let running = node.slot(&mut f, repo, os, json!({}), "profile first");
        assert_eq!(running["id"], profile["id"]);
        let queued = open_runner(&f).unwrap();
        assert_eq!(queued.state.status, Status::Queued);
        assert!(!queued.state.delivered);
        assert_eq!(f.jobs().iter().filter(|j| j.active()).count(), 1);
        let next = node.slot(
            &mut f,
            repo,
            os,
            ack(&running, json!({"exit":0})),
            "after profile",
        );
        assert_runner(&next, repo, os, dev);
    }
    Ok(())
}

#[test]
fn idle_linux_runner_can_share_a_mac_with_a_guest_workflow() -> Result<()> {
    // Idle Linux listener on a Mac still allows a macOS workflow step via can_reserve(_, true).
    let mut f = fleet();
    let mac_runner = json!({"os":"darwin","executionVersion":1,"runner":"example/project"});
    let offer = heartbeat(&mut f, "mac", mac_runner.clone());
    let listener_job = offer["jobs"][0].clone();
    assert_eq!(listener_job["os"], "linux");
    let mut idle = mac_runner;
    merge(
        &mut idle,
        ack(
            &listener_job,
            json!({"runnerState":"idle","running":true,"log":"Listening for Jobs"}),
        ),
    );
    heartbeat(&mut f, "mac", idle);
    assert!(!f.busy("mac", true));
    launch(
        &mut f,
        json!([spec(
            "mac-build",
            json!({"device":"mac","os":"macos","cpu":2,"ram":4})
        )]),
    )?;
    assert_eq!(job(&f, "mac-build")["status"], "running");
    Ok(())
}
