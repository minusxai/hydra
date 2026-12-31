use super::*;

#[test]
fn idle_requires_fresh_evidence_and_busy_is_sticky() -> Result<()> {
    let mut f = fleet();
    let id = listener(&mut f);
    for (state, blocked) in [
        ("unknown", true),
        ("idle", false),
        ("", true),
        ("busy", true),
        ("idle", true),
    ] {
        let runs = if state.is_empty() {
            json!({})
        } else {
            json!({(&id):{"runnerState":state,"log":"Listening for Jobs"}})
        };
        heartbeat(
            &mut f,
            "pc",
            json!({"runner":"example/project","runs":runs}),
        );
        let d = f.device("pc")?;
        assert_eq!(f.busy("pc", true), blocked);
        assert_eq!(f.can_reserve(&d, true), !blocked);
        assert!(!f.can_reserve(&d, false));
        assert_eq!(d["free"], 3);
        assert_eq!(d["ramFree"], 3);
        assert_eq!(f.jobs.len(), 1);
    }
    Ok(())
}

#[test]
fn repository_waits_for_both_grants_and_an_idle_listener_without_spending_its_slot() -> Result<()> {
    let mut f = fleet();
    let id = listener(&mut f);
    let row = json!({"id":"check","repoId":7,"repo":"example/project","sha":"a".repeat(40),
        "event":"pull_request","number":8,"lanes":["first","second"]});
    assert_eq!(f.repository(row.clone())?["status"], "queued");
    assert!(s(&job(&f, "first")["waiting"]).contains("external runner"));
    let idle = json!({(&id):{"runnerState":"idle"}});
    heartbeat(&mut f, "pc", json!({"repositoryIds":[],"runs":idle}));
    // The Mac advertised the repository, but only the PC has a matching hub grant.
    assert_eq!(f.repository(row.clone())?["status"], "queued");
    let offer = heartbeat(&mut f, "pc", json!({"runs":idle}));
    assert_eq!(arr(&offer["jobs"]).len(), 2);
    assert_eq!(f.repository(row)?["status"], "running");
    assert_eq!(job(&f, "first")["device"], "pc");
    assert_eq!(job(&f, "second")["status"], "queued");
    let d = f.device("pc")?;
    assert_eq!(d["free"], 1);
    assert_eq!(d["ramFree"], 1);
    let first = job(&f, "first")["id"].clone();
    heartbeat(
        &mut f,
        "pc",
        json!({"runs":{(&id):{"runnerState":"busy"},(s(&first)):{"exit":0}}}),
    );
    assert_eq!(job(&f, "second")["status"], "queued");
    heartbeat(&mut f, "pc", json!({"runs":{(&id):{"exit":0}}}));
    assert_eq!(job(&f, "second")["status"], "running");
    Ok(())
}

#[test]
fn raised_process_limits_reach_the_worker_and_never_overflow_to_hosted() -> Result<()> {
    let mut f = fleet();
    f.overflow = crate::github::capacity(&json!({"repo":"example/overflow"}));
    let j = spec("test", json!({"requires":{"cpu":1,"ram":1}}));
    assert!(f.can_host(&typed(j.clone())));
    let j = spec(
        "test",
        json!({"requires":{"cpu":1,"ram":1,"pids":512},"device":"pc"}),
    );
    assert!(!f.can_host(&typed(j.clone())));
    launch(&mut f, json!([j]))?;
    let offer = heartbeat(&mut f, "pc", json!({}));
    assert_eq!(offer["jobs"][0]["requires"]["pids"], 512);
    Ok(())
}

