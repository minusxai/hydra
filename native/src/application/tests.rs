use super::*;

#[test]
fn service_examples_run_with_private_ports_and_named_storage() {
    for raw in [
        include_str!("../../../apps/dev/t3.yaml"),
        include_str!("../../../apps/dev/pi.yaml"),
        include_str!("../../../apps/dev/postgres.yaml"),
    ] {
        let service: Manifest = serde_saphyr::from_str(raw).unwrap();
        let args = service.args("test").unwrap();
        assert_eq!(args[0], "create");
        assert!(!args.iter().any(|a| a.starts_with("--restart")));
        assert!(args
            .iter()
            .any(|a| a == "--volume=hydra-w-test:/work:nocopy"));
        assert!(args
            .iter()
            .filter(|a| a.starts_with("--publish"))
            .all(|a| a.starts_with("--publish=127.0.0.1:")));
    }
}

#[cfg(unix)]
fn ps_row(id: &str, name: &str, state: &str, volume: &str, cpu: &str, ram: &str) -> String {
    json!({
        "id": id,
        "name": name,
        "state": state,
        "volume": volume,
        "cpu": cpu,
        "ram": ram,
    })
    .to_string()
}

#[cfg(unix)]
fn fake_engine(path: &std::path::Path) -> Result<Value> {
    let script = path.join("docker");
    fs::write(
        &script,
        r#"root=$1
shift
case "$1" in
  ps) printf '%s\n' "$@" > "$root/ps_args"; cat "$root/inventory" ;;
  stats) cat "$root/stats" ;;
  update)
    echo "$@" >> "$root/launch"
    if [ -f "$root/fail_update" ]; then
      echo "RAW_DOCKER_UPDATE_ERR: daemon busy" >&2
      exit 1
    fi
    ;;
  start)
    echo "$@" >> "$root/launch"
    if [ -f "$root/fail_start" ]; then
      echo "RAW_DOCKER_START_ERR: bind 127.0.0.1:5432 address already in use" >&2
      exit 1
    fi
    ;;
  *) exit 1 ;;
esac
"#,
    )?;
    Ok(json!({"docker":"/bin/sh","args":[script,path]}))
}

#[cfg(unix)]
#[test]
fn only_fresh_grants_can_start_the_reported_container() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    let cfg = fake_engine(path)?;
    let old = "a".repeat(64);
    let replacement = "b".repeat(64);
    let running = "c".repeat(64);
    let volume = crate::util::new_id();
    let inventory = path.join("inventory");
    let launch = path.join("launch");
    let rows = |id: &str, status: &str| {
        format!(
            "{}\n{}\n",
            ps_row(id, "hydra-first", status, &volume, "2", "4"),
            ps_row(&running, "hydra-second", "running", &volume, "3", "1"),
        )
    };
    fs::write(&inventory, rows(&old, "created"))?;
    assert!(scan(&cfg, &[], std::slice::from_ref(&old))?.is_empty());
    let ps_args = fs::read_to_string(path.join("ps_args"))?;
    assert!(ps_args.lines().any(|arg| arg == PS_FORMAT));
    let local = std::slice::from_ref(&volume);
    let initial = scan(&cfg, local, &[])?;
    assert_eq!(initial.len(), 2);
    assert_eq!(initial[0].state, ContainerState::Created);
    assert_eq!(initial[1].state, ContainerState::Running);
    assert_eq!(initial[1].usage, 3.); // Missing Docker stats charge the full reservation.
    assert!(!launch.exists());

    // Reusing a name and volume must not transfer the old grant.
    fs::write(&inventory, rows(&replacement, "created"))?;
    fs::write(path.join("stats"), format!("{running} 125%\n"))?;
    let next = scan(&cfg, local, &[old, running.clone()])?;
    assert_eq!(next[1].usage, 1.25);
    assert!(!launch.exists());
    scan(&cfg, local, std::slice::from_ref(&replacement))?;
    let called = fs::read_to_string(&launch)?;
    assert_eq!(
        called,
        format!("update --restart=unless-stopped {replacement}\nstart {replacement}\n")
    );

    fs::write(&inventory, rows(&replacement, "exited"))?;
    let stopped = scan(&cfg, local, &[replacement])?;
    assert_eq!(stopped[0].state, ContainerState::Unavailable);
    assert_eq!(fs::read_to_string(&launch)?, called);
    fs::write(&inventory, "incomplete")?;
    assert!(scan(&cfg, local, &[]).is_err());
    fs::write(&inventory, "")?;
    assert!(scan(&cfg, local, &[])?.is_empty());
    Ok(())
}

