// Only the enrollment thread can create the container or deliver a credential.
// Reconciliation may inspect it after a successful handoff, or remove it after
// a failed handoff. Never do either while the thread is still running.
use super::*;

const ENROLL_ERROR: &str =
    "Runner enrollment failed. Check the runner image, broker connectivity and repository permissions.";

enum State {
    Starting {
        session: listener::Session,
        worker: thread::JoinHandle<Result<()>>,
        started: Instant,
    },
    Removing {
        cancelled: bool,
    },
}

#[derive(Default)]
pub(super) struct Enrollments(HashMap<String, State>);

impl Drop for Enrollments {
    fn drop(&mut self) {
        for state in self.0.values() {
            if let State::Starting { session, .. } = state {
                session.stop();
            }
        }
    }
}

impl Enrollments {
    pub(super) fn contains(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    pub(super) fn cancel(&mut self, id: &str) {
        match self.0.get_mut(id) {
            Some(State::Starting { session, .. }) => session.stop(),
            Some(State::Removing { cancelled }) => *cancelled = true,
            None => {}
        }
    }

    pub(super) fn start(
        &mut self,
        ctx: &ExecContext<'_>,
        job: &Value,
        assignment: &Assignment,
        run: &mut Value,
    ) -> Result<()> {
        claim(&assignment.marker)?;
        let started = Instant::now();
        run["runnerState"] = json!("unknown");
        match listener::enroll(ctx.cfg, job, &assignment.name, ctx.services) {
            Ok((session, worker)) => {
                run["log"] = json!("Preparing GitHub runner");
                self.0.insert(
                    assignment.id.clone(),
                    State::Starting {
                        session,
                        worker,
                        started,
                    },
                );
            }
            // No thread started and no container was created.
            Err(_) => run["error"] = json!(ENROLL_ERROR),
        }
        Ok(())
    }

    pub(super) fn collect(&mut self, runs: &mut Value) {
        let finished: Vec<_> = self
            .0
            .iter()
            .filter(
                |(_, state)| matches!(state, State::Starting {worker, ..} if worker.is_finished()),
            )
            .map(|(id, _)| id.clone())
            .collect();
        for id in finished {
            let Some(State::Starting {
                session,
                worker,
                started,
            }) = self.0.remove(&id)
            else {
                unreachable!()
            };
            let run = &mut runs[&id];
            stamp(run, "createMs", started);
            let cancelled = session.cancelled();
            if !matches!(worker.join(), Ok(Ok(()))) || cancelled {
                run["log"] = json!("Waiting for runner container cleanup");
                self.0.insert(id, State::Removing { cancelled });
            }
        }
    }

    // Return false while Docker cannot confirm removal. The service manager
    // sweeps the labelled bridge once the assignment leaves the active set.
    pub(super) fn reconcile(
        &mut self,
        cfg: &Value,
        assignment: &Assignment,
        run: &mut Value,
    ) -> bool {
        set_running(run, false);
        let Some(State::Removing { cancelled }) = self.0.get(&assignment.id) else {
            return true;
        };
        if docker(cfg, &["rm", "-f", &assignment.name]).is_err()
            && !containers::absent(cfg, &assignment.name)
        {
            return false;
        }
        if *cancelled {
            run["exit"] = json!(137);
        } else {
            run["error"] = json!(ENROLL_ERROR);
        }
        self.0.remove(&assignment.id);
        true
    }

    pub(super) fn ready_for_cleanup(&self, id: &str) -> bool {
        if let Some(State::Starting { session, .. }) = self.0.get(id) {
            session.stop();
            return false;
        }
        true
    }

    pub(super) fn forget(&mut self, id: &str) {
        self.0.remove(id);
    }
}
