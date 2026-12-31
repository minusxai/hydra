// Disposable macOS Tart VM executor: delegates guest lifecycle, startup
// recovery and cancellation to `Runtime::tart`.
use super::*;

pub(super) struct TartExecutor {
    active: HashSet<String>,
}

impl TartExecutor {
    pub(super) fn new() -> Self {
        Self {
            active: HashSet::new(),
        }
    }
}

impl Executor for TartExecutor {
    fn kind(&self) -> Backend {
        Backend::Guest
    }

    fn owns(&self, id: &str) -> bool {
        self.active.contains(id)
    }

    fn reconcile(
        &mut self,
        ctx: &mut ExecContext<'_>,
        assignment: &Assignment,
        job: &Value,
        run: &mut Value,
    ) -> Result<ReconcileStatus> {
        ensure!(self.accepts(job), "Tart executor rejected non-macOS job");
        self.active.insert(assignment.id.clone());
        if run.is_null() {
            *run = json!({});
        }
        ctx.runtime.tart(job, run, &assignment.marker)?;
        Ok(ReconcileStatus::Active)
    }

    fn cleanup(&mut self, ctx: &mut ExecContext<'_>, assignment: &Assignment) -> CleanupStatus {
        self.active.remove(&assignment.id);
        // Signal cancellation to any live Tart task without disturbing model leases.
        let mut discarded = json!({});
        let _ = ctx.runtime.tart(
            &json!({"id": assignment.id, "status": "cancelling"}),
            &mut discarded,
            &assignment.marker,
        );
        let _ = fs::remove_file(&assignment.marker);
        CleanupStatus::Cleaned(None)
    }
}
