// One snapshot per executor, not one set of flags combining incompatible
// runtimes. Presence of a runtime and its current health are distinct.
use super::*;
use crate::execution::Backend;
use serde::Serialize;

/// Features of one executor. Never combine features across variants.
#[derive(Serialize)]
#[serde(
    tag = "backend",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Capabilities<'a> {
    /// Linux runtime with optional CUDA access.
    Container {
        /// Operating system inside the container.
        os: &'static str,
        /// CPU architecture of the Linux runtime.
        #[serde(serialize_with = "arch_label")]
        arch: Option<Arch>,
        /// Reported GPU memory in GiB when CUDA is available to containers.
        #[serde(skip_serializing_if = "Option::is_none")]
        cuda_gib: Option<f64>,
    },
    /// Managed macOS virtual machine.
    Guest {
        /// Operating system inside the guest.
        os: &'static str,
        /// CPU architecture of the guest.
        #[serde(serialize_with = "arch_label")]
        arch: Option<Arch>,
        /// Installed Xcode version, when reported.
        #[serde(skip_serializing_if = "Option::is_none")]
        xcode: Option<&'a str>,
    },
    /// Worker-local profiles, repository lanes and native Windows runners.
    ApprovedHost {
        /// Host operating system reported by the worker.
        os: &'a str,
        /// Native CPU architecture of the host.
        #[serde(serialize_with = "arch_label")]
        arch: Option<Arch>,
    },
}

/// A single executor's features and current availability.
#[derive(Serialize)]
pub(super) struct Probe<'a> {
    /// What this particular runtime supports.
    capabilities: Capabilities<'a>,
    /// Whether the runtime is healthy. Capacity and grants are checked separately.
    ready: bool,
}

/// Backend-specific minima for one job. Architecture is checked separately.
enum Requirements<'a> {
    /// Requirements for a Linux container.
    Container {
        /// Minimum CUDA memory in GiB if requested.
        cuda_gib: Option<f64>,
    },
    /// Requirements for a macOS guest.
    Guest {
        /// Minimum Xcode version if requested.
        xcode: Option<&'a str>,
    },
    /// Host jobs rely on approved profiles or lanes.
    ApprovedHost,
}

impl Backend {
    fn requirements(self, spec: &crate::job::Resources) -> Option<Requirements<'_>> {
        if let Some(gpu) = spec.gpu {
            if gpu != crate::job::Gpu::Cuda || spec.gpu_memory.is_none() {
                return None;
            }
        }
        match (self, spec.gpu_memory, spec.xcode.as_deref()) {
            (Self::Container, memory, None) => Some(Requirements::Container {
                cuda_gib: memory.map(f64::from),
            }),
            (Self::Guest, None, xcode) => Some(Requirements::Guest { xcode }),
            (Self::ApprovedHost, None, None) => Some(Requirements::ApprovedHost),
            _ => None,
        }
    }
}

// Inventory clients use the empty label for an unknown architecture.
fn arch_label<S: serde::Serializer>(arch: &Option<Arch>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(arch.map_or("", Arch::as_str))
}

fn runtime_for(arch: Option<Arch>) -> &'static str {
    match arch {
        Some(Arch::X64) => "linux/amd64",
        Some(Arch::Arm64) => "linux/arm64",
        Some(Arch::Arm) => "linux/arm",
        None => "",
    }
}

fn runtime_matches(d: &Value, arch: Option<Arch>) -> bool {
    // Older reports omit the engine inspection entirely.
    d["linux"].is_null() || (arch.is_some() && d["linux"]["runtime"] == runtime_for(arch))
}

pub(super) fn host_arch(d: &Value) -> Option<Arch> {
    Arch::parse(s(&d["arch"]))
}

pub(super) fn arch(d: &Value, job: &Job) -> Option<Arch> {
    job.backend().architecture(d)
}

