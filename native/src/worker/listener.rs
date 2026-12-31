// Ephemeral GitHub Actions listener enrollment, process/log observation and
// stale-registration health probing. Isolated from general job containers.
use super::*;
use scheduler::worker::RegKind;

mod session;
#[cfg(windows)]
pub(crate) mod windows;

#[cfg(windows)]
fn verified(path: &Path, expected: &str) -> bool {
    use sha2::{Digest, Sha256};
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).is_ok() && hex::encode(hash.finalize()) == expected
}

pub(crate) fn observe_output(reader: impl Read, mut observe: impl FnMut(&str)) {
    let mut line = Vec::with_capacity(256);
    for byte in std::io::BufReader::new(reader)
        .bytes()
        .map_while(Result::ok)
    {
        if matches!(byte, b'\r' | b'\n') {
            if !line.is_empty() {
                observe(&String::from_utf8_lossy(&line));
                line.clear();
            }
        } else if line.len() < 8192 {
            line.push(byte);
        }
    }
    if !line.is_empty() {
        observe(&String::from_utf8_lossy(&line));
    }
}

use crate::job::Os;
pub(crate) use session::{Session, Slot};

/// Only a local operator can authorize this combination. A hub assignment is
/// never sufficient authority to run a workflow under the worker account.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    pub repo: String,
    pub os: Os,
}

impl Target {
    pub(crate) fn label(&self) -> &'static str {
        match self.os {
            Os::Linux => "linux",
            Os::Macos => "macOS",
            Os::Windows => "windows",
        }
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            crate::github::valid_repository_name(&self.repo),
            "Invalid repository name"
        );
        match self.os {
            Os::Linux => {}
            Os::Macos => ensure!(
                cfg!(all(target_os = "macos", target_arch = "aarch64")),
                "macOS runners require Apple Silicon and Tart"
            ),
            Os::Windows => ensure!(
                cfg!(all(windows, target_arch = "x86_64")),
                "Native Windows runners require Windows x64"
            ),
        }
        Ok(())
    }

    pub(crate) fn read(root: &Path) -> Result<Option<Self>> {
        let contents = match fs::read_to_string(root.join("runner")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        // Before OS selection the file contained a slug for a Docker slot.
        let raw = contents.trim();
        let target = if crate::github::valid_repository_name(raw) {
            Self {
                repo: raw.to_owned(),
                os: Os::Linux,
            }
        } else {
            serde_json::from_str(raw)?
        };
        target.validate()?;
        Ok(Some(target))
    }

    fn requested(job: &Value) -> Result<Self> {
        let os = if job["os"].is_null() {
            Os::Linux
        } else {
            serde_json::from_value(job["os"].clone())?
        };
        let target = Self {
            repo: s(&job["runner"]).to_owned(),
            os,
        };
        target.validate()?;
        Ok(target)
    }

    fn enabled(&self, root: &Path) -> Result<bool> {
        Ok(Self::read(root)?.as_ref() == Some(self))
    }
}

fn runner_repo(cfg: &Value, j: &Value) -> Result<String> {
    let target = Target::requested(j)?;
    ensure!(
        target.enabled(Path::new(s(&cfg["root"])))?,
        "Runner disabled"
    );
    Ok(target.repo)
}

fn runner_name(id: &str) -> String {
    format!("hydra-{}", &id[..12])
}

fn start_listener(
    cfg: &Value,
    name: &str,
    (bridge, owner): (String, String),
    cancelled: impl Fn() -> bool,
) -> Result<()> {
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
            &owner,
            "--entrypoint",
            "/bin/bash",
            RUNNER_IMAGE,
            "-c",
            r#"for i in {1..120}; do if test -f /tmp/enrolled; then export ACTIONS_RUNNER_INPUT_JITCONFIG="$(cat /tmp/enrolled)"; rm /tmp/enrolled; exec ./run.sh; fi; sleep 1; done; exit 1"#,
        ],
    )?;
    ensure!(!cancelled(), "Runner cancelled");
    docker(cfg, &["start", name])?;
    ensure!(!cancelled(), "Runner cancelled");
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

fn registration_request(target: &Target, name: &str) -> Value {
    json!({"name":name, "runner_group_id":1, "labels":["self-hosted","hydra",target.label()]})
}

fn receipt_path(root: &Path, ticket: &str) -> PathBuf {
    root.join(format!("hydra-{ticket}.registration"))
}