#[test]
fn overflow_uses_the_providers_architecture_and_concurrency_limit() -> Result<()> {
    let mut f = Fleet::new(json!({}), json!({})).unwrap();
    f.overflow = Some(Overflow {
        id: "remote",
        arch: Arch::Arm64,
        slots: 1,
        accepts: std::sync::Arc::new(|j| j.spec.environment.secrets.is_empty()),
    });
    launch(
        &mut f,
        json!([spec("first", json!({})), spec("second", json!({}))]),
    )?;
    let running = f.jobs().iter().find(|j| j.active()).unwrap();
    assert_eq!(running.placement.device, "remote");
    assert_eq!(running.placement.execution_arch, Some(Arch::Arm64));
    assert_eq!(
        f.jobs()
            .iter()
            .filter(|j| j.state.status == Status::Queued)
            .count(),
        1
    );
    let assigned = running.id.clone();
    assert!(!f.expire(now() + 120000)?);
    assert!(f.job(&assigned).unwrap().active());
    Ok(())
}

#[test]
fn remote_placement_survives_restart_and_cannot_be_claimed_by_a_like_named_node() -> Result<()> {
    let mut f = Fleet::new(json!({}), json!({}))?;
    f.overflow = Some(Overflow {
        id: "pool",
        arch: Arch::X64,
        slots: 1,
        accepts: std::sync::Arc::new(|_| true),
    });
    launch(&mut f, json!([spec("remote", json!({}))]))?;
    let id = f.jobs[0].id.clone();
    let mut f = Fleet::new(json!({"pool":{"cpu":2,"ram":3,"disk":5}}), stored(&f))?;
    assert_eq!(f.jobs[0].placement.provider.as_deref(), Some("pool"));
    let offer = heartbeat(&mut f, "pool", json!({"runs":{(&id):{"exit":0}}}));
    assert_eq!(offer["jobs"], json!([]));
    assert_eq!(f.jobs[0].state.status, Status::Running);
    assert_eq!(f.device("pool")?["free"], 2);
    assert!(!f.busy("pool", false));
    assert!(!f.expire(now() + 100_000)?);
    Ok(())
}

#[test]
fn overflow_checks_each_target_even_when_the_provider_accepts_everything() -> Result<()> {
    let mut f = Fleet::new(json!({}), json!({}))?;
    f.overflow = Some(Overflow {
        id: "remote",
        arch: Arch::Arm64,
        slots: 1,
        accepts: std::sync::Arc::new(|_| true),
    });
    for mismatch in [
        json!({"arch":"x64"}),
        json!({"requires":{"arch":"x64"}}),
        json!({"arch":"arm64","requires":{"arch":"x64"}}),
        json!({"arch":"invalid"}),
        json!({"requires":{"arch":42}}),
        json!({"device":"other"}),
        json!({"localOnly":true}),
    ] {
        assert!(
            launch(&mut f, json!([spec("blocked", mismatch.clone())])).is_err(),
            "{mismatch}"
        );
        assert!(f.jobs.is_empty());
    }
    launch(
        &mut f,
        json!([spec(
            "allowed",
            json!({"device":"remote","requires":{"arch":"arm64"}})
        )]),
    )?;
    assert_eq!(f.jobs[0].placement.execution_arch, Some(Arch::Arm64));
    Ok(())
}

#[test]
fn local_and_github_capacity_agree_on_required_architecture() {
    let mut f = fleet();
    f.overflow = crate::github::capacity(&json!({"repo":"example/overflow"}));
    let pc = f.device("pc").unwrap();
    assert!(Job::from_json(
        &json!({"id":"bad","status":"queued","requires":{"arch":"unsupported"}})
    )
    .is_err());
    for (input, allowed) in [
        (json!({}), true),
        (json!({"arch":"x64","requires":{"arch":"x64"}}), true),
        (json!({"arch":"arm64"}), false),
        (json!({"requires":{"arch":"arm"}}), false),
        (json!({"arch":"x64","requires":{"arch":"arm64"}}), false),
        (json!({"os":"windows"}), false),
    ] {
        let job = typed(spec("build", input.clone()));
        assert_eq!(compatible(&pc, &job), allowed, "{input}");
        assert_eq!(f.can_host(&job), allowed, "{input}");
    }
}

mod runner;