impl Backend {
    fn architecture(self, d: &Value) -> Option<Arch> {
        match self {
            // Only reports without an engine probe may inherit the host.
            Self::Container if d["linux"].is_null() => host_arch(d),
            Self::Container => Arch::parse(s(&d["linux"]["arch"])),
            Self::Guest => Arch::parse(s(&d["capabilities"]["tart"]["arch"])),
            Self::ApprovedHost => host_arch(d),
        }
    }

    fn probe(self, d: &Value) -> Probe<'_> {
        let cap = &d["capabilities"];
        let arch = self.architecture(d);
        match self {
            Self::Container => {
                let gpu = &cap["accelerator"];
                Probe {
                    capabilities: Capabilities::Container {
                        os: "linux",
                        arch,
                        cuda_gib: (truth(&cap["cudaDocker"]) && gpu["gpu"] == "cuda")
                            .then(|| n(&gpu["gpuMemory"])),
                    },
                    ready: !truth(&d["linuxError"])
                        && !truth(&d["engineDown"])
                        && !truth(&d["inferenceOnly"])
                        && runtime_matches(d, arch),
                }
            }
            Self::Guest => Probe {
                capabilities: Capabilities::Guest {
                    os: "macos",
                    arch,
                    xcode: cap["tart"]["xcode"].as_str(),
                },
                ready: arch.is_some() && !truth(&d["inferenceOnly"]),
            },
            Self::ApprovedHost => Probe {
                capabilities: Capabilities::ApprovedHost {
                    os: s(&d["os"]),
                    arch,
                },
                ready: !truth(&d["inferenceOnly"]),
            },
        }
    }
}

pub(super) fn windows_runner_host(d: &Value) -> bool {
    d["os"] == "win32" && host_arch(d) == Some(Arch::X64)
}

pub(super) fn inventory(d: &Value) -> Vec<Probe<'_>> {
    if truth(&d["inferenceOnly"]) {
        return Vec::new();
    }
    let mut probes = vec![Backend::Container.probe(d)];
    let cap = &d["capabilities"];
    if truth(&cap["tart"]) {
        probes.push(Backend::Guest.probe(d));
    }
    // Workers always send a guestLanes object, even with no approved lanes.
    let has_lane = cap["version"] == 2
        && arr(&cap["sourceIds"])
            .iter()
            .any(|id| !arr(&cap["guestLanes"][id.to_string()]).is_empty());
    let native_runner = d["runnerOs"] == "windows" && truth(&d["runner"]) && windows_runner_host(d);
    if !arr(&d["profiles"]).is_empty()
        || !arr(&d["repositoryIds"]).is_empty()
        || has_lane
        || native_runner
    {
        probes.push(Backend::ApprovedHost.probe(d));
    }
    for probe in &mut probes {
        probe.ready &= d["online"] == true;
    }
    probes
}
pub(super) fn mismatch(d: &Value, j: &Job) -> Option<String> {
    if let Some(reason) = j.placement.rejected.get(s(&d["id"])) {
        return Some(reason.clone());
    }
    let actual = arch(d, j);
    let found = actual.map_or("unknown", Arch::as_str);
    match j.required_arch() {
        Err(error) => return Some(error.to_string()),
        Ok(Some(required)) if Some(required) != actual => {
            return Some(format!("needs {}, found {found}", required.as_str()));
        }
        _ => {}
    }
    if !j.needs_containers() {
        return None;
    }
    let expected = runtime_for(actual);
    if !runtime_matches(d, actual) {
        return Some(format!(
            "runtime {}, needs {expected}",
            s(&d["linux"]["runtime"])
        ));
    }
    if let Some(id) = j.source.source_id.filter(|_| {
        j.source.checkout == Some(true)
            && j.spec.constraints.local_only == Some(true)
            && j.spec.environment.image.is_none()
    }) {
        let tool = &d["linux"]["tools"][id.to_string()];
        if truth(tool) && *tool != expected {
            return Some(format!("toolchain {}, needs {expected}", s(tool)));
        }
    }
    for (alias, svc) in j.spec.environment.services() {
        if svc.native() {
            continue;
        }
        match svc.resources().arch {
            Some(required) if Some(required) != actual => {
                return Some(format!(
                    "{alias} needs {}, found {found}",
                    required.as_str()
                ));
            }
            _ => {}
        }
    }
    None
}
pub(super) fn container_ready(d: &Value) -> bool {
    Backend::Container.probe(d).ready
}

