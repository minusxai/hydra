mod docker;
mod host;
mod tart;
#[cfg(test)]
mod tests;

use self::{docker::DockerExecutor, host::ApprovedHostExecutor, tart::TartExecutor};
use super::*;
use std::borrow::Cow;

use crate::execution::Backend;

/// Assignment identity and local marker path for one executor invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Assignment {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) marker: PathBuf,
}

impl Assignment {
    pub(super) fn new(root: &Path, id: &str) -> Result<Self> {
        let name = tag("j", id)?;
        Ok(Self {
            id: id.to_owned(),
            marker: root.join(&name),
            name,
        })
    }

    pub(super) fn from_job(root: &Path, job: &Value) -> Result<Self> {
        Self::new(root, s(&job["id"]))
    }
}

/// Outcome of a reconcile or cancel attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReconcileStatus {
    /// Reconcile or cancel ran against an available backend.
    Active,
    /// Backend is temporarily unavailable; retry on a later poll without
    /// counting a job failure.
    Deferred,
}

/// Outcome of cleaning up a dropped assignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CleanupStatus {
    /// Backend resources and local marker are removed. Carries measured
    /// teardown milliseconds when the backend removed a live resource.
    Cleaned(Option<u64>),
    /// Backend is unavailable; keep run state and marker for a later retry.
    Deferred,
}

/// Shared worker dependencies borrowed during executor lifecycle calls.
pub(super) struct ExecContext<'a> {
    pub(super) cfg: &'a Value,
    pub(super) profiles: &'a Value,
    pub(super) runtime: &'a mut Runtime,
    pub(super) services: &'a mut Services,
    pub(super) metrics: &'a mut metrics::Metrics,
}

/// A backend owns the run until cleanup confirms its resources are gone.
pub(super) trait Executor {
    fn kind(&self) -> Backend;

    /// Admission check. Enforces backend boundaries (in particular, approved
    /// host execution rejects arbitrary shell, workflow step, and runner jobs).
    fn accepts(&self, job: &Value) -> bool {
        let kind = Kind::of(job);
        // A GitHub-assigned command must never enter the general shell or profile executor.
        if kind == Kind::Runner {
            return self.kind() == Backend::Container
                && (job["os"].is_null() || job["os"] == "linux");
        }
        Backend::route(kind, job["os"] == "macos") == self.kind()
    }

    /// Whether the backend can currently reconcile assignments and clean up.
    fn available(&self) -> bool {
        true
    }

    /// Whether this backend currently tracks an assignment by id.
    fn owns(&self, id: &str) -> bool;

    /// Probe backend health / recovery state and contribute status to `report`.
    fn recover(&mut self, cfg: &Value, report: &mut Value) {
        let _ = (cfg, report);
    }

    /// Collect asynchronous progress into `runs` before reporting to the hub.
    fn collect(&mut self, runs: &mut Value) {
        let _ = runs;
    }

    /// Reconcile a non-cancelling active assignment (start, observe, or
    /// surface recovery interruption from an existing marker).
    fn reconcile(
        &mut self,
        ctx: &mut ExecContext<'_>,
        assignment: &Assignment,
        job: &Value,
        run: &mut Value,
    ) -> Result<ReconcileStatus>;

    /// Request cancellation for an active assignment.
    fn cancel(
        &mut self,
        ctx: &mut ExecContext<'_>,
        assignment: &Assignment,
        job: &Value,
        run: &mut Value,
    ) -> Result<ReconcileStatus> {
        self.reconcile(ctx, assignment, &cancelling_job(job), run)
    }

    /// Clean up backend resources and marker for an assignment no longer in the
    /// hub's active list.
    fn cleanup(&mut self, ctx: &mut ExecContext<'_>, assignment: &Assignment) -> CleanupStatus;

    /// Best-effort backend teardown on the third consecutive reconcile failure.
    fn remove_failed(&mut self, cfg: &Value, assignment: &Assignment) -> bool {
        let _ = (cfg, assignment);
        false
    }
}

/// Ensure a job payload carries `status = "cancelling"` without cloning when it already does.
pub(super) fn cancelling_job<'a>(job: &'a Value) -> Cow<'a, Value> {
    if job["status"] == "cancelling" {
        Cow::Borrowed(job)
    } else {
        let mut copy = job.clone();
        copy["status"] = json!("cancelling");
        Cow::Owned(copy)
    }
}

fn terminal(run: &Value) -> bool {
    ["incompatible", "error", "exit"]
        .iter()
        .any(|k| !run[*k].is_null())
}

