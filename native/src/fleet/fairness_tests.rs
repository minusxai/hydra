// Verify CPU fairness and unthrottled accounting across host guests, sidecars,
// unreachable Docker jobs, persistent reservations and backfill protection.
use super::*;

fn node_report(id: &str) -> Value {
    let mut node = json!({
        "volumeVersion": 1,
        "workflowVersion": 1,
        "arch": "x64",
        "capabilities": {
            "version": 2,
            "transport": true,
            "sourceIds": [7],
            "guestLanes": {"7": ["main", "other"]}
        }
    });
    if id == "mac" {
        node["arch"] = json!("arm64");
        merge(
            &mut node["capabilities"],
            json!({
                "volumes": ["models"],
                "accelerator": {
                    "gpu": "metal",
                    "gpuMemory": 32,
                    "freeGpuMemory": 32,
                    "llama": true,
                    "models": ["models:/example.gguf"]
                }
            }),
        );
    }
    node
}

fn heartbeat(f: &mut Fleet, id: &str, fields: Value) -> Value {
    let mut report = node_report(id);
    merge(&mut report, fields);
    f.report(id, &report, "").unwrap()
}

fn ready_volume(f: &mut Fleet, device: &str) -> Result<String> {
    let volume =
        f.create(&json!({"name": format!("dev-{device}"), "device": device, "disk": 4}))?;
    let id = s(&volume["id"]).to_owned();
    heartbeat(f, device, json!({"volumes": {(&id): {"ready": true}}}));
    Ok(id)
}

fn persistent_svc(volume: &str, cpu: u32, running: bool, usage: f64) -> Value {
    json!({
        "id": "a".repeat(64),
        "volume": volume,
        "name": "editor",
        "cpu": cpu,
        "ram": 2,
        "state": if running { "running" } else { "created" },
        "usage": usage
    })
}

fn step(key: &str, fields: Value) -> Value {
    let mut j = json!({
        "key": key,
        "name": key,
        "command": "true",
        "os": "linux",
        "cpu": 1,
        "ram": 1,
        "services": {},
        "needs": []
    });
    merge(&mut j, fields);
    j
}

fn guest_step(key: &str, lane: &str, cpu: u32, device: &str) -> Value {
    step(
        key,
        json!({
            "device": device,
            "lane": lane,
            "cpu": cpu,
            "ram": 1,
            "checkout": true,
            "localOnly": true,
            "sourceId": 7,
            "repo": "example/project",
            "sha": "a".repeat(40),
            "event": "push"
        }),
    )
}

fn sidecar_step(key: &str, cpu: u32, sidecar_cpu: u32, device: &str) -> Value {
    step(
        key,
        json!({
            "device": device,
            "cpu": cpu,
            "ram": 1,
            "services": {
                "db": {
                    "image": "db",
                    "requires": {"cpu": sidecar_cpu, "ram": 1}
                }
            }
        }),
    )
}

fn launch(f: &mut Fleet, jobs: Value) -> Result<Value> {
    f.workflow(json!({"name": "fairness", "jobs": jobs}), "")
}

fn job_by_key<'a>(f: &'a Fleet, key: &str) -> &'a Job {
    f.jobs
        .iter()
        .find(|j| j.spec.step.key.as_deref() == Some(key))
        .unwrap()
}

fn stored(f: &Fleet) -> Value {
    let mut data = f.durable_data();
    data["nodes"] = json!(f.nodes);
    data["jobs"] = f.jobs.iter().map(Job::to_json).collect();
    data
}

fn finish(f: &mut Fleet, key: &str, extra: Value) {
    let (id, device, delivered) = {
        let j = job_by_key(f, key);
        (j.id.clone(), j.placement.device.clone(), j.state.delivered)
    };
    if !delivered {
        heartbeat(f, &device, extra.clone());
    }
    let mut fields = extra;
    merge(&mut fields, json!({"runs": {(&id): {"exit": 0}}}));
    heartbeat(f, &device, fields);
}

