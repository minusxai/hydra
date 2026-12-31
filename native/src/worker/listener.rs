// Ephemeral GitHub Actions listener enrollment, process/log observation and
// stale-registration health probing. Isolated from general job containers.
use super::*;
use scheduler::worker::RegKind;

fn runner_repo(cfg: &Value, j: &Value) -> Result<String> {
    let repo = fs::read_to_string(Path::new(s(&cfg["root"])).join("runner"))?;
    let repo = repo.trim();
    ensure!(
        j["runner"] == repo && crate::github::valid_repository_name(repo),
        "Runner disabled"
    );
    Ok(repo.to_owned())
}

fn runner_name(j: &Value) -> String {
    format!("hydra-{}", &s(&j["id"])[..12])
}

fn start_listener(cfg: &Value, j: &Value, name: &str, services: &Services) -> Result<()> {
    let (bridge, owner) = services.runner_bridge(j)?;
    docker(
        cfg,
        &[
            "create",
            "--name",
            name,
            "--label",
            "hydra=job",
            "--cpus=1",
            "--memory=2g",
            "--memory-swap=2g",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--pids-limit=256",
            "--log-opt=max-size=1m",
            "--network",
            &bridge,
            "--label",
            owner,
            "--entrypoint",
            "/bin/bash",
            RUNNER_IMAGE,
            "-c",
            r#"for i in {1..120}; do if test -f /tmp/enrolled; then export ACTIONS_RUNNER_INPUT_JITCONFIG="$(cat /tmp/enrolled)"; rm /tmp/enrolled; exec ./run.sh; fi; sleep 1; done; exit 1"#,
        ],
    )?;
    docker(cfg, &["start", name])?;
    // Check egress from the listener itself before requesting a JIT credential.
    // The public broker root answers 404. Only DNS, TLS and HTTP must succeed.
    docker(
        cfg,
        &[
            "exec",
            name,
            "curl",
            "-sS",
            "--max-time",
            "5",
            "--output",
            "/dev/null",
            "https://broker.actions.githubusercontent.com/",
        ],
    )?;
    Ok(())
}

pub(super) fn enroll(cfg: &Value, j: &Value, name: &str, services: &Services) -> Result<()> {
    let repo = runner_repo(cfg, j)?;
    let label = format!("name={}", runner_name(j));
    start_listener(cfg, j, name, services)?;
    crate::github::check_runner_target(&repo, runner_repo(cfg, j)? == repo)?;
    let config = checked(command(
        Command::new("gh").args([
            "api",
            "--hostname",
            "github.com",
            "-X",
            "POST",
            &format!("repos/{repo}/actions/runners/generate-jitconfig"),
            "-f",
            &label,
            "-F",
            "runner_group_id=1",
            "-f",
            "labels[]=self-hosted",
            "-f",
            "labels[]=hydra",
            "--jq",
            ".encoded_jit_config",
        ]),
        None,
        30,
    )?)?;
    ensure!(!config.is_empty(), "No registration received");
    checked(command(
        engine(cfg)?.args([
            "exec",
            "-i",
            name,
            "sh",
            "-c",
            "umask 077; cat > /tmp/enroll && mv /tmp/enroll /tmp/enrolled",
        ]),
        Some(config.as_bytes()),
        15,
    )?)?;
    Ok(())
}