pub(super) fn guest_arm64_ready(d: &Value) -> bool {
    let probe = Backend::Guest.probe(d);
    probe.ready
        && matches!(
            probe.capabilities,
            Capabilities::Guest {
                arch: Some(Arch::Arm64),
                ..
            }
        )
}

// A temporary Docker outage leaves other executors available.
pub(super) fn engine_ready(d: &Value, j: &Job) -> bool {
    match j.backend() {
        Backend::Container => container_ready(d),
        Backend::Guest if j.kind() == Kind::Runner => guest_arm64_ready(d),
        Backend::Guest => Backend::Guest.probe(d).ready,
        Backend::ApprovedHost => true,
    }
}
fn enough(actual: Option<&str>, min: Option<&str>) -> bool {
    fn parse(raw: &str) -> Option<(u32, u32, u32)> {
        let mut parts = [0u32; 3];
        for (slot, part) in parts.iter_mut().zip(raw.split('.')) {
            *slot = part.parse().ok()?;
        }
        Some((parts[0], parts[1], parts[2]))
    }
    let required = min.and_then(parse);
    if min.is_some() && required.is_none() {
        return false;
    }
    let actual = actual.and_then(parse);
    let (act_maj, act_min, act_pat) = actual.unwrap_or_default();
    let (req_maj, req_min, req_pat) = required.unwrap_or_default();
    scheduler::distributed::version_enough(scheduler::distributed::VersionCheck {
        has_min: required.is_some(),
        has_actual: actual.is_some(),
        act_maj,
        act_min,
        act_pat,
        req_maj,
        req_min,
        req_pat,
    })
}

