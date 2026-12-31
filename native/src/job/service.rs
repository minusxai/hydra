use super::Resources;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Job dependency shared by planning, durable leases and worker offers.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct ServiceSpec {
    /// Container image or registered native service identifier.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub image: String,
    /// Named mounts granted by the worker.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<String>,
    /// Minimum resources and placement constraints.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires: Option<Resources>,
    /// Validated launch arguments owned by the adapter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<String>,
    /// Whether matching consumers may share the instance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reuse: Option<bool>,
    /// Adapter parameters preserved when comparing or forwarding a request.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

impl ServiceSpec {
    pub(crate) fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    pub fn native(&self) -> bool {
        self.image.starts_with("native://")
    }

    pub fn resources(&self) -> &Resources {
        Resources::or_default(&self.requires)
    }
}

#[test]
fn equality_includes_launch_parameters_and_resources() {
    use serde_json::json;
    let spec = json!({"image":"native://example","requires":{"gpuMemory":4},
        "reuse":true,"options":"--threads 4","opaque":{"input":"a"}});
    let parsed: ServiceSpec = serde_json::from_value(spec.clone()).unwrap();
    assert_eq!(serde_json::to_value(&parsed).unwrap(), spec);
    for (key, value) in [
        ("opaque", json!({"input":"b"})),
        ("requires", json!({"gpuMemory":8})),
    ] {
        let mut updated = spec.clone();
        updated[key] = value;
        assert_ne!(parsed, serde_json::from_value(updated).unwrap());
    }
}
