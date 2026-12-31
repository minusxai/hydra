// The VM and native runner are long-lived processes. Provisioning, credential
// exchange and teardown run off the heartbeat thread. A crash leaves a local
// claim: the next worker must tear it down, never listen twice for one ticket.
use super::*;
use crate::{accelerator::tart::runner as mac, job::RunnerState};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone)]
pub(crate) struct Session {
    root: PathBuf,
    id: String,
    target: Target,
    state: Arc<Mutex<RunnerState>>,
    stop: Arc<AtomicBool>,
}

impl Session {
    pub(super) fn new(root: &Path, id: &str, target: Target) -> Self {
        Self {
            root: root.to_owned(),
            id: id.to_owned(),
            target,
            state: Arc::new(Mutex::new(RunnerState::Unknown)),
            stop: Arc::default(),
        }
    }
    pub(crate) fn cancelled(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
    pub(crate) fn jit(&self) -> Result<String> {
        ensure!(!self.cancelled(), "Registration cancelled");
        let secret = jit(&self.root, &self.target, &self.id)?;
        ensure!(!self.cancelled(), "Registration cancelled");
        Ok(secret)
    }
    // Never copy listener output to a worker log or the hub. A late listening
    // message cannot reverse evidence that the runner has accepted a job.
    pub(crate) fn observe(&self, line: &str) {
        let text = line.to_ascii_lowercase();
        let mut state = self.state.lock().unwrap();
        if text.contains("running job:") || text.contains("completed with result") {
            *state = RunnerState::Busy;
        } else if *state != RunnerState::Busy && text.contains("listening for jobs") {
            *state = RunnerState::Idle;
        }
    }
    // An offline runner can stall before its first listening message. Probe
    // only after GitHub has registered it, never during VM or archive setup.
    fn stale(
        &self,
        run: &mut Value,
        at: i64,
        probe: impl FnOnce() -> Option<(RegKind, u64)>,
    ) -> bool {
        let before = *self.state.lock().unwrap();
        if before == RunnerState::Busy || !receipt_path(&self.root, &self.id).is_file() {
            return false;
        }
        listener_health(run, at, probe, |_| *self.state.lock().unwrap() == before)
    }

    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }
    fn run(&self, cfg: &Value, launch: bool) -> Result<i32> {
        let outcome = if launch {
            match self.target.os {
                Os::Macos => mac::run(cfg, &self.id, self),
                #[cfg(windows)]
                Os::Windows => windows::run(cfg, &self.id, self),
                #[cfg(not(windows))]
                Os::Windows => unreachable!(),
                Os::Linux => unreachable!(),
            }
        } else {
            Err(anyhow::anyhow!("Interrupted runner"))
        };
        // No terminal report before positive local teardown evidence.
        loop {
            let result = match self.target.os {
                Os::Macos => mac::cleanup(cfg, &self.id),
                #[cfg(windows)]
                Os::Windows => windows::cleanup(cfg, &self.id),
                #[cfg(not(windows))]
                Os::Windows => unreachable!(),
                Os::Linux => unreachable!(),
            };
            if result.is_ok() {
                break;
            }
            thread::sleep(Duration::from_secs(2));
        }
        outcome
    }
}

struct Task {
    session: Session,
    worker: thread::JoinHandle<Result<i32>>,
    retiring: bool,
}
#[derive(Default)]
pub(crate) struct Slot {
    task: Option<Task>,
    // Survives a panic in the adapter thread. Rebuilt from local markers
    // before dispatch, independent of how the hub describes a stop request.
    claims: HashMap<String, Target>,
    scanned: bool,
    registrations: super::Registrations,
}

impl Slot {
    pub(crate) fn owns(&self, id: &str) -> bool {
        self.task.as_ref().is_some_and(|t| t.session.id == id)
    }

