// Docker container executor: platform/engine recovery, container reconcile,
// cancellation, CPU-limit updates, and deferred cleanup when the engine drops.
mod enroll;

use super::*;

pub(super) struct DockerExecutor {
    reachable: bool,
    linux: Value,
    /// Why no new container can start now. Other work carries on meanwhile.
    linux_error: Option<String>,
    last_platform: i64,
    recovered: bool,
    /// Assignments that may have a container, which must go before they are forgotten.
    containers: HashSet<String>,
    limits: HashMap<String, f64>,
    enrollments: enroll::Enrollments,
}

impl DockerExecutor {
    pub(super) fn new() -> Self {
        Self {
            reachable: true,
            linux: Value::Null,
            linux_error: None,
            last_platform: 0,
            recovered: false,
            containers: HashSet::new(),
            limits: HashMap::new(),
            enrollments: enroll::Enrollments::default(),
        }
    }

    // A crash after the hub commits a result but before local cleanup leaves
    // no in-memory run to reconcile. A stopped container still pins its volume.
    // Wait for the hub's assignment list and require proof of local ownership.
    pub(super) fn recover_stopped(
        &mut self,
        cfg: &Value,
        root: &Path,
        jobs: &[Value],
    ) -> Result<()> {
        if self.recovered || !self.reachable {
            return Ok(());
        }
        let stopped = docker(
            cfg,
            &[
                "ps",
                "-a",
                "--no-trunc",
                "--filter",
                "label=hydra=job",
                "--filter",
                "status=created",
                "--filter",
                "status=exited",
                "--filter",
                "status=dead",
                "--format",
                "{{.ID}} {{.Names}}",
            ],
        )
        .inspect_err(|_| {
            self.mark_lost(cfg);
        })?;
        let mut failures = 0;
        for row in stopped.lines() {
            let Some((container, id)) = row.split_once(" hydra-j-") else {
                continue;
            };
            if !valid(id)
                || container.len() != 64
                || !container.bytes().all(|b| b.is_ascii_hexdigit())
                || jobs.iter().any(|j| j["id"] == id)
                || self.owns(id)
            {
                continue;
            }
            let assignment = Assignment::new(root, id)?;
            let marker = assignment.marker;
            if !marker
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= BUSY_RUNNER.len() as u64)
                || !fs::read(&marker)
                    .is_ok_and(|contents| contents == ASSIGNED || contents == BUSY_RUNNER)
            {
                continue;
            }
            // Match the immutable container ID, never force-stop a running job.
            if let Err(error) = docker(cfg, &["rm", container]) {
                if !containers::absent(cfg, &assignment.name) {
                    if self.mark_lost(cfg) {
                        return Err(error);
                    }
                    // One stuck container must not pin unrelated volumes.
                    failures += 1;
                    continue;
                }
            }
            let _ = fs::remove_file(marker);
        }
        ensure!(
            failures == 0,
            "Could not remove {failures} stopped containers"
        );
        self.recovered = true;
        Ok(())
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.linux_error.as_deref()
    }

    pub(super) fn mark_lost(&mut self, cfg: &Value) -> bool {
        // Check immediately so the rest of the poll can defer Docker work.
        self.reachable = match containers::probe(cfg) {
            Ok(_) => true,
            Err(e) => {
                self.linux_error = Some(containers::unavailable(&e));
                false
            }
        };
        !self.reachable
    }
}

impl Executor for DockerExecutor {
    fn kind(&self) -> Backend {
        Backend::Container
    }

    fn available(&self) -> bool {
        self.reachable
    }

    fn owns(&self, id: &str) -> bool {
        self.containers.contains(id) || self.enrollments.contains(id)
    }

    fn collect(&mut self, runs: &mut Value) {
        self.enrollments.collect(runs);
    }