/// Route a hub job to its executor using the verified scheduler decision kernel.
/// Never routes unapproved shell, workflow step, or runner jobs to the host.
pub(super) fn route_job(job: &Value, run: &Value) -> Option<Backend> {
    let os = serde_json::from_value(job["os"].clone()).ok();
    let target = Backend::for_job(Kind::of(job), os);
    scheduler::worker::should_reconcile(target == Backend::ApprovedHost, terminal(run))
        .then_some(target)
}

/// Reconcile or cancel one assignment through `exec` and apply the verified
/// 3-strike reconcile failure latch when the backend itself is healthy.
pub(super) fn reconcile_with_latch(
    exec: &mut dyn Executor,
    ctx: &mut ExecContext<'_>,
    assignment: &Assignment,
    job: &Value,
    run: &mut Value,
) -> ReconcileStatus {
    let outcome = if job["status"] == "cancelling" {
        exec.cancel(ctx, assignment, job, run)
    } else {
        exec.reconcile(ctx, assignment, job, run)
    };
    match outcome {
        Ok(ReconcileStatus::Active) => {
            if let Some(obj) = run.as_object_mut() {
                obj.remove("failures");
            }
            ReconcileStatus::Active
        }
        Ok(ReconcileStatus::Deferred) => ReconcileStatus::Deferred,
        Err(e) => {
            if !exec.available() {
                return ReconcileStatus::Deferred;
            }
            if run.is_null() {
                *run = json!({});
            }
            let prev = run["failures"]
                .as_u64()
                .unwrap_or_default()
                .min(u32::MAX as u64) as u32;
            // Even a healthy engine may fail to remove a container.
            let removed = prev.saturating_add(1) >= 3 && exec.remove_failed(ctx.cfg, assignment);
            let (next, set_error) = scheduler::worker::reconcile_failure_step(prev, removed);
            run["failures"] = json!(next);
            if set_error {
                run["error"] = json!(format!("Could not run assignment: {e:#}"));
            }
            ReconcileStatus::Active
        }
    }
}

/// Owns the concrete executors and coordinates dispatch, recovery, cancellation,
/// and cleanup for the worker loop.
pub(super) struct Executors {
    docker: DockerExecutor,
    tart: TartExecutor,
    host: ApprovedHostExecutor,
    listener: listener::Slot,
}

impl Executors {
    pub(super) fn new() -> Self {
        Self {
            docker: DockerExecutor::new(),
            tart: TartExecutor::new(),
            host: ApprovedHostExecutor::default(),
            listener: listener::Slot::default(),
        }
    }

    pub(super) fn docker_up(&self) -> bool {
        self.docker.available()
    }

    pub(super) fn docker_error(&self) -> Option<&str> {
        self.docker.error()
    }

    pub(super) fn mark_docker_lost(&mut self, cfg: &Value) -> bool {
        self.docker.mark_lost(cfg)
    }

    pub(super) fn recover(&mut self, cfg: &Value, report: &mut Value) {
        self.docker.recover(cfg, report);
        self.tart.recover(cfg, report);
        self.host.recover(cfg, report);
    }

    pub(super) fn collect(&mut self, runs: &mut Value) {
        self.docker.collect(runs);
        self.tart.collect(runs);
        self.host.collect(runs);
        self.listener.collect(runs);
    }

    // Consume observations before posting, even when the response is lost.
    // Only asynchronous executors can supply new evidence without a reconcile.
    pub(super) fn observations(&self, runs: &mut Value, runtime: &Runtime) -> Value {
        let mut snapshot = runs.clone();
        for (id, run) in snapshot.as_object_mut().into_iter().flatten() {
            let live = match self.owner_of(id) {
                Some(Backend::Guest) => runtime.tart_running(id),
                Some(backend) => self.get(backend).available() && run["running"] == true,
                None => self.listener.owns(id) && run["running"] == true,
            };
            set_running(run, live && !terminal(run));
            set_running(&mut runs[id], false);
        }
        snapshot
    }

    /// True if any terminal run belongs to a backend that can act on it now.
    /// Container state left behind while Docker is down waits until Docker is back.
    pub(super) fn has_actionable_terminal(&self, runs: &Value) -> bool {
        runs.as_object().is_some_and(|runs| {
            runs.iter().any(|(id, r)| {
                let actionable = self
                    .owner_of(id)
                    .is_none_or(|kind| self.get(kind).available());
                actionable && ["exit", "error"].iter().any(|k| !r[*k].is_null())
            })
        })
    }

