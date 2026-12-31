// The workflow parser translates human units once. Placement and provider
// admission both consume this same description of the job's requirements.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Gpu {
    /// A CUDA-capable executor.
    Cuda,
    /// A Metal-capable executor.
    Metal,
}

impl Gpu {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cuda => "cuda",
            Self::Metal => "metal",
        }
    }
}

/// Limits and minima supplied by the workload, before adding sidecars.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Resources {
    /// Minimum CPU cores.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<u32>,
    /// Minimum RAM in GiB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ram: Option<u32>,
    /// Requested disk space in GiB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk: Option<u32>,
    /// CPU target of this execution.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arch: Option<Arch>,
    /// Minimum version of Xcode for a macOS guest.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xcode: Option<String>,
    /// Required accelerator API.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu: Option<Gpu>,
    /// Required accelerator memory in GiB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_memory: Option<u32>,
    /// Maximum number of processes in a Linux job.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pids: Option<u32>,
    /// Shared memory in GiB, included in the job's RAM budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shm: Option<u32>,
}

impl Resources {
    pub(crate) fn or_default(request: &Option<Self>) -> &Self {
        static EMPTY: std::sync::LazyLock<Resources> = std::sync::LazyLock::new(Resources::default);
        request.as_ref().unwrap_or(&EMPTY)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageBuild {
    /// Dockerfile path relative to the checked-out revision.
    pub dockerfile: String,
    /// Files allowed in this build's context.
    pub inputs: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CacheSpec {
    /// Step identifier used by later conditions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Primary cache key template.
    pub key: String,
    /// Prefixes to try if the exact key is absent.
    #[serde(default)]
    pub restore_keys: Vec<String>,
    /// Relative directories included in this snapshot.
    pub paths: Vec<String>,
}
