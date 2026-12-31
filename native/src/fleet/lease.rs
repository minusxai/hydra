use crate::job::ServiceSpec;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Durable reservation for a workflow service. Live endpoints stay in memory.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct ServiceLease {
    /// Stable reservation ID issued by the hub.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) id: String,
    /// Worker hosting this service.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) device: String,
    /// Name by which jobs refer to the service.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) alias: String,
    /// ID of the workflow run that owns this lease.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) workflow: String,
    /// Service configuration used to launch the dependency.
    #[serde(skip_serializing_if = "ServiceSpec::is_empty")]
    pub(super) spec: ServiceSpec,
    /// IDs of jobs still holding the reservation.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) consumers: Vec<String>,
    /// Reservation time in Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) created: Option<i64>,
    /// Durable protocol phase. Endpoint credentials are refreshed independently.
    #[serde(skip_serializing_if = "LeasePhase::is_reserved")]
    pub(super) phase: LeasePhase,
    /// Additional lease fields retained across checkpoint writes.
    #[serde(flatten)]
    pub(super) other: Map<String, Value>,
}

/// Teardown depends on whether the worker could have seen the request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum LeasePhase {
    /// Capacity reserved. Withdrawal can still release it immediately.
    #[default]
    Reserved,
    /// At least one offer committed. Absence must be confirmed before release.
    Offered,
    /// A working endpoint was seen. Losing it interrupts dependent jobs.
    Confirmed,
    /// No further offers. Awaiting confirmation that cleanup finished.
    Stopping,
}

impl LeasePhase {
    fn is_reserved(&self) -> bool {
        *self == Self::Reserved
    }

    pub(super) fn record_offer(&mut self) {
        if self.is_reserved() {
            *self = Self::Offered;
        }
    }

    // Return whether the caller must keep this reservation.
    pub(super) fn stop(&mut self) -> bool {
        let offered = !self.is_reserved();
        *self = Self::Stopping;
        scheduler::distributed::retain_lease_on_release(true, offered)
    }
}

/// Upgrade old checkpoints on input only. Never re-emit independent state flags.
pub(super) fn restore(mut rows: Value) -> anyhow::Result<Vec<ServiceLease>> {
    use anyhow::ensure;
    for row in rows.as_array_mut().into_iter().flatten() {
        let Some(fields) = row.as_object_mut() else {
            continue;
        };
        let mut flag = |name| {
            fields
                .shift_remove(name)
                .map(serde_json::from_value::<bool>)
                .transpose()
        };
        let offered = flag("offered")?;
        let ready = flag("ready")?;
        let stopping = flag("stopping")?;
        if offered.is_some() || ready.is_some() || stopping.is_some() {
            ensure!(!fields.contains_key("phase"), "Mixed service lease formats");
            let phase = if stopping == Some(true) {
                LeasePhase::Stopping
            } else if ready == Some(true) {
                LeasePhase::Confirmed
            } else if offered == Some(true) {
                LeasePhase::Offered
            } else {
                LeasePhase::Reserved
            };
            fields.insert("phase".into(), serde_json::to_value(phase)?);
        }
    }
    Ok(serde_json::from_value(rows)?)
}

#[test]
fn lease_checkpoints_preserve_partial_rows_and_extensions() {
    use serde_json::json;
    for row in [
        json!({"id":"lease","alias":"model","device":"pc","spec":{"image":"native://example"}}),
        json!({"id":"lease","alias":"model","device":"pc","workflow":"flow",
            "consumers":["j1","j2"],"created":123,"phase":"stopping",
            "spec":{"requires":{"gpuMemory":8}},"futureField":{"tier":"local"}}),
    ] {
        let lease: ServiceLease = serde_json::from_value(row.clone()).unwrap();
        assert_eq!(serde_json::to_value(lease).unwrap(), row);
    }
}

#[test]
fn old_flags_import_once_without_downgrading_an_acknowledged_lease() -> anyhow::Result<()> {
    use serde_json::json;
    let old = json!([{},{"offered":true},{"offered":true,"ready":true},{"stopping":true,"offered":true,"ready":true}]);
    let leases = restore(old)?;
    let stored = serde_json::to_value(&leases)?;
    assert_eq!(
        stored,
        json!([{},{"phase":"offered"},{"phase":"confirmed"},{"phase":"stopping"}])
    );
    assert_eq!(serde_json::to_value(restore(stored.clone())?)?, stored);
    assert!(restore(json!([{"phase":"confirmed","offered":false}])).is_err());
    assert!(restore(json!([{"offered":"unknown"}])).is_err());
    Ok(())
}

#[test]
fn only_unoffered_leases_can_be_released_immediately() {
    use LeasePhase::*;
    for mut phase in [Reserved, Offered, Confirmed, Stopping] {
        let held = phase != Reserved;
        assert_eq!(phase.stop(), held);
        assert_eq!(phase, Stopping);
        phase.record_offer();
        assert_eq!(phase, Stopping);
    }
    let mut phase = Confirmed;
    phase.record_offer();
    assert_eq!(phase, Confirmed);
}