#[test]
fn guest_job_cannot_borrow_idle_persistent_cpu_and_charges_full_across_restart() -> Result<()> {
    let mut f = Fleet::new(
        json!({"pc": {"cpu": 4, "ram": 10, "disk": 20, "repositoryIds": [7]}}),
        json!({}),
    )?;
    heartbeat(&mut f, "pc", json!({}));
    let vol = ready_volume(&mut f, "pc")?;
    heartbeat(
        &mut f,
        "pc",
        json!({"persistent": [persistent_svc(&vol, 2, false, 0.)]}),
    );
    heartbeat(
        &mut f,
        "pc",
        json!({"persistent": [persistent_svc(&vol, 2, true, 0.)]}),
    );

    // 2 permanent cores + 2 idle lendable cores: a 3-core Kind::Guest cannot borrow idle CPU
    // and must not claim the node to block a borrow-capable Docker job.
    launch(&mut f, json!([guest_step("too-big", "main", 3, "pc")]))?;
    assert_eq!(job_by_key(&f, "too-big").state.status, Status::Queued);
    launch(
        &mut f,
        json!([step("docker", json!({"device": "pc", "cpu": 2}))]),
    )?;
    assert_eq!(job_by_key(&f, "docker").state.status, Status::Running);

    // A 2-core Kind::Guest fits in the 2 permanent cores while the Docker job borrows idle CPU.
    launch(&mut f, json!([guest_step("wsl", "other", 2, "pc")]))?;
    assert_eq!(job_by_key(&f, "wsl").state.status, Status::Running);
    assert_eq!(job_by_key(&f, "wsl").placement.limit, Some(2.));
    assert_eq!(job_by_key(&f, "wsl").placement.borrowed, Some(0.));
    assert_eq!(job_by_key(&f, "docker").placement.borrowed, Some(2.));

    // Persistent service reclaims its 2 cores: Kind::Guest keeps full 2, Docker throttles to 0.
    heartbeat(
        &mut f,
        "pc",
        json!({"persistent": [persistent_svc(&vol, 2, true, 2.)]}),
    );
    assert_eq!(job_by_key(&f, "wsl").placement.limit, Some(2.));
    assert_eq!(job_by_key(&f, "wsl").placement.borrowed, Some(0.));
    assert_eq!(job_by_key(&f, "docker").placement.limit, Some(0.));
    let d = f.device("pc")?;
    assert_eq!(d["used"], 4);
    assert_eq!(d["free"], 0);

    // Across restart, even if a stored Kind::Guest row carries a lowered placement.limit,
    // device accounting must charge its full cpu immediately before any heartbeat.
    let mut snapshot = stored(&f);
    for row in list(&mut snapshot["jobs"]) {
        if row["key"] == "wsl" {
            row["limit"] = json!(0.5);
        }
    }
    let mut restored = Fleet::new(f.config.clone(), snapshot)?;
    assert_eq!(restored.device("pc")?["used"], 4);
    assert_eq!(restored.device("pc")?["free"], 0);
    heartbeat(
        &mut restored,
        "pc",
        json!({"persistent": [persistent_svc(&vol, 2, true, 2.)]}),
    );
    assert_eq!(job_by_key(&restored, "wsl").placement.limit, Some(2.));
    assert_eq!(job_by_key(&restored, "docker").placement.limit, Some(0.));
    assert_eq!(restored.device("pc")?["used"], 4);
    Ok(())
}

