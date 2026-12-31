use super::*;
use serde::{Deserialize, Serialize};
use serde_json::Map;
use std::collections::BTreeMap;

/// Transient worker state rebuilt from heartbeats after a hub restart.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct NodeReport {
    /// Hub receipt time in Unix milliseconds.
    pub seen: Option<i64>,
    /// Ticket protocol version advertised by this worker.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_version: Option<u64>,
    /// Reported host operating system.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    /// Reported host CPU architecture.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    /// Whether the container engine is unavailable.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub engine_down: bool,
    /// Worker health diagnostic, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Remaining runtime reports and device-specific measurements.
    #[serde(flatten)]
    pub details: Map<String, Value>,
}

/// Provisioning state of a persistent volume on its owning device.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum VolumeStatus {
    /// Waiting for the worker to create the backing storage.
    Creating,
    /// The volume is provisioned for use.
    Ready,
    /// The record remains until the worker confirms removal.
    Deleting,
    /// The worker reported a provisioning or removal failure.
    Error,
}

/// Persistent storage owned by one node. Compute belongs to its users.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Volume {
    /// Volume UUID referenced by JobSpec.volume_id.
    pub id: VolumeId,
    /// ID of the only device that can mount this volume.
    pub device: String,
    /// User-facing volume label.
    pub name: String,
    /// Provisioning state reported by the owning worker.
    pub status: VolumeStatus,
    /// Disk space reserved in GiB.
    pub disk: u64,
    /// Latest diagnostic from the worker.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Volume {
    pub fn reconcile(&mut self, report: &Value) -> Result<bool> {
        use scheduler::distributed::{volume_step, VolumeStatus as State, VolumeTransition};
        let status = match self.status {
            VolumeStatus::Creating => State::Creating,
            VolumeStatus::Ready => State::Ready,
            VolumeStatus::Deleting => State::Deleting,
            VolumeStatus::Error => State::Error,
        };
        let removed = report["removed"] == true;
        let ready = report["ready"] == true;
        let error = report["error"].as_str().filter(|reason| !reason.is_empty());
        self.status = match volume_step(status, removed, error.is_some(), ready) {
            VolumeTransition::Remove => return Ok(false),
            VolumeTransition::KeepCreating => {
                self.error = None;
                VolumeStatus::Creating
            }
            VolumeTransition::KeepDeleting => {
                self.error = None;
                VolumeStatus::Deleting
            }
            VolumeTransition::KeepReady => {
                self.error = None;
                VolumeStatus::Ready
            }
            VolumeTransition::KeepError => {
                if let Some(reason) = error {
                    self.error = Some(reason.to_owned());
                }
                VolumeStatus::Error
            }
        };
        Ok(true)
    }
}

/// The in-memory transaction boundary. Live service credentials participate
/// in rollback but must never reach SQLite.
pub struct Snapshot {
    data: Value,
    jobs: Vec<Job>,
    nodes: BTreeMap<String, NodeReport>,
    volumes: Vec<Volume>,
    leases: Vec<ServiceLease>,
    persistent: Vec<Reservation>,
    endpoints: HashMap<String, Value>,
}
impl Fleet {
    pub fn rollback_snapshot(&self) -> Snapshot {
        Snapshot {
            data: self.data.clone(),
            jobs: self.jobs.clone(),
            nodes: self.nodes.clone(),
            volumes: self.volumes.clone(),
            leases: self.leases.clone(),
            persistent: self.persistent.clone(),
            endpoints: self.endpoints.clone(),
        }
    }
    pub fn restore_rollback(&mut self, s: Snapshot) {
        self.data = s.data;
        self.jobs = s.jobs;
        self.nodes = s.nodes;
        self.volumes = s.volumes;
        self.leases = s.leases;
        self.persistent = s.persistent;
        self.endpoints = s.endpoints;
    }
    pub(crate) fn durable_data(&self) -> Value {
        let mut data = self.data.clone();
        data["nodes"] = json!({});
        data["volumes"] = json!(self.volumes);
        if !self.persistent.is_empty() {
            data["persistent"] = json!(self.persistent);
        }
        if !self.leases.is_empty() {
            data["serviceLeases"] = json!(self.leases);
        }
        data
    }
    #[cfg(test)]
    pub(crate) fn set_seen(&mut self, id: &str, time: i64) {
        self.nodes.entry(id.to_owned()).or_default().seen = Some(time);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(status: VolumeStatus) -> Volume {
        Volume {
            id: VolumeId::new(),
            device: "pc".into(),
            name: "work".into(),
            status,
            disk: 5,
            error: None,
        }
    }

    #[test]
    fn volume_reconcile_preserves_state_on_empty_or_malformed_reports() -> Result<()> {
        for initial in [
            VolumeStatus::Creating,
            VolumeStatus::Ready,
            VolumeStatus::Deleting,
            VolumeStatus::Error,
        ] {
            for report in [
                Value::Null,
                json!({}),
                json!("invalid"),
                json!({"removed": "false", "ready": [], "error": true}),
                json!({"error": ""}),
            ] {
                let mut v = sample(initial);
                if initial == VolumeStatus::Error {
                    v.error = Some("prior failure".into());
                }
                assert!(v.reconcile(&report)?);
                assert_eq!(v.status, initial);
                if initial == VolumeStatus::Error {
                    assert_eq!(v.error.as_deref(), Some("prior failure"));
                } else {
                    assert!(v.error.is_none());
                }
            }
        }
        Ok(())
    }

    #[test]
    fn volume_reconcile_handles_recovery_deletion_and_stale_errors() -> Result<()> {
        let mut v = sample(VolumeStatus::Creating);
        // Spurious removed never drops a non-deleting volume.
        assert!(v.reconcile(&json!({"removed": true}))?);
        assert_eq!(v.status, VolumeStatus::Creating);

        assert!(v.reconcile(&json!({"error": "chown failed", "ready": true}))?);
        assert_eq!(v.status, VolumeStatus::Error);
        assert_eq!(v.error.as_deref(), Some("chown failed"));

        assert!(v.reconcile(&json!({"removed": true}))?);
        assert_eq!(v.status, VolumeStatus::Error);

        assert!(v.reconcile(&json!({"ready": true}))?);
        assert_eq!(v.status, VolumeStatus::Ready);
        assert!(v.error.is_none());

        assert!(v.reconcile(&json!({"removed": true}))?);
        assert_eq!(v.status, VolumeStatus::Ready);

        // Deletion clears any leftover error while waiting, fails to Error on error,
        // and removes only on confirmed removed: true.
        v.status = VolumeStatus::Deleting;
        v.error = Some("stale".into());
        assert!(v.reconcile(&Value::Null)?);
        assert_eq!(v.status, VolumeStatus::Deleting);
        assert!(v.error.is_none());

        assert!(v.reconcile(&json!({"error": "volume in use"}))?);
        assert_eq!(v.status, VolumeStatus::Error);
        assert_eq!(v.error.as_deref(), Some("volume in use"));

        v.status = VolumeStatus::Deleting;
        assert!(!v.reconcile(&json!({"removed": true}))?);
        Ok(())
    }
}