// Publish a complete identity or nothing. Never persist the JIT credential or
// replace a receipt whose runner may still need to be removed.
fn record_registration(root: &Path, ticket: &str, repo: &str, id: u64) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer(&mut file, &json!({"repo":repo,"id":id}))?;
    file.as_file().sync_all()?;
    file.persist_noclobber(receipt_path(root, ticket))?;
    Ok(())
}

fn jit(root: &Path, target: &Target, ticket: &str) -> Result<String> {
    let name = runner_name(ticket);
    crate::github::check_runner_target(&target.repo, target.enabled(root)?)?;
    ensure!(target.enabled(root)?, "Runner disabled");
    let response = crate::github::api(
        &json!({"repo":target.repo}),
        "actions/runners/generate-jitconfig",
        Some(registration_request(target, &name)),
        None,
    )?;
    let config = s(&response["encoded_jit_config"]);
    let id = response["runner"]["id"]
        .as_u64()
        .filter(|id| *id > 0)
        .context("Missing registration ID")?;
    ensure!(
        response["runner"]["name"] == name && !config.is_empty() && !config.contains(['\r', '\n']),
        "Invalid registration"
    );
    record_registration(root, ticket, &target.repo, id)?;
    ensure!(target.enabled(root)?, "Runner disabled during enrollment");
    Ok(config.to_owned())
}

// The local ticket marker survives crashes and is removed after teardown.
// A receipt outliving that marker is safe to retry, even after a restart.
#[derive(Default)]
struct Registrations {
    last: Option<Instant>,
    pending: Option<thread::JoinHandle<()>>,
}

impl Registrations {
    fn sweep(&mut self, cfg: &Value, root: &Path, jobs: &[Value]) {
        if self.pending.as_ref().is_some_and(|t| !t.is_finished())
            || self
                .last
                .is_some_and(|t| t.elapsed() < Duration::from_secs(15))
        {
            return;
        }
        self.last = Some(Instant::now());
        let Ok(entries) = fs::read_dir(root) else {
            return;
        };
        let ids: Vec<_> = entries
            .flatten()
            .filter_map(|entry| {
                let file = entry.file_name();
                let id = file
                    .to_str()?
                    .strip_prefix("hydra-")?
                    .strip_suffix(".registration")?;
                (valid(id)
                    && entry.file_type().ok()?.is_file()
                    && !jobs.iter().any(|j| j["id"] == id))
                .then(|| id.to_owned())
            })
            .collect();
        if !ids.is_empty() {
            let root = root.to_owned();
            let cfg = cfg.clone();
            self.pending = Some(thread::spawn(move || {
                for id in ids {
                    if !registration_stopped(&root, &id, |name| containers::absent(&cfg, name)) {
                        continue;
                    }
                    if deregister(&root, &id).is_err() {
                        eprintln!(
                            "Will retry GitHub runner deregistration for {}",
                            runner_name(&id)
                        );
                    }
                }
            }));
        }
    }
}

// A crash can leave a Docker ticket whose bridge sweep has since removed
// the container. Reclaim only an exact Docker marker with proven absence.
fn registration_stopped(root: &Path, id: &str, absent: impl FnOnce(&str) -> bool) -> bool {
    let name = format!("hydra-j-{id}");
    let marker = root.join(&name);
    match marker.symlink_metadata() {
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        Ok(m) if m.is_file() && m.len() <= BUSY_RUNNER.len() as u64 => {
            fs::read(&marker).is_ok_and(|b| b == ASSIGNED || b == BUSY_RUNNER)
                && absent(&name)
                && fs::remove_file(marker).is_ok()
        }
        _ => false,
    }
}

/// Called only after the local listener has stopped. A matching display name
/// alone never authorizes deletion of a registration.
pub(super) fn deregister(root: &Path, id: &str) -> Result<()> {
    let name = runner_name(id);
    let path = receipt_path(root, id);
    let raw = match fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    let receipt: Value = serde_json::from_slice(&raw)?;
    let expected = receipt["id"]
        .as_u64()
        .filter(|id| *id > 0)
        .context("Invalid runner ID")?;
    ensure!(
        crate::github::valid_repository_name(s(&receipt["repo"])),
        "Invalid registration"
    );
    let client = json!({"repo":receipt["repo"]});
    let page = crate::github::api(&client, &format!("actions/runners?name={name}"), None, None)?;
    if page["total_count"] != 0 {
        let (kind, actual) = registration(&page, &name);
        ensure!(
            matches!(kind, RegKind::Online | RegKind::Offline) && actual == expected,
            "Registration still busy or changed"
        );
        crate::github::api(
            &client,
            &format!("actions/runners/{actual}"),
            None,
            Some("DELETE"),
        )?;
    }
    fs::remove_file(path)?;
    Ok(())
}