#[test]
fn lost_contact_retains_charges_for_containers_and_their_sidecars() -> Result<()> {
    let mut f = Fleet::new(
        json!({"pc": {"cpu": 4, "ram": 10, "disk": 20, "repositoryIds": [7]}}),
        json!({}),
    )?;
    heartbeat(&mut f, "pc", json!({}));
    let vol = ready_volume(&mut f, "pc")?;
    heartbeat(
        &mut f,
        "pc",
        json!({"persistent": [persistent_svc(&vol, 2, false, 0.)]}),
    );
    heartbeat(
        &mut f,
        "pc",
        json!({"persistent": [persistent_svc(&vol, 2, true, 0.)]}),
    );
    launch(&mut f, json!([sidecar_step("unreachable", 1, 1, "pc")]))?;
    heartbeat(
        &mut f,
        "pc",
        json!({"persistent": [persistent_svc(&vol, 2, true, 0.)]}),
    );
    assert!(job_by_key(&f, "unreachable").state.delivered);
    launch(&mut f, json!([guest_step("guest", "main", 1, "pc")]))?;
    assert_eq!(job_by_key(&f, "guest").state.status, Status::Running);
    // Undelivered Docker job placed before the engine outage.
    launch(
        &mut f,
        json!([step("pending", json!({"device": "pc", "cpu": 1}))]),
    )?;
    assert_eq!(job_by_key(&f, "pending").state.status, Status::Running);
    assert!(!job_by_key(&f, "pending").state.delivered);

    // Contact lost. Persistent and delivered Docker work can still use their
    // full limits. The unthrottled guest keeps its original CPU charge.
    heartbeat(
        &mut f,
        "pc",
        json!({"linuxError": "Docker is not running", "engineDown": true}),
    );
    assert_eq!(job_by_key(&f, "guest").placement.limit, Some(1.));
    assert_eq!(job_by_key(&f, "guest").placement.borrowed, Some(0.));
    let pc = f.device("pc")?;
    assert_eq!(pc["serviceCpu"], 1);
    assert_eq!(pc["ramFree"], 4);
    assert_eq!(pc["free"], 0);
    assert_eq!(pc["used"], 5);
    assert_eq!(job_by_key(&f, "unreachable").placement.limit, Some(0.));
    // Docker can apply the lower limit on its next successful poll.
    heartbeat(&mut f, "pc", json!({}));
    assert_eq!(f.device("pc")?["used"], 4);
    Ok(())
}