pub(super) fn platform_matches(d: &Value, j: &Job) -> bool {
    if j.spec.constraints.os == Some(crate::job::Os::Windows) && j.kind() != Kind::Runner {
        return false;
    }
    let backend = j.backend();
    let Some(need) = backend.requirements(j.spec.constraints.resources()) else {
        return false;
    };
    let probe = backend.probe(d);
    match (need, probe.capabilities) {
        (Requirements::Container { cuda_gib: min }, Capabilities::Container { cuda_gib, .. }) => {
            min.is_none_or(|min| cuda_gib.is_some_and(|actual| actual >= min))
        }
        (Requirements::Guest { xcode: min }, Capabilities::Guest { xcode, .. }) => {
            probe.ready && enough(xcode, min)
        }
        (Requirements::ApprovedHost, Capabilities::ApprovedHost { .. }) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_or_unapproved_lanes_do_not_advertise_host_execution() {
        let mut node = json!({"online":true,"arch":"x64","os":"linux","capabilities":{"version":2,"sourceIds":[],"guestLanes":{}}});
        assert_eq!(inventory(&node).len(), 1);
        node["capabilities"]["guestLanes"] = json!({"7":["test"]});
        assert_eq!(inventory(&node).len(), 1);
        node["capabilities"]["sourceIds"] = json!([7]);
        assert!(matches!(
            inventory(&node)[1].capabilities,
            Capabilities::ApprovedHost { .. }
        ));
    }

    #[test]
    fn missing_or_unknown_runtime_arch_cannot_satisfy_a_host_arch_pin() {
        let mut node = json!({"online":true, "arch":"arm64", "linux":{"runtime":"linux/arm64"},
            "capabilities":{"tart":{"xcode":"26.6"}}});
        let container = crate::fleet::tests::typed(json!({"os":"linux","arch":"arm64"}));
        let guest = crate::fleet::tests::typed(json!({"os":"macos","arch":"arm64"}));
        let mac_runner = crate::fleet::tests::typed(json!({"runner":"org/app","os":"macos"}));
        for label in [Value::Null, json!("other"), json!(42)] {
            node["linux"]["arch"] = label.clone();
            node["capabilities"]["tart"]["arch"] = label;
            assert_eq!(arch(&node, &guest), None);
            assert_eq!(arch(&node, &container), None);
            assert!(!platform_matches(&node, &guest));
            assert!(!engine_ready(&node, &container));
            assert!(!engine_ready(&node, &guest));
            assert!(!engine_ready(&node, &mac_runner));
            assert!(inventory(&node).iter().all(|p| !p.ready));
        }
        // An unprobed legacy engine inherits the host. Guests never do.
        node["linux"] = Value::Null;
        assert_eq!(arch(&node, &container), Some(Arch::Arm64));
        assert!(engine_ready(&node, &container));
        assert_eq!(arch(&node, &guest), None);
        // macOS runners specifically require an arm64 Tart guest.
        node["capabilities"]["tart"]["arch"] = json!("x64");
        assert!(engine_ready(&node, &guest));
        assert!(!engine_ready(&node, &mac_runner));
        node["capabilities"]["tart"]["arch"] = json!("arm64");
        assert!(engine_ready(&node, &mac_runner));
    }

    #[test]
    fn wrong_runtime_arch_marks_only_the_container_unready() {
        let mut node = json!({"online":true,"arch":"arm64","os":"darwin","linux":{"arch":"x64","runtime":"linux/arm64"},"capabilities":{"tart":{"arch":"arm64"}}});
        let job = Job::new();
        assert!(!engine_ready(&node, &job));
        assert!(!inventory(&node)[0].ready);
        assert!(inventory(&node)[1].ready);
        assert_eq!(
            mismatch(&node, &job).as_deref(),
            Some("runtime linux/arm64, needs linux/amd64")
        );
        node["linux"]["runtime"] = json!("linux/amd64");
        assert!(engine_ready(&node, &job));
        assert!(inventory(&node)[0].ready);
        assert_eq!(mismatch(&node, &job), None);
    }

    #[test]
    fn each_backend_uses_and_serializes_only_its_own_features() {
        let node = json!({
            "online":true,"os":"darwin","arch":"arm64","profiles":[{"id":"local"}],
            "linux":{"arch":"x64","runtime":"linux/amd64"},
            "capabilities":{"cudaDocker":true,"accelerator":{"gpu":"cuda","gpuMemory":8},
                "tart":{"arch":"arm64","xcode":"26.6"}}
        });
        assert_eq!(
            json!(inventory(&node)),
            json!([
                {"ready":true,"capabilities":{"backend":"container","os":"linux","arch":"x64","cudaGib":8.0}},
                {"ready":true,"capabilities":{"backend":"guest","os":"macos","arch":"arm64","xcode":"26.6"}},
                {"ready":true,"capabilities":{"backend":"approvedHost","os":"darwin","arch":"arm64"}}
            ])
        );
        for (spec, cuda, xcode) in [
            (json!({"os":"linux"}), true, false),
            (json!({"os":"macos"}), false, true),
            (json!({"profile":"a".repeat(64)}), false, false),
        ] {
            let mut job = crate::fleet::tests::typed(spec);
            assert!(platform_matches(&node, &job));
            job.spec.constraints.requires =
                serde_json::from_value(json!({"gpu":"cuda","gpuMemory":8})).unwrap();
            assert_eq!(platform_matches(&node, &job), cuda);
            job.spec.constraints.requires =
                serde_json::from_value(json!({"gpu":"metal","gpuMemory":8})).unwrap();
            assert!(!platform_matches(&node, &job));
            job.spec.constraints.requires =
                serde_json::from_value(json!({"xcode":"26.6"})).unwrap();
            assert_eq!(platform_matches(&node, &job), xcode);
            job.spec.constraints.requires =
                serde_json::from_value(json!({"gpuMemory":8,"xcode":"26.6"})).unwrap();
            assert!(!platform_matches(&node, &job));
        }
    }
}
