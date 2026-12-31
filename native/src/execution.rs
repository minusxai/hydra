use crate::util::{new_id, now_ms};
use scheduler::distributed::{observe_execution, Observation};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Execution target shared by placement and worker routing.
/// Concrete programs and recovery handles stay on the worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Backend {
    /// Run in a Linux container.
    Container,
    /// Run inside a managed macOS guest.
    Guest,
    /// Invoke an approved profile, repository lane or native Windows runner on the worker.
    ApprovedHost,
}

impl Backend {
    pub(crate) fn route(kind: crate::job::Kind, macos: bool) -> Self {
        use scheduler::worker::{dispatch_target, DispatchTarget};
        match dispatch_target(kind.on_host(), macos) {
            DispatchTarget::Host => Self::ApprovedHost,
            DispatchTarget::Guest => Self::Guest,
            DispatchTarget::Container => Self::Container,
        }
    }

    pub(crate) fn for_job(kind: crate::job::Kind, os: Option<crate::job::Os>) -> Self {
        if kind == crate::job::Kind::Runner && os == Some(crate::job::Os::Windows) {
            return Self::ApprovedHost;
        }
        Self::route(kind, os == Some(crate::job::Os::Macos))
    }
}

/// A response lost after commit causes a refresh on the next heartbeat.
/// The delivery ID stays fixed while each accepted progress report advances
/// the revision. A new placement receives a fresh delivery ID.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Ticket {
    /// Unique delivery ID. A new placement gets a fresh ID.
    pub id: String,
    /// Report version expected by the hub, starting at zero.
    pub revision: u64,
}

/// Delivery evidence for a single placement on a ticket-aware worker.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Execution {
    /// Identity and revision the worker must echo.
    pub ticket: Ticket,
    /// Unix milliseconds when the hub first issued the ticket.
    pub offered_at: i64,
    /// Unix milliseconds of the last accepted report, if any.
    pub observed_at: Option<i64>,
    /// A matching terminal report closed this execution.
    pub finished: bool,
    /// Live evidence from the current report. Never restored from storage.
    #[serde(skip)]
    pub running: bool,
}

impl Execution {
    pub fn offer() -> Self {
        Self {
            ticket: Ticket {
                id: new_id(),
                revision: 0,
            },
            offered_at: now_ms(),
            observed_at: None,
            finished: false,
            running: false,
        }
    }

    pub fn observe(&mut self, ack: &Value, finished: bool) -> bool {
        if ack["id"].as_str() != Some(self.ticket.id.as_str()) {
            return false;
        }
        let Some(revision) = ack["revision"].as_u64() else {
            return false;
        };
        match observe_execution(self.ticket.revision, revision, !self.finished, finished) {
            Observation::Ignore => return false,
            Observation::Advance(next) => self.ticket.revision = next,
            Observation::Finish => self.finished = true,
        }
        self.observed_at = Some(now_ms());
        true
    }
}