    pub(crate) fn collect(&mut self, runs: &mut Value) {
        let Some(task) = self.task.as_ref() else {
            return;
        };
        let run = &mut runs[&task.session.id];
        let finished = task.worker.is_finished();
        let mut state = *task.session.state.lock().unwrap();
        if state == RunnerState::Idle && !run["offlineRunner"].is_null() {
            state = RunnerState::Unknown;
        }
        run["runnerState"] = json!(state);
        run["log"] = json!(match state {
            RunnerState::Unknown => "Preparing GitHub runner",
            RunnerState::Idle => "Listening for Jobs",
            RunnerState::Busy => "Running job: GitHub workflow",
        });
        set_running(
            run,
            !task.session.cancelled() && !finished && state != RunnerState::Unknown,
        );
        if !finished {
            return;
        }
        let task = self.task.take().unwrap();
        set_running(run, false);
        let Ok(outcome) = task.worker.join() else {
            // A panicked adapter has not confirmed teardown. Its durable
            // marker routes the next reconciliation through recovery.
            run["runnerState"] = json!("unknown");
            return;
        };
        self.claims.remove(&task.session.id);
        if task.session.cancelled() {
            run["exit"] = json!(137);
            if task.retiring && run["runnerState"] != "busy" {
                run["runnerRetired"] = json!(true);
                run["log"] = json!("Retired GitHub runner");
            }
        } else {
            match outcome {
                Ok(exit) if exit != 0 || state == RunnerState::Busy => run["exit"] = json!(exit),
                _ => run["error"] = json!("GitHub runner interrupted or could not start. Check platform setup, networking and repository access."),
            }
        }
    }

    pub(crate) fn reconcile(
        &mut self,
        cfg: &Value,
        job: &Value,
        marker: &Path,
        run: &mut Value,
    ) -> Result<()> {
        let id = s(&job["id"]);
        let root = marker.parent().context("Missing runner directory")?;
        let cancelling = job["status"] == "cancelling";
        if let Some(task) = self.task.as_mut().filter(|t| t.session.id == id) {
            let session = &task.session;
            if cancelling || Target::requested(job).as_ref().ok() != Some(&session.target) {
                session.stop();
                return Ok(());
            }
            if job["runnerState"] == "busy" || run["runnerState"] == "busy" {
                *session.state.lock().unwrap() = RunnerState::Busy;
            }
            let observed = *session.state.lock().unwrap();
            if observed != RunnerState::Busy {
                let disabled = session.target.enabled(root).is_ok_and(|v| !v);
                let stale = !disabled
                    && !task.worker.is_finished()
                    && session.stale(run, now(), || check_registration(cfg, job));
                let mut state = session.state.lock().unwrap();
                if run["runnerState"] == "busy" {
                    *state = RunnerState::Busy;
                }
                if (disabled || stale) && *state != RunnerState::Busy {
                    task.retiring = true;
                    session.stop();
                }
            }
            return Ok(());
        }
        let target = Target::requested(job)?;
        ensure!(target.os != Os::Linux, "Expected a native or VM runner");
        if self.task.is_some() {
            return Ok(());
        }
        let interrupted = marker.try_exists()?;
        if !interrupted {
            if cancelling || !target.enabled(root)? {
                run["exit"] = json!(137);
                run["runnerRetired"] = json!(true);
                return Ok(());
            }
            if job["limit"].as_f64().unwrap_or_default() <= 0. {
                return Ok(());
            }

            let mut file = tempfile::NamedTempFile::new_in(root)?;
            serde_json::to_writer(&mut file, &target)?;
            file.as_file().sync_all()?;
            file.persist_noclobber(marker)?;
        } else {
            let prior: Target = serde_json::from_slice(&fs::read(marker)?)?;
            ensure!(prior == target, "Runner ownership changed");
        }
        self.claims.insert(id.to_owned(), target.clone());
        let session = Session::new(root, id, target);
        if cancelling {
            session.stop()
        }
        let task = session.clone();
        let cfg = cfg.clone();
        let worker = thread::Builder::new().spawn(move || task.run(&cfg, !interrupted))?;
        self.task = Some(Task {
            session,
            worker,
            retiring: false,
        });
        Ok(())
    }