#[cfg(unix)]
#[test]
fn foreign_malformed_rows_do_not_stall_local_services_but_owned_errors_fail_safely() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    let cfg = fake_engine(path)?;
    let created = "a".repeat(64);
    let running = "b".repeat(64);
    let volume = crate::util::new_id();
    let local = std::slice::from_ref(&volume);
    let inventory = path.join("inventory");
    let launch = path.join("launch");

    let mixed = [
        ps_row("short", "foreign app", "running", "other-hub", "", ""),
        ps_row(
            "not-hex",
            "weird name",
            "",
            "foreign vol\nwith \"quotes\" and spaces",
            "two cores",
            "0",
        ),
        ps_row(&created, "hydra-first", "created", &volume, "2", "4"),
        ps_row("123", "empty-label", "exited", "", "", ""),
        json!({"volume": "another-foreign", "cpu": Value::Null, "ram": 123, "extra": true})
            .to_string(),
        ps_row(&running, "hydra-second", "running", &volume, "3", "1"),
    ]
    .join("\n");
    fs::write(&inventory, &mixed)?;
    fs::write(path.join("stats"), format!("{running} 50%\n"))?;
    let observed = scan(&cfg, local, &[])?;
    assert_eq!(observed.len(), 2);
    assert_eq!(observed[0].id, created);
    assert_eq!(observed[0].state, ContainerState::Created);
    assert_eq!(observed[1].id, running);
    assert_eq!(observed[1].state, ContainerState::Running);
    assert_eq!(observed[1].usage, 0.5);

    // Malformed or incomplete rows that could belong to this hub must reject
    // the whole scan before starting any approved container.
    let owned = ps_row(&created, "hydra-first", "created", &volume, "2", "4");
    for bad in [
        "incomplete".to_string(),
        json!({"id": running, "name": "hydra-second", "state": "running", "cpu": "2", "ram": "4"})
            .to_string(),
        json!({"id": running, "name": "hydra-second", "state": "running", "volume": volume, "cpu": "2"})
            .to_string(),
        json!({"id": running, "name": "hydra-second", "state": "running", "volume": volume, "cpu": "2", "ram": "4", "extra": "1"})
            .to_string(),
        ps_row(&running, "hydra-second", "running", &volume, "", "1"),
        ps_row(&running, "hydra-second", "running", &volume, "0", "1"),
        ps_row("short", "hydra-second", "running", &volume, "2", "1"),
        ps_row(&running, "not-hydra", "running", &volume, "2", "1"),
        ps_row(&running, "hydra-", "running", &volume, "2", "1"),
        ps_row(&running, "hydra-bad name", "running", &volume, "2", "1"),
        ps_row(&running, "hydra-second", "", &volume, "2", "1"),
        owned.clone(), // Duplicate owned container ID.
    ] {
        fs::write(&inventory, format!("{owned}\n{bad}\n"))?;
        assert!(scan(&cfg, local, std::slice::from_ref(&created)).is_err());
        assert!(!launch.exists());
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn failed_start_reports_unavailable_keeps_reservation_and_allows_safe_retry() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    let cfg = fake_engine(path)?;
    let container = "d".repeat(64);
    let inventory = path.join("inventory");
    let launch = path.join("launch");

    let mut fleet = crate::fleet::Fleet::new(json!({"pc":{"cpu":2,"ram":3,"disk":4}}), json!({}))?;
    let mut base = json!({"volumeVersion":1,"arch":"x64"});
    fleet.report("pc", &base, "")?;
    let volume = fleet.call("create", json!({"name":"svc","device":"pc","disk":4}))?;
    let vol_id = volume["id"].as_str().unwrap().to_string();
    base["volumes"] = json!({(&vol_id):{"ready":true}});

    fs::write(
        &inventory,
        format!(
            "{}\n",
            ps_row(&container, "hydra-app", "created", &vol_id, "2", "3")
        ),
    )?;
    let wait_report = |controller: &mut Persistent| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while controller
            .scan
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut report = base.clone();
        controller.report(&mut report, true);
        report
    };

    // Initial scan reports Created and obtains a hub reservation and grant.
    let mut controller = Persistent::default();
    controller.reconcile(&cfg, &json!({"volumes":[{"id":vol_id}],"persistent":[]}));
    let report = wait_report(&mut controller);
    assert_eq!(report["persistent"][0]["state"], "created");
    let offer = fleet.report("pc", &report, "")?;
    assert_eq!(offer["persistent"], json!([container]));
    assert_eq!(fleet.resources()["services"][0]["status"], "starting");

    // A failed docker start reports Unavailable without leaking raw stderr,
    // keeps the hub reservation, and withholds an immediate re-grant.
    fs::write(path.join("fail_start"), "")?;
    controller.reconcile(&cfg, &offer);
    let report = wait_report(&mut controller);
    assert_eq!(report["persistent"][0]["state"], "unavailable");
    assert!(!report["persistent"]
        .to_string()
        .contains("RAW_DOCKER_START_ERR"));
    assert!(report["persistent"][0].get("error").is_none());
    let after_fail = fleet.report("pc", &report, "")?;
    assert_eq!(after_fail["persistent"], json!([]));
    let resources = fleet.resources();
    assert_eq!(resources["services"][0]["reserved"], true);
    assert_eq!(resources["services"][0]["status"], "unavailable");
    assert_eq!(fleet.device("pc")?["ramFree"], 0);
    assert!(!resources.to_string().contains("RAW_DOCKER_START_ERR"));
    let first_attempt = fs::read_to_string(&launch)?;
    assert_eq!(
        first_attempt,
        format!("update --restart=unless-stopped {container}\nstart {container}\n")
    );

    // Even a stale grant cannot launch while the last observed state is Unavailable.
    // The follow-up scan sees the container is still created and re-exposes it safely.
    controller.reconcile(
        &cfg,
        &json!({"volumes":[{"id":vol_id}],"persistent":[container]}),
    );
    let report = wait_report(&mut controller);
    assert_eq!(fs::read_to_string(&launch)?, first_attempt);
    assert_eq!(report["persistent"][0]["state"], "created");

    // Once the transient error clears, the hub re-issues a safe retry grant using
    // the preserved reservation and the container starts cleanly.
    fs::remove_file(path.join("fail_start"))?;
    let retry_offer = fleet.report("pc", &report, "")?;
    assert_eq!(retry_offer["persistent"], json!([container]));
    controller.reconcile(&cfg, &retry_offer);
    let _ = wait_report(&mut controller);
    let two_attempts = fs::read_to_string(&launch)?;
    assert_eq!(two_attempts, format!("{first_attempt}{first_attempt}"));

    fs::write(
        &inventory,
        format!(
            "{}\n",
            ps_row(&container, "hydra-app", "running", &vol_id, "2", "3")
        ),
    )?;
    controller.reconcile(&cfg, &json!({"volumes":[{"id":vol_id}],"persistent":[]}));
    let report = wait_report(&mut controller);
    assert_eq!(report["persistent"][0]["state"], "running");
    fleet.report("pc", &report, "")?;
    assert_eq!(fleet.resources()["services"][0]["status"], "ready");
    assert_eq!(fleet.resources()["services"][0]["reserved"], true);

    // A failed docker update also reports Unavailable without invoking start.
    fs::write(path.join("fail_update"), "")?;
    fs::write(
        &inventory,
        format!(
            "{}\n",
            ps_row(&container, "hydra-app", "created", &vol_id, "2", "3")
        ),
    )?;
    let observed = scan(
        &cfg,
        std::slice::from_ref(&vol_id),
        std::slice::from_ref(&container),
    )?;
    assert_eq!(observed[0].state, ContainerState::Unavailable);
    let after_update_fail = format!("{two_attempts}update --restart=unless-stopped {container}\n");
    assert_eq!(fs::read_to_string(&launch)?, after_update_fail);

    // An exited/stopped container stays Unavailable and cannot be restarted by a grant.
    fs::remove_file(path.join("fail_update"))?;
    fs::write(
        &inventory,
        format!(
            "{}\n",
            ps_row(&container, "hydra-app", "exited", &vol_id, "2", "3")
        ),
    )?;
    let stopped = scan(
        &cfg,
        std::slice::from_ref(&vol_id),
        std::slice::from_ref(&container),
    )?;
    assert_eq!(stopped[0].state, ContainerState::Unavailable);
    assert_eq!(fs::read_to_string(&launch)?, after_update_fail);
    Ok(())
}

