// The host only accepts profiles and approved repository lanes.
use super::*;

pub(super) type ApprovedHostExecutor = super::super::host::Host;

impl Executor for ApprovedHostExecutor {
    fn kind(&self) -> Backend {
        Backend::ApprovedHost
    }

    fn owns(&self, id: &str) -> bool {
        Self::owns(self, id)
    }

    fn collect(&mut self, runs: &mut Value) {
        Self::collect(self, runs);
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
            "Unapproved host job kind {:?}",
            Kind::of(job)
        );
        self.dispatch(ctx.cfg, job, ctx.profiles, &assignment.marker, run);
        Ok(ReconcileStatus::Active)
    }

    fn cleanup(&mut self, _ctx: &mut ExecContext<'_>, assignment: &Assignment) -> CleanupStatus {
        self.forget(&assignment.id);
        let _ = fs::remove_file(&assignment.marker);
        CleanupStatus::Cleaned(None)
    }
}