    pub(crate) fn claimed(&self, id: &str) -> bool {
        self.claims.contains_key(id)
    }

    fn scan(&mut self, root: &Path) -> Result<()> {
        if self.scanned {
            return Ok(());
        }
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let filename = entry.file_name();
            let Some(id) = filename.to_str().and_then(|n| n.strip_prefix("hydra-j-")) else {
                continue;
            };
            if !valid(id) || !entry.file_type()?.is_file() || entry.metadata()?.len() > 4096 {
                continue;
            }
            let Ok(target) = serde_json::from_slice::<Target>(&fs::read(entry.path())?) else {
                continue;
            };
            if target.os != Os::Linux {
                self.claims.insert(id.to_owned(), target);
            }
        }
        self.scanned = true;
        Ok(())
    }

    /// Recover one claim at a time. A changed or missing offer cannot reroute
    /// a running listener to an executor that knows nothing about its process.
    pub(crate) fn sync(
        &mut self,
        cfg: &Value,
        root: &Path,
        jobs: &[Value],
        runs: &mut Value,
    ) -> Result<()> {
        self.registrations.sweep(cfg, root, jobs);
        self.scan(root)?;
        if let Some(task) = &self.task {
            let session = &task.session;
            let matches = jobs.iter().any(|j| {
                j["id"] == session.id && Target::requested(j).as_ref().ok() == Some(&session.target)
            });
            if !matches {
                session.stop();
            }
            return Ok(());
        }
        // Leave foreign or invalid claims untouched. They cannot authorize
        // cleanup on this machine or prevent unrelated work from progressing.
        if let Some((id, target)) = self.claims.iter().find(|(_, t)| t.validate().is_ok()) {
            let id = id.clone();
            let mut prior = json!({"id":id,"runner":target.repo,"os":target.os});
            if !jobs.iter().any(|j| {
                j["id"] == id
                    && j["status"] != "cancelling"
                    && Target::requested(j).as_ref().ok() == Some(target)
            }) {
                prior["status"] = json!("cancelling");
            }
            let marker = root.join(format!("hydra-j-{id}"));
            if marker.try_exists()? {
                self.reconcile(cfg, &prior, &marker, &mut runs[&id])?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(os: Os) -> Target {
        Target {
            repo: "owner/project".to_owned(),
            os,
        }
    }

    #[test]
    fn unconnected_sessions_require_registration_and_two_offline_probes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        for os in [Os::Windows, Os::Macos] {
            let id = crate::util::new_id();
            let session = Session::new(tmp.path(), &id, target(os));
            let mut run = json!({"runnerState":"unknown"});
            let offline = || Some((RegKind::Offline, 11));
            assert!(!session.stale(&mut run, 80_000, || panic!("still preparing")));
            record_registration(tmp.path(), &id, "owner/project", 11)?;
            assert!(!session.stale(&mut run, 100_000, offline));
            assert!(!session.stale(&mut run, 120_000, || None));
            assert!(!session.stale(&mut run, 140_000, offline));
            assert!(session.stale(&mut run, 160_000, offline));
            assert!(!session.stale(&mut run, 180_000, || {
                session.observe("Running job: claimed");
                offline()
            }));
            assert!(!session.stale(&mut run, 200_000, || panic!("already claimed")));
        }
        Ok(())
    }

    #[test]
    fn github_labels_select_guest_not_host() {
        for (os, label) in [
            (Os::Macos, "macOS"),
            (Os::Windows, "windows"),
            (Os::Linux, "linux"),
        ] {
            let request = registration_request(&target(os), "test-runner");
            assert_eq!(
                request,
                json!({"name":"test-runner","runner_group_id":1,"labels":["self-hosted","hydra",label]})
            );
        }
    }

    #[test]
    fn old_enrollments_only_allow_docker_and_configuration_is_local() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("runner");
        assert!(Target::read(tmp.path())?.is_none());
        fs::write(&path, "owner/project\n")?;
        assert!(target(Os::Linux).enabled(tmp.path())?);
        assert!(!target(Os::Windows).enabled(tmp.path())?);
        assert!(!target(Os::Macos).enabled(tmp.path())?);
        assert!(!Target {
            repo: "owner/other".to_owned(),
            os: Os::Linux
        }
        .enabled(tmp.path())?);
        for value in [
            json!({"repo":"owner/project","os":"host"}),
            json!({"repo":"bad","os":"linux"}),
            json!({"repo":"owner/project","os":"linux","command":"other"}),
        ] {
            fs::write(&path, value.to_string())?;
            assert!(Target::read(tmp.path()).is_err());
        }
        assert!(Target::requested(&json!({"runner":"owner/project","os":"unsupported"})).is_err());
        Ok(())
    }

    #[test]
    fn claims_are_loaded_once_and_only_confirmed_teardown_releases_them() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let id = crate::util::new_id();
        let marker = tmp.path().join(format!("hydra-j-{id}"));
        fs::write(&marker, serde_json::to_vec(&target(Os::Windows))?)?;
        let mut slots = Slot::default();
        slots.scan(tmp.path())?;
        assert!(slots.claimed(&id));
        let session = Session::new(tmp.path(), &id, target(Os::Windows));
        slots.task = Some(Task {
            session: session.clone(),
            worker: thread::spawn(|| Ok(137)),
            retiring: false,
        });
        let mut runs = json!({});
        slots.sync(
            &json!({}),
            tmp.path(),
            &[json!({"id":id,"os":"linux","runner":"owner/project"})],
            &mut runs,
        )?;
        assert!(session.cancelled());
        let until = Instant::now() + Duration::from_secs(3);
        while slots.owns(&id) && Instant::now() < until {
            slots.collect(&mut runs);
            thread::yield_now();
        }
        slots.sync(&json!({}), tmp.path(), &[], &mut runs)?;
        assert!(!slots.claimed(&id) && !slots.owns(&id));
        assert_eq!(runs[&id]["exit"], 137);
        Ok(())
    }

    #[test]
    fn busy_is_sticky_and_listener_lines_never_reach_hub() {
        let mut slots = Slot::default();
        let id = crate::util::new_id();
        let session = Session::new(Path::new("."), &id, target(Os::Windows));
        let handle = session.clone();
        let worker = thread::spawn(move || {
            while !handle.cancelled() {
                thread::park_timeout(Duration::from_millis(5));
            }
            Ok(137)
        });
        slots.task = Some(Task {
            session: session.clone(),
            worker,
            retiring: false,
        });
        let mut runs = json!({});
        session.observe("Listening for Jobs");
        slots.collect(&mut runs);
        assert_eq!(runs[&id]["runnerState"], "idle");
        assert_eq!(runs[&id]["running"], true);
        runs[&id]["offlineRunner"] = json!(12);
        slots.collect(&mut runs);
        assert_eq!(runs[&id]["runnerState"], "unknown");
        assert!(runs[&id]["running"].is_null());
        session.observe("Running job: private-data");
        session.observe("Listening for Jobs");
        slots.collect(&mut runs);
        assert_eq!(runs[&id]["runnerState"], "busy");
        assert!(!runs.to_string().contains("private-data"));
        slots
            .sync(
                &json!({}),
                tempfile::tempdir().unwrap().path(),
                &[],
                &mut runs,
            )
            .unwrap();
        assert!(session.cancelled());
        let deadline = Instant::now() + Duration::from_secs(3);
        while slots.owns(&id) && Instant::now() < deadline {
            slots.collect(&mut runs);
            thread::yield_now();
        }
        assert_eq!(runs[&id]["exit"], 137);
        assert!(runs[&id]["runnerRetired"].is_null());
        assert!(runs[&id]["running"].is_null());
    }
}
