use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Strategy the scheduler used when choosing a local worker for this attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AllocationMode {
    /// Only one eligible worker could run the job.
    Only,
    /// Multiple workers were eligible, with no prior history for this workload.
    Policy,
    /// Multiple workers had history and the scheduler probed a less-sampled worker.
    Explore,
    /// Multiple workers had history and the scheduler picked the lowest estimate.
    Estimate,
}

/// Scheduling evidence recorded when the hub picks a local worker.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Allocation {
    /// Strategy used to pick among eligible workers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<AllocationMode>,
    /// Deterministic draw derived from the request identity for exploration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draw: Option<u32>,
    /// Workload fingerprint keyed to the chosen worker and execution platform.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Candidate worker evaluations considered for this placement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<AllocationOption>>,
    /// Additional allocation fields preserved across checkpoint writes.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

impl Allocation {
    /// Candidate evaluations recorded for this placement, if any.
    pub fn options(&self) -> &[AllocationOption] {
        self.options.as_deref().unwrap_or(&[])
    }
}

/// One candidate worker evaluation recorded inside an [`Allocation`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AllocationOption {
    /// Candidate device ID.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub device: String,
    /// Historical observations recorded for this workload on this device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub samples: Option<u64>,
    /// Estimated execution time in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<u32>,
    /// Estimated queue-to-offer wait in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait: Option<u32>,
    /// Recent infrastructure failure percentage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failures: Option<u32>,
    /// Current CPU pressure percentage on this device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pressure: Option<u32>,
    /// Cache warmth discount percentage applied to the estimate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<u32>,
    /// Estimated completion time in milliseconds, or cold-start candidate ordinal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<u32>,
    /// Exploration tie-break rank when probing less-sampled workers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank: Option<u32>,
    /// Additional option fields preserved across checkpoint writes.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn full_allocation_preserves_wire_json_and_field_order() {
        let allocation = Allocation {
            mode: Some(AllocationMode::Estimate),
            draw: Some(1_803_989_619),
            profile: Some(
                "bdcf225d230c0e4edf18f12f21deae54334862832360b7a9e9d3eb935a1127bc".into(),
            ),
            options: Some(vec![AllocationOption {
                device: "pc".into(),
                samples: Some(1),
                runtime: Some(12_000),
                wait: Some(100),
                failures: Some(5),
                pressure: Some(0),
                cache: Some(0),
                cost: Some(12_700),
                rank: Some(0),
                other: Map::new(),
            }]),
            other: Map::new(),
        };
        let expected = concat!(
            r#"{"mode":"estimate","draw":1803989619,"profile":"bdcf225d230c0e4edf18f12f21deae54334862832360b7a9e9d3eb935a1127bc","#,
            r#""options":[{"device":"pc","samples":1,"runtime":12000,"wait":100,"failures":5,"pressure":0,"cache":0,"cost":12700,"rank":0}]}"#
        );
        let wire = serde_json::to_string(&allocation).unwrap();
        assert_eq!(wire, expected);
        let roundtrip: Allocation = serde_json::from_str(&wire).unwrap();
        assert_eq!(roundtrip, allocation);
        assert_eq!(roundtrip.options().len(), 1);
    }

    #[test]
    fn partial_rows_all_modes_and_extensions_roundtrip_unchanged() {
        for (mode, label) in [
            (AllocationMode::Only, "only"),
            (AllocationMode::Policy, "policy"),
            (AllocationMode::Explore, "explore"),
            (AllocationMode::Estimate, "estimate"),
        ] {
            let row = json!({"mode": label});
            let parsed: Allocation = serde_json::from_value(row.clone()).unwrap();
            assert_eq!(parsed.mode, Some(mode));
            assert_eq!(serde_json::to_value(&parsed).unwrap(), row);
        }

        for row in [
            json!({"mode":"only","draw":9,"profile":"p","options":[{"device":"pc","rank":0,"cost":0}]}),
            json!({"profile":"lane"}),
            json!({"mode":"estimate","profile":"q","options":[{"device":"a"},{"device":"a"}]}),
            json!({"mode":"estimate","options":[{"device":"host","samples":4,"cost":2500}]}),
            json!({"mode":"policy","options":[]}),
            json!({"mode":"explore","draw":7,"profile":"p","futureTop":{"v":1},"options":[{"device":"a","cost":10,"futureOpt":true}]}),
        ] {
            let parsed: Allocation = serde_json::from_value(row.clone()).unwrap();
            assert_eq!(serde_json::to_value(&parsed).unwrap(), row);
        }
    }

    #[test]
    fn rejects_invalid_modes_and_numbers() {
        for bad in [
            json!({"mode":"unknown"}),
            json!({"draw":"nine"}),
            json!({"options":[{"device":"a","cost":-1}]}),
        ] {
            assert!(serde_json::from_value::<Allocation>(bad).is_err());
        }
    }
}