    /// Propagate active job set for cancellation, then clean up assignments
    /// removed from the hub's active list.
    pub(super) fn sync_and_cleanup(
        &mut self,
        root: &Path,
        ctx: &mut ExecContext<'_>,
        jobs: &[Value],
        runs: &mut Value,
        cleaned: &mut Value,
    ) -> Result<()> {
        if let Err(error) = self.docker.recover_stopped(ctx.cfg, root, jobs) {
            eprintln!("Retrying stopped container cleanup: {error:#}");
        }
        self.listener.sync(ctx.cfg, root, jobs, runs)?;
        let old: Vec<String> = runs
            .as_object()
            .into_iter()
            .flat_map(|m| m.keys())
            .filter(|id| !jobs.iter().any(|j| j["id"] == id.as_str()))
            .cloned()
            .collect();
        for id in old {
            if self.listener.claimed(&id) {
                continue;
            }
            let assignment = Assignment::new(root, &id)?;
            let status = match self.owner_of(&id) {
                Some(kind) => self.get_mut(kind).cleanup(ctx, &assignment),
                None => {
                    let _ = fs::remove_file(&assignment.marker);
                    CleanupStatus::Cleaned(None)
                }
            };
            match status {
                CleanupStatus::Deferred => continue,
                CleanupStatus::Cleaned(ms) => {
                    if let Some(ms) = ms {
                        cleaned[&id] = json!(ms);
                    }
                    if let Some(map) = runs.as_object_mut() {
                        map.remove(&id);
                    }
                }
            }
        }
        Ok(())
    }

    /// Route each hub job to its executor and reconcile or cancel it.
    pub(super) fn dispatch_and_reconcile(
        &mut self,
        root: &Path,
        ctx: &mut ExecContext<'_>,
        jobs: &[Value],
        runs: &mut Value,
    ) -> Result<()> {
        for job in jobs {
            let assignment = Assignment::from_job(root, job)?;
            if terminal(&runs[&assignment.id]) && !runs[&assignment.id]["runnerState"].is_null() {
                continue;
            }
            let Some(kind) = route_job(job, &runs[&assignment.id]) else {
                continue;
            };
            if self.listener.claimed(&assignment.id) && !self.listener.owns(&assignment.id) {
                // A previous worker left this ticket for serialized teardown.
                continue;
            }
            let dedicated = Kind::of(job) == Kind::Runner && !self.docker.accepts(job);
            if self.listener.owns(&assignment.id)
                || (dedicated && self.owner_of(&assignment.id).is_none())
            {
                let run = &mut runs[&assignment.id];
                if !terminal(run) {
                    if run.is_null() {
                        *run = json!({});
                    }
                    if self
                        .listener
                        .reconcile(ctx.cfg, job, &assignment.marker, run)
                        .is_err()
                    {
                        run["log"] = json!("Waiting for verified runner ownership and cleanup");
                        if !assignment.marker.try_exists().unwrap_or(true) {
                            run["error"] = json!("Runner unavailable on this worker");
                        }
                    }
                }
                continue;
            }
            let owner = self.owner_of(&assignment.id).unwrap_or(kind);
            let stop;
            let job = if !self.get(owner).accepts(job) {
                // Use only the local owner's cancellation path, never command
                // fields supplied by a conflicting offer.
                stop = match owner {
                    Backend::Container => json!({"id":assignment.id,"status":"cancelling"}),
                    Backend::Guest => {
                        json!({"id":assignment.id,"os":"macos","status":"cancelling"})
                    }
                    Backend::ApprovedHost => {
                        self.host.request_stop(&assignment.id);
                        continue;
                    }
                };
                &stop
            } else {
                job
            };
            // A local enrollment can still be waiting on GitHub during a
            // Docker outage. Deliver its stop signal before deferring I/O.
            let executor = self.get(owner);
            let stopping = job["status"] == "cancelling" && executor.owns(&assignment.id);
            if !executor.available() && !stopping {
                continue;
            }
            reconcile_with_latch(
                self.get_mut(owner),
                ctx,
                &assignment,
                job,
                &mut runs[&assignment.id],
            );
        }
        Ok(())
    }

    fn owner_of(&self, id: &str) -> Option<Backend> {
        [
            &self.docker as &dyn Executor,
            &self.tart as &dyn Executor,
            &self.host as &dyn Executor,
        ]
        .into_iter()
        .find(|e| e.owns(id))
        .map(Executor::kind)
    }

    fn get(&self, kind: Backend) -> &dyn Executor {
        match kind {
            Backend::Container => &self.docker,
            Backend::Guest => &self.tart,
            Backend::ApprovedHost => &self.host,
        }
    }

    fn get_mut(&mut self, kind: Backend) -> &mut dyn Executor {
        match kind {
            Backend::Container => &mut self.docker,
            Backend::Guest => &mut self.tart,
            Backend::ApprovedHost => &mut self.host,
        }
    }
}