    fn recover(&mut self, cfg: &Value, report: &mut Value) {
        if scheduler::worker::platform_probe_due(
            now().max(0) as u64,
            self.last_platform.max(0) as u64,
            self.linux_error.is_some(),
        ) {
            let cpu = containers::probe(cfg);
            self.reachable = cpu.is_ok();
            match cpu.and_then(|cpu| containers::platform(cfg, &cpu)) {
                Ok(value) => {
                    self.linux = value;
                    self.linux_error = None;
                }
                Err(e) => self.linux_error = Some(containers::unavailable(&e)),
            }
            self.last_platform = now();
        }
        if let Some(why) = &self.linux_error {
            report["linuxError"] = json!(why);
        }
        if !self.reachable {
            report["engineDown"] = json!(true);
        }
        if !self.linux.is_null() {
            report["linux"] = self.linux.clone();
        }
    }

    fn reconcile(
        &mut self,
        ctx: &mut ExecContext<'_>,
        assignment: &Assignment,
        job: &Value,
        run: &mut Value,
    ) -> Result<ReconcileStatus> {
        ensure!(
            self.accepts(job),
            "Docker executor rejected non-container job"
        );
        if job["status"] == "cancelling" {
            self.enrollments.cancel(&assignment.id);
        }
        if !self.available() {
            return Ok(ReconcileStatus::Deferred);
        }
        self.containers.insert(assignment.id.clone());
        if run.is_null() {
            *run = json!({});
        }
        if self.enrollments.contains(&assignment.id) {
            return Ok(
                if !self.enrollments.reconcile(ctx.cfg, assignment, run) && self.mark_lost(ctx.cfg)
                {
                    ReconcileStatus::Deferred
                } else {
                    ReconcileStatus::Active
                },
            );
        }
        let outcome = containers::reconcile(
            ctx.cfg,
            job,
            &assignment.name,
            &assignment.marker,
            run,
            ctx.runtime,
            ctx.services,
            ctx.metrics,
            &mut self.limits,
        );
        match outcome {
            Ok(containers::ReconcileStep::Done) => Ok(ReconcileStatus::Active),
            Ok(containers::ReconcileStep::EnrollListener) => {
                self.enrollments.start(ctx, job, assignment, run)?;
                Ok(ReconcileStatus::Active)
            }
            Err(e) => {
                if self.mark_lost(ctx.cfg) {
                    Ok(ReconcileStatus::Deferred)
                } else {
                    Err(e)
                }
            }
        }
    }

    fn cleanup(&mut self, ctx: &mut ExecContext<'_>, assignment: &Assignment) -> CleanupStatus {
        if !self.enrollments.ready_for_cleanup(&assignment.id) {
            return CleanupStatus::Deferred;
        }
        let mut cleaned_ms = None;
        if self.containers.contains(&assignment.id) {
            if !self.available() {
                return CleanupStatus::Deferred;
            }
            let started = Instant::now();
            match docker(ctx.cfg, &["rm", "-f", &assignment.name]) {
                Ok(out) if out == assignment.name => cleaned_ms = Some(elapsed(started)),
                Ok(_) => {}
                // Older engines call removing a missing container a failure.
                Err(_) if containers::absent(ctx.cfg, &assignment.name) => {}
                Err(e) => {
                    eprintln!("Retrying removal of {}: {e:#}", assignment.name);
                    self.mark_lost(ctx.cfg);
                    return CleanupStatus::Deferred;
                }
            }
            self.containers.remove(&assignment.id);
        }
        self.enrollments.forget(&assignment.id);
        let _ = fs::remove_file(&assignment.marker);
        self.limits.remove(&assignment.name);
        CleanupStatus::Cleaned(cleaned_ms)
    }

    fn remove_failed(&mut self, cfg: &Value, assignment: &Assignment) -> bool {
        !self.enrollments.contains(&assignment.id)
            && self.containers.contains(&assignment.id)
            && (docker(cfg, &["rm", "-f", &assignment.name]).is_ok()
                || containers::absent(cfg, &assignment.name))
    }
}