// The executor owns the join handle until enrollment has stopped writing to
// Docker. Cancellation may race a GitHub response, so Session::jit always
// persists its receipt before deciding whether to deliver the credential.
pub(super) fn enroll(
    cfg: &Value,
    j: &Value,
    name: &str,
    services: &Services,
) -> Result<(Session, thread::JoinHandle<Result<()>>)> {
    let target = Target::requested(j)?;
    ensure!(target.os == Os::Linux, "Expected a Docker runner");
    let root = Path::new(s(&cfg["root"]));
    ensure!(target.enabled(root)?, "Runner disabled");
    let session = Session::new(root, s(&j["id"]), target);
    let task = session.clone();
    let bridge = services.runner_bridge(j);
    let cfg = cfg.clone();
    let name = name.to_owned();
    let worker = thread::Builder::new().spawn(move || {
        ensure!(!task.cancelled(), "Runner cancelled");
        start_listener(&cfg, &name, bridge()?, || task.cancelled())?;
        let config = task.jit()?;
        deliver(&cfg, &name, &config)
    })?;
    Ok((session, worker))
}

fn deliver(cfg: &Value, name: &str, config: &str) -> Result<()> {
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
    let label = runner_name(s(&j["id"]));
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
        let disabled = Target::requested(j)
            .and_then(|t| t.enabled(Path::new(s(&cfg["root"]))))
            .is_ok_and(|enabled| !enabled);
        if disabled {
            // A listener can be stuck connecting before it ever reports idle.
            // Re-read both logs and processes to catch a concurrent claim.
            let unclaimed = observe(cfg, name, marker, r) && r["runnerState"] != "busy";
            return (unclaimed, false);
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

    #[test]
    fn registration_is_published_once_without_credentials() -> Result<()> {
        let root = tempfile::tempdir()?;
        let id = crate::util::new_id();
        record_registration(root.path(), &id, "org/repo", 13)?;
        assert!(record_registration(root.path(), &id, "org/repo", 17).is_err());
        let bytes = fs::read(receipt_path(root.path(), &id))?;
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes)?,
            json!({"repo":"org/repo","id":13})
        );
        assert_eq!(fs::read_dir(root.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn disabling_a_connecting_docker_listener_rechecks_for_claims() -> Result<()> {
        let root = tempfile::tempdir()?;
        let script = root.path().join("engine");
        let cfg = json!({"root":root.path(),"docker":"/bin/sh","args":[script]});
        let job = json!({"runner":"org/project","os":"linux"});
        let marker = root.path().join("assignment");
        claim(&marker)?;
        for busy in [false, true] {
            let seen = root.path().join("seen");
            let _ = fs::remove_file(&seen);
            let logs = if busy {
                "echo 'Running job: test'"
            } else {
                "echo connecting"
            };
            fs::write(&script, format!(
                "case $1 in logs) if test -e '{0}'; then {logs}; else touch '{0}'; echo connecting; fi;; top) echo '123 Runner.Listener';; esac",
                seen.display()
            ))?;
            let mut run = json!({});
            assert_eq!(
                check_retirement(&cfg, &job, "test", &marker, 2, &mut run),
                (!busy, false)
            );
            assert_eq!(run["runnerState"] == "busy", busy);
        }
        Ok(())
    }

    fn registered(status: &str, busy: bool, id: u64) -> Value {
        json!({"total_count":1, "runners":[{"name":"hydra-abc","id":id,"status":status,"busy":busy}]})
    }

    #[test]
    fn registration_waits_for_docker_absence_and_never_removes_vm_claims() -> Result<()> {
        let root = tempfile::tempdir()?;
        let id = crate::util::new_id();
        let path = root.path().join(format!("hydra-j-{id}"));
        for value in [ASSIGNED, BUSY_RUNNER] {
            fs::write(&path, value)?;
            assert!(!registration_stopped(root.path(), &id, |_| false));
            assert!(path.exists());
            assert!(registration_stopped(root.path(), &id, |_| true));
            assert!(!path.exists());
        }
        fs::write(&path, br#"{"repo":"org/repo","os":"macos"}"#)?;
        assert!(!registration_stopped(root.path(), &id, |_| true));
        assert!(path.exists());
        Ok(())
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
        let started = start_listener(&cfg, &name, services.runner_bridge(&j)()?, || false);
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