#[test]
fn recompute_cpu_limits_reserves_unthrottled_work_first() -> Result<()> {
    // An unthrottled Kind::Guest blocks concurrent lending to sidecars and is reserved
    // ahead of older Docker jobs when persistent usage rises.
    let mut f = Fleet::new(
        json!({"pc": {"cpu": 5, "ram": 10, "disk": 20, "repositoryIds": [7]}}),
        json!({}),
    )?;
    heartbeat(&mut f, "pc", json!({}));
    let vol = ready_volume(&mut f, "pc")?;
    heartbeat(
        &mut f,
        "pc",
        json!({"persistent": [persistent_svc(&vol, 3, false, 0.)]}),
    );
    heartbeat(
        &mut f,
        "pc",
        json!({"persistent": [persistent_svc(&vol, 3, true, 0.)]}),
    );
    launch(
        &mut f,
        json!([step("older", json!({"device": "pc", "cpu": 1}))]),
    )?;
    launch(&mut f, json!([guest_step("newer-guest", "main", 2, "pc")]))?;
    assert_eq!(job_by_key(&f, "newer-guest").state.status, Status::Running);
    // Remaining usable is 2 (>= 2), remaining permanent is 0 (< 1):
    // sidecar must not borrow idle persistent CPU.
    launch(&mut f, json!([sidecar_step("bad-sidecar", 1, 1, "pc")]))?;
    assert_eq!(job_by_key(&f, "bad-sidecar").state.status, Status::Queued);
    heartbeat(
        &mut f,
        "pc",
        json!({"persistent": [persistent_svc(&vol, 3, true, 3.)]}),
    );
    assert_eq!(job_by_key(&f, "newer-guest").placement.limit, Some(2.));
    assert_eq!(job_by_key(&f, "older").placement.limit, Some(0.));
    assert_eq!(f.device("pc")?["used"], 5);

    // Sidecar CPU + active on-demand service CPU are reserved ahead of older Docker jobs,
    // and concurrent sidecar jobs cannot borrow idle persistent CPU.
    let mut f = Fleet::new(
        json!({
            "pc": {"cpu": 4, "ram": 10, "disk": 20},
            "mac": {"cpu": 8, "ram": 16, "disk": 20}
        }),
        json!({}),
    )?;
    heartbeat(&mut f, "pc", json!({}));
    heartbeat(&mut f, "mac", json!({}));
    let vol = ready_volume(&mut f, "mac")?;
    heartbeat(
        &mut f,
        "mac",
        json!({"persistent": [persistent_svc(&vol, 5, false, 0.)]}),
    );
    heartbeat(
        &mut f,
        "mac",
        json!({"persistent": [persistent_svc(&vol, 5, true, 0.)]}),
    );
    // Start an on-demand native service (1 CPU) on mac via a consumer on pc.
    let model = json!({
        "image": "native://llama",
        "model": "models:/example.gguf",
        "volumes": ["models:/models:ro"],
        "requires": {"gpuMemory": 8, "cpu": 1, "ram": 1}
    });
    launch(
        &mut f,
        json!([step(
            "consumer",
            json!({"device": "pc", "services": {"model": model}})
        )]),
    )?;
    assert_eq!(job_by_key(&f, "consumer").state.status, Status::Running);
    assert_eq!(f.device("mac")?["serviceCpu"], 1);
    // Older throttleable Docker job on mac (2 cores), then a sidecar job (1 cmd + 2 sidecar).
    launch(
        &mut f,
        json!([step("older-docker", json!({"device": "mac", "cpu": 2}))]),
    )?;
    launch(&mut f, json!([sidecar_step("with-sidecar", 1, 2, "mac")]))?;
    assert_eq!(job_by_key(&f, "older-docker").state.status, Status::Running);
    assert_eq!(job_by_key(&f, "with-sidecar").state.status, Status::Running);
    // 8 - 5 (persistent) - 1 (on-demand) - 2 (sidecar) = 0 permanent left; 2 usable left.
    // Another sidecar job must not borrow idle persistent CPU.
    launch(
        &mut f,
        json!([sidecar_step("no-borrow-sidecar", 1, 1, "mac")]),
    )?;
    assert_eq!(
        job_by_key(&f, "no-borrow-sidecar").state.status,
        Status::Queued
    );
    // Persistent usage rises to 4 (1 idle left): 1 on-demand + 2 sidecar reserved first,
    // so older-docker gets 1 and with-sidecar command throttles to 0.
    heartbeat(
        &mut f,
        "mac",
        json!({"persistent": [persistent_svc(&vol, 5, true, 4.)]}),
    );
    assert_eq!(job_by_key(&f, "older-docker").placement.limit, Some(1.));
    assert_eq!(job_by_key(&f, "with-sidecar").placement.limit, Some(0.));
    assert_eq!(f.device("mac")?["used"], 8);
    // Persistent usage rises to 5 (0 idle left): both Docker commands throttle to 0.
    heartbeat(
        &mut f,
        "mac",
        json!({"persistent": [persistent_svc(&vol, 5, true, 5.)]}),
    );
    assert_eq!(job_by_key(&f, "older-docker").placement.limit, Some(0.));
    assert_eq!(job_by_key(&f, "with-sidecar").placement.limit, Some(0.));
    assert_eq!(f.device("mac")?["used"], 8);
    Ok(())
}

