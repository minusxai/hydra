// The hub sees only the part of a native service advertisement needed
// to evaluate a request. Keep registration and model matching here.
use crate::job::ServiceSpec;
use serde_json::{json, Value};

pub(crate) fn supports(accelerator: &Value, spec: &ServiceSpec) -> bool {
    match spec.image.as_str() {
        "native://llama" => {
            accelerator["llama"] == true
                && spec
                    .other
                    .get("model")
                    .and_then(Value::as_str)
                    .is_some_and(|model| {
                        accelerator["models"]
                            .as_array()
                            .is_some_and(|models| models.iter().any(|entry| entry == model))
                    })
        }
        _ => false,
    }
}

// A service-only worker cannot grant itself unrelated capabilities.
pub(crate) fn restricted_capabilities(raw: &Value) -> Value {
    let mut caps = json!({"version":2,"transport":true,"volumes":["models"]});
    let a = &raw["accelerator"];
    let integer = |v: &Value| v.as_u64().filter(|x| *x <= 9_007_199_254_740_991);
    if let (Some(size), Some(free), Some(models)) = (
        integer(&a["gpuMemory"]).filter(|x| *x > 0),
        integer(&a["freeGpuMemory"]),
        a["models"].as_array(),
    ) {
        if a["llama"] == true && matches!(a["gpu"].as_str(), Some("metal" | "cuda")) {
            let models: Vec<_> = models
                .iter()
                .filter_map(Value::as_str)
                .filter(|name| name.starts_with("models:/") && name.ends_with(".gguf"))
                .take(256)
                .collect();
            caps["accelerator"] = json!({
                "llama":true, "models":models, "gpu":a["gpu"],
                "gpuMemory":size, "freeGpuMemory":free.min(size)
            });
        }
    }
    caps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricted_nodes_cannot_publish_unrelated_data_or_select_an_unknown_runtime() {
        let caps = restricted_capabilities(&json!({"sourceIds":[7],"writableVolumes":["other"],
            "accelerator":{"llama":true,"gpu":"metal","gpuMemory":12,"freeGpuMemory":20,
            "models":["models:/a.gguf","private:/file.gguf","models:/script.sh"]}}));
        assert!(caps.get("sourceIds").is_none());
        assert!(caps.get("writableVolumes").is_none());
        let a = &caps["accelerator"];
        assert_eq!(a["freeGpuMemory"], 12);
        assert_eq!(a["models"], json!(["models:/a.gguf"]));
        let mut spec: ServiceSpec =
            serde_json::from_value(json!({"image":"native://llama","model":"models:/a.gguf"}))
                .unwrap();
        assert!(supports(a, &spec));
        spec.image = "native://another".into();
        assert!(!supports(a, &spec));
    }
}