pub(super) fn observe(cfg: &Value, name: &str, marker: &Path, r: &mut Value) -> bool {
    let was_busy = r["runnerState"] == "busy";
    if was_busy {
        return false;
    }
    let (marker_io_err, marked) = match fs::read_to_string(marker) {
        Ok(text) => (false, text.contains("\nbusy")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (false, false),
        _ => (true, false),
    };
    let idle = r["runnerState"] == "idle";
    let (text, has_worker, has_listener) = if marker_io_err {
        (None, false, false)
    } else {
        let text = containers::logs(cfg, name, if idle { "200" } else { "50000" })
            .ok()
            .map(|t| t.to_ascii_lowercase());
        let top = docker(cfg, &["top", name, "-eo", "pid,comm"]).unwrap_or_default();
        let has = |process: &str| {
            top.lines()
                .any(|line| line.split_whitespace().nth(1) == Some(process))
        };
        (text, has("Runner.Worker"), has("Runner.Listener"))
    };
    let log_claimed = text
        .as_ref()
        .is_some_and(|v| v.contains("running job:") || v.contains("completed with result"));
    let log_listening = text
        .as_ref()
        .is_some_and(|v| v.contains("listening for jobs"));
    let (state, msg) =
        match scheduler::worker::observe_listener_state(scheduler::worker::ListenerObsInput {
            was_busy,
            marker_io_err,
            marked,
            has_worker,
            has_listener,
            log_ok: text.is_some(),
            log_claimed,
            log_listening,
            was_idle: idle,
        }) {
            2 => {
                if !marked {
                    let _ = fs::OpenOptions::new()
                        .append(true)
                        .create(true)
                        .open(marker)
                        .and_then(|mut f| f.write_all(b"\nbusy"));
                }
                ("busy", "Running job: GitHub workflow")
            }
            1 => ("idle", "Listening for Jobs"),
            _ => (
                "unknown",
                match text.as_deref() {
                    Some(v)
                        if v.contains("registration failed") || v.contains("failed to connect") =>
                    {
                        "Runner registration failed"
                    }
                    Some(v) if v.contains("connected to github") => "Connected to GitHub",
                    _ => "",
                },
            ),
        };
    r["runnerState"] = json!(state);
    r["log"] = json!(msg);
    text.is_some() && has_listener
}

fn registration(page: &Value, label: &str) -> (RegKind, u64) {
    let runners = list(&page["runners"]);
    let len = runners.len().min(u32::MAX as usize) as u32;
    let total = page["total_count"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let runner = runners.first();
    let id = runner.and_then(|r| r["id"].as_u64()).unwrap_or(0);
    let name_ok = runner.is_some_and(|r| r["name"] == label);
    let busy_opt = runner.and_then(|r| r["busy"].as_bool());
    let status = runner.map(|r| s(&r["status"])).unwrap_or("");
    let kind = scheduler::worker::classify_registration(scheduler::worker::RegistrationInput {
        len,
        total,
        id,
        name_ok,
        has_busy: busy_opt.is_some(),
        busy: busy_opt.unwrap_or(false),
        status_online: status == "online",
        status_offline: status == "offline",
    });
    (kind, id)
}

fn check_registration(cfg: &Value, j: &Value) -> Option<(RegKind, u64)> {
    let repo = runner_repo(cfg, j).ok()?;
    let label = runner_name(j);
    let endpoint = format!("repos/{repo}/actions/runners?name={label}");
    let result = checked(
        command(
            Command::new("gh").args(["api", "--hostname", "github.com", &endpoint]),
            None,
            4,
        )
        .ok()?,
    )
    .ok()?;
    Some(registration(&serde_json::from_str(&result).ok()?, &label))
}

// A stale listening line can outlive the broker session. A missed probe,
// worker restart or replacement registration must break the offline streak.
fn listener_health(
    r: &mut Value,
    at: i64,
    probe: impl FnOnce() -> Option<(RegKind, u64)>,
    fresh_listener: impl FnOnce(&mut Value) -> bool,
) -> bool {
    let elapsed = at.saturating_sub(r["runnerCheckedAt"].as_i64().unwrap_or_default());
    let elapsed_ms = u64::try_from(elapsed).unwrap_or(u64::MAX);
    let last = r["offlineRunner"].as_u64();
    match scheduler::worker::listener_health_gate(
        r["runnerState"] == "busy",
        elapsed_ms,
        last.is_some(),
    ) {
        scheduler::worker::HealthGate::SkipBusy | scheduler::worker::HealthGate::SkipRateLimit => {
            return false;
        }
        scheduler::worker::HealthGate::SkipRateLimitUnknown => {
            r["runnerState"] = json!("unknown");
            r["log"] = json!("GitHub reports this listener offline. Rechecking.");
            return false;
        }
        scheduler::worker::HealthGate::Probe => {}
    }
    r["runnerCheckedAt"] = json!(at);
    r["offlineRunner"] = Value::Null;
    let (kind, id) = probe().unwrap_or((RegKind::None, 0));
    match kind {
        RegKind::Busy => {
            r["runnerState"] = json!("busy");
            r["log"] = json!("Running job: GitHub workflow");
        }
        RegKind::Offline => {
            r["offlineRunner"] = json!(id);
            let streak =
                scheduler::worker::listener_offline_streak(last.unwrap_or(0), id, elapsed_ms, kind);
            let present = streak && fresh_listener(r);
            let claimed = r["runnerState"] == "busy";
            if !claimed {
                r["runnerState"] = json!("unknown");
                r["log"] = json!("GitHub reports this listener offline. Rechecking.");
            }
            return scheduler::retire_listener(last == Some(id), streak, present, claimed);
        }
        RegKind::Online | RegKind::None => {}
    }
    false
}

pub(super) fn check_retirement(
    cfg: &Value,
    j: &Value,
    name: &str,
    marker: &Path,
    phase: u32,
    r: &mut Value,
) -> (bool, bool) {
    if phase < 2 {
        r["runnerState"] = json!("unknown");
        return (false, false);
    }
    if r["runnerRetired"] == true {
        return (false, false);
    }
    if j["runnerState"] == "busy" {
        r["runnerState"] = json!("busy");
    }
    let present = observe(cfg, name, marker, r);
    if phase == 2 && present && r["runnerState"] != "busy" {
        let disabled = r["runnerState"] == "idle"
            && Path::new(s(&cfg["root"]))
                .join("runner")
                .try_exists()
                .is_ok_and(|v| !v);
        if disabled {
            return (true, false);
        }
        let stale = listener_health(
            r,
            now(),
            || check_registration(cfg, j),
            |r| observe(cfg, name, marker, r),
        );
        return (stale, stale);
    }
    (false, false)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn listener_requires_process_and_evidence_and_never_reopens_after_a_claim() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("assignment");
        claim(&marker).unwrap();
        let script = tmp.path().join("engine");
        let cfg = json!({"docker":"/bin/sh","args":[script]});
        let mut r = json!({});
        for (log, process, state) in [
            ("Listening for Jobs", "bash", "unknown"),
            ("Ready", "Runner.Listener", "unknown"),
            ("Listening for Jobs", "Runner.Listener", "idle"),
            ("rotation", "Runner.Listener", "idle"),
            ("Running job: private-task", "Runner.Listener", "busy"),
        ] {
            fs::write(
                &script,
                format!("case $1 in logs) echo '{log}';; top) echo '123 {process}';; esac\n"),
            )
            .unwrap();
            observe(&cfg, "test", &marker, &mut r);
            assert_eq!(r["runnerState"], state);
            assert!(!r.to_string().contains("private-task"));
        }
        fs::write(
            &script,
            "case $1 in logs) echo 'Listening for Jobs';; top) echo '1 Runner.Listener';; esac\n",
        )
        .unwrap();
        let mut restored = json!({});
        observe(&cfg, "test", &marker, &mut restored);
        assert_eq!(restored["runnerState"], "busy");
    }

    fn registered(status: &str, busy: bool, id: u64) -> Value {
        json!({"total_count":1, "runners":[{"name":"hydra-abc","id":id,"status":status,"busy":busy}]})
    }

    #[test]
    fn health_requires_one_unambiguous_nonbusy_offline_registration() {
        let offline = registered("offline", false, 5);
        let unknown = |page: &Value, label| matches!(registration(page, label).0, RegKind::None);
        assert!(matches!(
            registration(&offline, "hydra-abc"),
            (RegKind::Offline, 5)
        ));
        assert!(unknown(&offline, "hydra-ab"));
        assert!(matches!(
            registration(&registered("offline", true, 5), "hydra-abc").0,
            RegKind::Busy
        ));
        assert!(matches!(
            registration(&registered("online", false, 5), "hydra-abc").0,
            RegKind::Online
        ));
        for field in ["busy", "status", "name", "id"] {
            let mut row = offline.clone();
            row["runners"][0].as_object_mut().unwrap().remove(field);
            assert!(unknown(&row, "hydra-abc"));
        }
        let mut duplicate = offline.clone();
        duplicate["total_count"] = json!(2);
        assert!(unknown(&duplicate, "hydra-abc"));
        assert!(unknown(&registered("unknown", false, 5), "hydra-abc"));
    }

    #[test]
    fn stale_listener_rechecks_github_and_processes_before_retirement() {
        use RegKind::{Busy, Offline, Online};
        let mut r = json!({"runnerState":"idle"});
        let tick = |r: &mut Value, t, result, idle: bool| {
            listener_health(
                r,
                t,
                || result,
                |r| {
                    if !idle {
                        r["runnerState"] = json!("busy")
                    }
                    true
                },
            )
        };
        assert!(!tick(&mut r, 100_000, Some((Offline, 5)), true));
        assert_eq!(r["runnerState"], "unknown");
        assert!(!listener_health(
            &mut r,
            101_000,
            || panic!("rate limit"),
            |_| panic!()
        ));
        assert!(!tick(&mut r, 120_000, Some((Online, 5)), true));
        assert!(!tick(&mut r, 140_000, Some((Offline, 5)), true));
        assert!(!tick(&mut r, 160_000, None, true));
        assert!(!tick(&mut r, 180_000, Some((Offline, 5)), true));
        assert!(!tick(&mut r, 200_000, Some((Offline, 7)), true));
        assert!(!tick(&mut r, 400_000, Some((Offline, 7)), true));
        assert!(!listener_health(
            &mut r,
            420_000,
            || Some((Offline, 7)),
            |_| false
        ));
        assert!(tick(&mut r, 440_000, Some((Offline, 7)), true));
        assert!(!tick(&mut r, 460_000, Some((Offline, 7)), false));
        assert_eq!(r["runnerState"], "busy");
        assert!(!listener_health(
            &mut r,
            480_000,
            || panic!("never recheck claimed"),
            |_| panic!()
        ));
        let mut r = json!({"runnerState":"idle"});
        assert!(!tick(&mut r, 500_000, Some((Offline, 7)), true));
        assert!(!tick(&mut r, 520_000, Some((Busy, 7)), true));
        assert_eq!(r["runnerState"], "busy");
    }

    #[test]
    #[ignore = "requires HYDRA_TEST_DOCKER, the Actions image and broker network access"]
    fn docker_listener_bridge_has_egress_and_is_swept_after_worker_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cfg = json!({"node":"fixture","root":dir.path(),"args":["--context",std::env::var("HYDRA_TEST_DOCKER")?],"docker":"docker"});
        let j =
            json!({"id":uuid::Uuid::new_v4().to_string(),"runner":"org/repo","status":"running"});
        let name = tag("j", s(&j["id"]))?;
        let net = tag("n", s(&j["id"]))?;
        let mut services = Services::new(&cfg)?;
        services.sync(&json!({"jobs":[j]}))?;
        // Stop short of registration. No GitHub credentials are used.
        let started = start_listener(&cfg, &j, &name, &services);
        let networks = docker(
            &cfg,
            &["inspect", "-f", "{{json .NetworkSettings.Networks}}", &name],
        );
        let mut recovered = Services::new(&cfg)?;
        let limit = Instant::now() + Duration::from_secs(20);
        loop {
            recovered.sync(&json!({"jobs":[]}))?;
            if docker(
                &cfg,
                &["network", "ls", "--filter", &format!("name=^{net}$"), "-q"],
            )?
            .is_empty()
            {
                break;
            }
            ensure!(Instant::now() < limit, "bridge left behind");
            thread::sleep(Duration::from_millis(100));
        }
        started?;
        let attachments: Value = serde_json::from_str(&networks?)?;
        assert_eq!(attachments.as_object().unwrap().len(), 1);
        assert!(attachments.get(&net).is_some());
        assert!(docker(&cfg, &["ps", "-aq", "--filter", &format!("name=^/{name}$")])?.is_empty());
        Ok(())
    }
}