#[test]
fn only_a_confirmed_empty_scan_reports_removal() {
    let mut controller = Persistent::default();
    let heartbeat = |controller: &mut Persistent, up| {
        let mut report = json!({});
        controller.report(&mut report, up);
        report
    };
    assert!(heartbeat(&mut controller, true).get("persistent").is_none());
    controller.latest = Some(Inventory {
        started: Instant::now(),
        services: vec![],
    });
    assert_eq!(heartbeat(&mut controller, true)["persistent"], json!([]));
    controller.reconcile(&json!({}), &json!({"volumes":[{"id":"invalid"}]}));
    assert!(controller.scan.is_none());
    assert!(heartbeat(&mut controller, true).get("persistent").is_none());
    controller.latest = Some(Inventory {
        started: Instant::now(),
        services: vec![],
    });
    assert!(heartbeat(&mut controller, false)
        .get("persistent")
        .is_none());
    assert!(heartbeat(&mut controller, true).get("persistent").is_none());
}

#[test]
fn expired_or_rejected_evidence_requires_a_new_scan() {
    let empty = |started| Inventory {
        started,
        services: vec![],
    };
    let mut controller = Persistent {
        latest: Some(empty(Instant::now() - FRESHNESS)),
        ..Default::default()
    };
    let heartbeat = |controller: &mut Persistent| {
        let mut report = json!({});
        controller.report(&mut report, true);
        report
    };
    assert!(heartbeat(&mut controller).get("persistent").is_none());
    let complete = |controller: &mut Persistent| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while controller
            .scan
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        heartbeat(controller)
    };
    controller.latest = Some(empty(Instant::now()));
    // A scan queued against the old volume list is also invalid after rejection.
    controller.scan = Some(std::thread::spawn(move || Ok(empty(Instant::now()))));
    controller.invalidate();
    assert!(complete(&mut controller).get("persistent").is_none());
    controller.scan = Some(std::thread::spawn(move || Ok(empty(Instant::now()))));
    assert_eq!(complete(&mut controller)["persistent"], json!([]));
    controller.scan = Some(std::thread::spawn(move || {
        Ok(empty(Instant::now() - FRESHNESS))
    }));
    assert!(complete(&mut controller).get("persistent").is_none());
}