#[test]
fn leaves_room_prevents_permanent_cpu_starvation_for_sidecars_and_guest_jobs() -> Result<()> {
    // Case 1: 8-CPU node, persistent idle reserves 6, J0 = 1+sidecar 1,
    // W waits for 1+sidecar 2, J1 = 1+sidecar 1 must NOT backfill until W starts.
    let setup = || -> Result<(Fleet, Value)> {
        let mut f = Fleet::new(
            json!({"pc": {"cpu": 8, "ram": 16, "disk": 20, "repositoryIds": [7]}}),
            json!({}),
        )?;
        heartbeat(&mut f, "pc", json!({}));
        let vol = ready_volume(&mut f, "pc")?;
        heartbeat(
            &mut f,
            "pc",
            json!({"persistent": [persistent_svc(&vol, 6, false, 0.)]}),
        );
        let idle = json!({"persistent": [persistent_svc(&vol, 6, true, 0.)]});
        heartbeat(&mut f, "pc", idle.clone());
        Ok((f, idle))
    };

    // Subcase A: sidecar W vs sidecar J1, while pure-command J2 can still backfill.
    let (mut f, idle) = setup()?;
    launch(&mut f, json!([sidecar_step("j0", 1, 1, "pc")]))?;
    launch(&mut f, json!([sidecar_step("w", 1, 2, "pc")]))?;
    launch(&mut f, json!([sidecar_step("j1", 1, 1, "pc")]))?;
    launch(
        &mut f,
        json!([step("j2", json!({"device": "pc", "cpu": 1}))]),
    )?;
    assert_eq!(job_by_key(&f, "j0").state.status, Status::Running);
    assert_eq!(job_by_key(&f, "w").state.status, Status::Queued);
    assert_eq!(job_by_key(&f, "j1").state.status, Status::Queued);
    assert!(job_by_key(&f, "j1")
        .placement
        .waiting
        .as_deref()
        .unwrap_or("")
        .contains("Leaves room for w"));
    assert_eq!(job_by_key(&f, "j2").state.status, Status::Running);
    finish(&mut f, "j0", idle.clone());
    assert_eq!(job_by_key(&f, "w").state.status, Status::Running);
    assert_eq!(job_by_key(&f, "j1").state.status, Status::Queued);
    finish(&mut f, "w", idle);
    assert_eq!(job_by_key(&f, "j1").state.status, Status::Running);

    // Subcase B: nonthrottle Kind::Guest W waits for 2 permanent cores; sidecar J1 must not backfill.
    let (mut f, idle) = setup()?;
    launch(&mut f, json!([sidecar_step("j0", 1, 1, "pc")]))?;
    launch(&mut f, json!([guest_step("w", "main", 2, "pc")]))?;
    launch(&mut f, json!([sidecar_step("j1", 1, 1, "pc")]))?;
    assert_eq!(job_by_key(&f, "w").state.status, Status::Queued);
    assert_eq!(job_by_key(&f, "j1").state.status, Status::Queued);
    finish(&mut f, "j0", idle);
    assert_eq!(job_by_key(&f, "w").state.status, Status::Running);
    assert_eq!(job_by_key(&f, "j1").state.status, Status::Queued);

    // Subcase C: sidecar W waits for 2 permanent cores; nonthrottle Kind::Guest J1 must not backfill.
    let (mut f, idle) = setup()?;
    launch(&mut f, json!([sidecar_step("j0", 1, 1, "pc")]))?;
    launch(&mut f, json!([sidecar_step("w", 1, 2, "pc")]))?;
    launch(&mut f, json!([guest_step("j1", "main", 1, "pc")]))?;
    assert_eq!(job_by_key(&f, "w").state.status, Status::Queued);
    assert_eq!(job_by_key(&f, "j1").state.status, Status::Queued);
    finish(&mut f, "j0", idle);
    assert_eq!(job_by_key(&f, "w").state.status, Status::Running);
    assert_eq!(job_by_key(&f, "j1").state.status, Status::Queued);

    // Subcase D: nonthrottle Kind::Guest J0 ahead of sidecar W; sidecar J1 must not backfill.
    let (mut f, idle) = setup()?;
    launch(&mut f, json!([guest_step("j0", "main", 1, "pc")]))?;
    launch(&mut f, json!([sidecar_step("w", 1, 2, "pc")]))?;
    launch(&mut f, json!([sidecar_step("j1", 1, 1, "pc")]))?;
    assert_eq!(job_by_key(&f, "w").state.status, Status::Queued);
    assert_eq!(job_by_key(&f, "j1").state.status, Status::Queued);
    finish(&mut f, "j0", idle);
    assert_eq!(job_by_key(&f, "w").state.status, Status::Running);
    assert_eq!(job_by_key(&f, "j1").state.status, Status::Queued);
    Ok(())
}
