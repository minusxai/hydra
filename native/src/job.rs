// What a job is decides where it may run, who may stop it and how it ends.
// Every caller asks here, so a new kind has one place to be described.
use crate::execution::Backend;
use crate::util::{as_f64, as_str, new_id, now_ms, num, truthy};
use anyhow::{ensure, Context, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
mod allocation;
pub use allocation::{Allocation, AllocationMode, AllocationOption};
mod resources;
mod service;
pub use resources::{CacheSpec, Gpu, ImageBuild, Resources};
pub use service::ServiceSpec;

/// How Hydra routes a job, inferred from its request fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A command sent from the CLI or dashboard, optionally mounting a volume.
    Shell,
    /// One job of a compiled workflow.
    Step,
    /// One lane of a repository whose checks run in the device's guest.
    Lane,
    /// A workflow job that runs a lane in the guest within a budget of its own.
    Guest,
    /// A command named in the device's own profiles, which owns the device.
    Profile,
    /// A single-use external job listener.
    Runner,
}

impl Kind {
    pub fn of(j: &Value) -> Self {
        Self::pick(["runner", "profile", "repoId", "lane", "workflow"].map(|k| truthy(&j[k])))
    }
    fn pick([runner, profile, repository, lane, workflow]: [bool; 5]) -> Self {
        if runner {
            Self::Runner
        } else if profile {
            Self::Profile
        } else if repository {
            Self::Lane
        } else if lane {
            Self::Guest
        } else if workflow {
            Self::Step
        } else {
            Self::Shell
        }
    }
    pub fn in_workflow(self) -> bool {
        matches!(self, Self::Step | Self::Lane | Self::Guest)
    }
    /// Runs as a process on the device instead of in a container or VM.
    pub fn on_host(self) -> bool {
        matches!(self, Self::Lane | Self::Guest | Self::Profile)
    }
    /// Takes the whole device, since nothing says how much of it the job needs.
    pub fn owns_device(self) -> bool {
        matches!(self, Self::Lane | Self::Profile)
    }
}

/// The hub's scheduling decision or final outcome.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Waiting for prerequisites or placement.
    #[default]
    Queued,
    /// Placed on an executor, possibly still awaiting delivery.
    Running,
    /// A stop was requested and the outcome is still open.
    Cancelling,
    /// The command completed successfully.
    Succeeded,
    /// The command failed or the job exceeded its deadline.
    Failed,
    /// The hub ended the job in response to cancellation.
    Cancelled,
    /// The infrastructure could not complete the job.
    Interrupted,
    /// A prerequisite prevented the job from starting.
    Skipped,
}

impl Status {
    /// The decision kernel numbers the states of jobs and workflows.
    pub fn from_kernel(code: u32) -> Self {
        match code {
            0 => Self::Queued,
            1 => Self::Running,
            2 => Self::Cancelling,
            3 => Self::Succeeded,
            4 => Self::Failed,
            5 => Self::Cancelled,
            _ => Self::Interrupted,
        }
    }
    pub fn active(self) -> bool {
        matches!(self, Self::Running | Self::Cancelling)
    }
}

/// Identifier of persistent storage on one node.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct VolumeId(String);

impl VolumeId {
    pub(crate) fn new() -> Self {
        Self(new_id())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Digest identifying one exact profile definition on its approving worker.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ProfileId(String);

impl TryFrom<String> for ProfileId {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        crate::util::valid_hex_lower(&value, 64)
            .then_some(Self(value))
            .ok_or("Invalid profile ID")
    }
}

/// Supported execution architectures. Raw host reports can also be unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arch {
    /// 64-bit x86.
    X64,
    /// 64-bit ARM.
    Arm64,
    /// 32-bit ARM.
    Arm,
}

impl Arch {
    pub fn parse(label: &str) -> Option<Self> {
        match label {
            "x64" => Some(Self::X64),
            "arm64" => Some(Self::Arm64),
            "arm" => Some(Self::Arm),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::X64 => "x64",
            Self::Arm64 => "arm64",
            Self::Arm => "arm",
        }
    }
}

/// Target operating system of the job, independent of the worker host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Os {
    /// Linux execution environment, including on a Windows worker.
    Linux,
    /// macOS execution environment.
    Macos,
    /// Native Windows execution environment.
    Windows,
}

/// What a single-use listener last said about itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunnerState {
    /// Waiting for external work.
    Idle,
    /// Handling an external assignment.
    Busy,
    /// No reliable activity report is available.
    #[serde(other)]
    Unknown,
}

/// What a job takes from its device, its container services included.
#[derive(Default)]
pub struct Load {
    /// Combined request in CPU cores.
    pub cpu: f64,
    /// Combined memory request in GiB.
    pub ram: f64,
    /// Combined disk reservation in GiB.
    pub disk: f64,
}

/// A job in the hub. The field names are those of the stored rows, the dashboard
/// and the workers, so renaming one breaks all three. Whatever this version does
/// not know is kept in `other` and written back.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Job {
    /// Stable job ID across placement changes.
    pub id: String,
    /// Requested work and its resource requirements.
    #[serde(flatten)]
    pub spec: JobSpec,
    /// Repository and revision metadata when applicable.
    #[serde(flatten)]
    pub source: Source,
    /// Scheduling decisions for the current attempt.
    #[serde(flatten)]
    pub placement: Placement,
    /// Progress and outcome recorded by the hub.
    #[serde(flatten)]
    pub state: Lifecycle,
    /// Results and measurements from this attempt.
    #[serde(flatten)]
    pub output: Output,
    /// External assignment state for a single-use runner.
    #[serde(flatten)]
    pub listener: Listener,
    /// Extension fields preserved when rewriting a stored row.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

/// A job request shared by shell commands, workflow steps and host profiles.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JobSpec {
    /// Display label. An unnamed shell job uses "Shell job".
    pub name: Option<String>,
    /// Shell text, or a display label for a profile, lane or listener.
    pub command: Option<String>,
    /// Volume UUID for a shell job. Pins execution to the owning node.
    #[serde(rename = "volume", skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<VolumeId>,
    /// 64-character hex digest of a profile approved on the worker.
    pub profile: Option<ProfileId>,
    /// Workflow time limit from placement. Defaults to 360 minutes.
    pub timeout_minutes: Option<u32>,
    /// Workflow membership, dependencies and start conditions.
    #[serde(flatten)]
    pub step: WorkflowStep,
    /// CPU, memory and disk requested for this job and its services.
    #[serde(flatten)]
    pub budget: Budget,
    /// Rules that restrict which executor may run this job.
    #[serde(flatten)]
    pub constraints: Constraints,
    /// Runtime inputs such as images, mounts and secret names.
    #[serde(flatten)]
    pub environment: Environment,
}

/// A step's place in a workflow run. Standalone jobs use the defaults.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowStep {
    /// ID of the enclosing workflow run.
    pub workflow: Option<String>,
    /// Step key after matrix expansion, unique within this run.
    pub key: Option<String>,
    /// Registered guest task to invoke in place of a shell command.
    pub lane: Option<String>,
    /// Step keys that must succeed before this step can start.
    pub needs: Option<Vec<String>>,
    /// Hold a scheduled secret step until the required main checks pass.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wait_for_main: bool,
}

/// Resources reserved for the command and its container services.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Budget {
    /// CPU cores for the command.
    pub cpu: Option<f64>,
    /// Memory in GiB for the command.
    pub ram: Option<f64>,
    /// Total disk in GiB including container services.
    pub disk: Option<f64>,
    /// Total CPU cores for container services. Stored as serviceCount.
    #[serde(rename = "serviceCount")]
    pub service_cpu: Option<f64>,
    /// Total memory in GiB for container services.
    pub service_ram: Option<f64>,
}

/// Eligibility rules evaluated before choosing a device.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Constraints {
    /// Required device ID. Empty or missing permits any eligible device.
    pub target: Option<String>,
    /// Requested execution OS.
    pub os: Option<Os>,
    /// Workflow CPU target. Must agree with requires.arch when both are set.
    pub arch: Option<Arch>,
    /// Workflow requirement values used for matching and history.
    pub requires: Option<Resources>,
    /// Restrict placement to local workers when true.
    pub local_only: Option<bool>,
}

/// Inputs the worker uses to prepare the execution environment.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Environment {
    /// Container image specification from the workflow.
    pub image: Option<ImageBuild>,
    /// Service definitions keyed by the aliases visible to the job.
    pub services: Option<IndexMap<String, ServiceSpec>>,
    /// Named mounts such as models:/models:ro, separate from the reserved volume.
    pub volumes: Option<Vec<String>>,
    /// Cache paths, keys and restore rules.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub caches: Vec<CacheSpec>,
    /// Names of requested secrets. Values are supplied separately.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<String>,
}

impl Constraints {
    pub fn resources(&self) -> &Resources {
        Resources::or_default(&self.requires)
    }
}

impl Environment {
    pub fn services(&self) -> impl Iterator<Item = (&String, &ServiceSpec)> {
        self.services.iter().flat_map(|services| services.iter())
    }
}

/// Repository identity and revision information for source-backed jobs.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Source {
    /// Repository name including its owner or namespace.
    pub repo: Option<String>,
    /// Numeric source ID used to check workflow grants.
    pub source_id: Option<u64>,
    /// Numeric repository ID for a registered repository lane.
    pub repo_id: Option<u64>,
    /// Whether to materialize the source tree for the job.
    pub checkout: Option<bool>,
    /// Provider event name, for example push or pull_request.
    pub event: Option<String>,
    /// Change request number within the repository.
    pub number: Option<u64>,
    /// Source commit ID.
    pub sha: Option<String>,
    /// Target branch commit ID for the change.
    pub base: Option<String>,
    /// Commit ID for the proposed merge, when available.
    pub merge: Option<String>,
    /// Timestamp supplied with the source event.
    pub received_at: Option<String>,
    /// Path to the workflow definition in the repository.
    pub workflow_path: Option<String>,
}

/// Where the job can run and what the hub reserved for this attempt.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Placement {
    /// Remote provider ID. An absent value selects local routing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Selected or pinned device ID, or the remote provider's ID.
    pub device: String,
    /// Current CPU limit in cores after throttling.
    pub limit: Option<f64>,
    /// CPU cores borrowed from idle reservations at placement.
    pub borrowed: Option<f64>,
    /// Scheduling evidence retained for estimates and history.
    pub allocation: Option<Allocation>,
    /// Architecture chosen for this workflow step.
    pub execution_arch: Option<Arch>,
    /// Cache namespace for this source and execution platform.
    pub cache_scope: Option<String>,
    /// Service alias to reservation ID.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub leases: BTreeMap<String, String>,
    /// Service alias to the device hosting it.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub service_devices: BTreeMap<String, String>,
    /// Device ID to the reason its worker declined this job.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub rejected: BTreeMap<String, String>,
    /// Display explanation for a pending placement.
    pub waiting: Option<String>,
    /// Unix milliseconds when the job began waiting for capacity.
    pub waiting_since: Option<i64>,
}

/// Hub state for one job. All timestamps are Unix milliseconds.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Lifecycle {
    /// Current scheduling state or final outcome.
    pub status: Status,
    /// Time the hub first queued the job.
    pub created: Option<i64>,
    /// Time capacity was assigned, stored under the legacy key started.
    #[serde(rename = "started")]
    pub placed_at: Option<i64>,
    /// Time the hub settled the outcome, possibly before stop confirmation.
    pub ended: Option<i64>,
    /// Placement marker reset to zero on requeue and set to one on placement.
    pub attempt: Option<i64>,
    /// The hub issued the assignment to a worker.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub delivered: bool,
    /// The worker has passed preflight, closing the safe retry window.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub prepared: bool,
    /// First offer time used in scheduling measurements.
    pub offered_at: Option<i64>,
    /// Delivery and evidence for a worker using the ticket protocol.
    pub(crate) execution: Option<crate::execution::Execution>,
    /// Reason a failed dependency forced this job to stop.
    pub service_error: Option<String>,
    /// Workflow limit in minutes if the deadline was exceeded.
    pub timed_out: Option<u32>,
}

/// Results of one attempt, cleared on requeue.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Output {
    /// Process exit code when reported.
    pub exit: Option<i64>,
    /// Diagnostic explaining a failure or interruption.
    pub error: Option<String>,
    /// Retained tail of the job log.
    pub log: Option<String>,
    /// Link to an external run when supplied.
    pub url: Option<String>,
    /// Worker measurements accepted by the hub.
    pub telemetry: Value,
    /// Outcomes for the requested caches.
    pub cache_results: Option<Vec<Value>>,
    /// Whether the scheduler has consumed this sample for history.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    #[serde(rename = "observed")]
    pub learned: bool,
}

/// State of a single-use worker for externally assigned jobs.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Listener {
    /// Registration target, such as an owner/repository name.
    pub runner: Option<String>,
    /// Last known activity of this listener.
    pub runner_state: Option<RunnerState>,
    /// Whether the worker reported a deliberate retirement.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub runner_retired: bool,
}

impl Placement {
    pub fn on_node(&self, id: &str) -> bool {
        self.provider.is_none() && self.device == id
    }
}

impl Lifecycle {
    pub(crate) fn deliver(&mut self, ticketed: bool, measured: bool) {
        if ticketed {
            self.execution
                .get_or_insert_with(crate::execution::Execution::offer);
        }
        self.delivered = true;
        if measured {
            self.offered_at.get_or_insert_with(now_ms);
        }
    }
}

impl Job {
    pub fn new() -> Self {
        let mut job = Self {
            id: new_id(),
            ..Default::default()
        };
        job.enqueue(now_ms());
        job
    }
    pub fn from_json(row: &Value) -> Result<Self> {
        let id = as_str(&row["id"]);
        ensure!(
            !id.is_empty() && !row["status"].is_null(),
            "Invalid job {id}: no id or status"
        );
        let mut job = Self::deserialize(row).with_context(|| format!("Invalid job {id}"))?;
        // Serde leaves keys taken by a nested flatten in the outer extension
        // map. Replaying them would silently undo changes to the typed spec.
        if !job.other.is_empty() {
            let fields = serde_json::to_value(&job.spec)?;
            job.other.retain(|key, _| {
                fields.get(key).is_none()
                    && !matches!(
                        key.as_str(),
                        "waitForMain" | "volume" | "caches" | "secrets"
                    )
            });
        }
        Ok(job)
    }
    /// Never salvage a possible in-flight assignment. Losing its delivery or
    /// placement could release a live writer, or dispatch it a second time.
    /// Old unticketed workers and hosted dispatches retain their own protocol.
    pub(crate) fn restore(index: usize, row: &Value) -> Result<Option<Self>> {
        let parsed = Self::from_json(row);
        let in_flight = matches!(row["status"].as_str(), Some("running" | "cancelling"))
            || (!truthy(&row["ended"])
                && (truthy(&row["delivered"]) || !row["execution"].is_null()));
        if in_flight {
            // Do not include deserialization errors, commands or IDs in logs.
            let valid = parsed.ok().filter(|j| {
                j.active()
                    && j.state.ended.is_none()
                    && !j.placement.device.is_empty()
                    && j.state.execution.as_ref().is_none_or(|e| {
                        j.state.delivered
                            && !e.finished
                            && !e.ticket.id.is_empty()
                            && j.spec.budget.cpu.is_some_and(|v| v > 0.)
                            && j.spec.budget.ram.is_some_and(|v| v > 0.)
                    })
            });
            return valid.map(Some).with_context(|| format!(
                "Invalid in-flight job at jobs[{index}]. Restore a consistent checkpoint before restarting the hub."
            ));
        }
        if let Ok(job) = parsed {
            return Ok(Some(job));
        }
        // Preserve whatever can be read for a queued job. Completed jobs
        // already have an archive and can be omitted from the recent list.
        let mut why = format!("Invalid job at jobs[{index}]");
        let mut kept = json!({"id":row["id"],"status":Status::Interrupted});
        let mut bad = Vec::new();
        for (k, v) in row.as_object().into_iter().flatten() {
            let old = kept[k].take();
            kept[k] = v.clone();
            if Self::deserialize(&kept).is_err() {
                kept[k] = old;
                bad.push(k.as_str())
            }
        }
        if !bad.is_empty() {
            why += &format!(" ({})", bad.join(", "))
        }
        eprintln!("{why}");
        Ok(Self::from_json(&kept)
            .ok()
            .filter(|_| !truthy(&row["ended"]))
            .map(|mut j| {
                j.end(Status::Interrupted, now_ms());
                j.output.error = Some(why);
                j
            }))
    }
    /// Absent fields are left out and whole numbers have no fraction.
    pub fn to_json(&self) -> Value {
        let mut row = serde_json::to_value(self).expect("a job is plain data");
        if let Some(fields) = row.as_object_mut() {
            fields.retain(|_, v| !v.is_null());
            for v in fields.values_mut().filter(|v| v.is_f64()) {
                *v = num(as_f64(v))
            }
        }
        row
    }
    pub fn kind(&self) -> Kind {
        Kind::pick([
            self.listener.runner.as_ref().is_some_and(|s| !s.is_empty()),
            self.spec.profile.is_some(),
            self.source.repo_id.is_some_and(|id| id != 0),
            self.spec.step.lane.as_ref().is_some_and(|s| !s.is_empty()),
            self.spec
                .step
                .workflow
                .as_ref()
                .is_some_and(|s| !s.is_empty()),
        ])
    }
    pub fn active(&self) -> bool {
        self.state.status.active()
    }
    pub fn macos(&self) -> bool {
        self.spec.constraints.os == Some(Os::Macos)
    }
    pub(crate) fn backend(&self) -> Backend {
        Backend::for_job(self.kind(), self.spec.constraints.os)
    }
    pub fn needs_containers(&self) -> bool {
        self.backend() == Backend::Container
    }
    pub fn volume_id(&self) -> Option<&VolumeId> {
        self.spec.volume_id.as_ref()
    }
    pub fn allows(&self, device: &str) -> bool {
        self.spec
            .constraints
            .target
            .as_deref()
            .is_none_or(|id| id.is_empty() || id == device)
    }
    /// Older workflows specify only requires.arch. Never discard a conflicting
    /// or malformed constraint when evaluating local or remote capacity.
    pub fn required_arch(&self) -> Result<Option<Arch>> {
        let constraints = &self.spec.constraints;
        let Some(arch) = constraints.resources().arch else {
            return Ok(constraints.arch);
        };
        ensure!(
            constraints.arch.is_none_or(|a| a == arch),
            "Conflicting architecture"
        );
        Ok(Some(arch))
    }
    pub fn load(&self) -> Load {
        let services = self.spec.budget.service_cpu.unwrap_or(0.);
        Load {
            cpu: self.spec.budget.cpu.unwrap_or(0.) + services,
            ram: self.spec.budget.ram.unwrap_or(0.)
                + self.spec.budget.service_ram.unwrap_or(services),
            disk: self
                .spec
                .budget
                .disk
                .unwrap_or(if self.volume_id().is_some() { 0. } else { 1. }),
        }
    }
    pub fn end(&mut self, status: Status, at: i64) {
        self.state.status = status;
        self.state.ended = Some(at);
    }
    /// First admission of a new job or compiled workflow step.
    pub(crate) fn enqueue(&mut self, created: i64) {
        self.state.created = Some(created);
        self.placement.rejected.clear();
        self.requeue();
    }

    /// Preserve the original enqueue time and failed device exclusions.
    /// A new placement must never inherit a ticket, lease, log or CPU limit.
    pub fn requeue(&mut self) {
        self.state = Lifecycle {
            created: self.state.created,
            attempt: Some(0),
            ..Default::default()
        };
        self.placement = Placement {
            rejected: std::mem::take(&mut self.placement.rejected),
            borrowed: Some(0.),
            ..Default::default()
        };
        self.output = Output {
            log: Some(String::new()),
            ..Default::default()
        };
    }
    /// Why the hub had it stopped, unless a user did.
    pub fn stop_reason(&self) -> Option<String> {
        let late = |limit| format!("Timed out after {limit} minutes");
        self.state
            .service_error
            .clone()
            .or(self.state.timed_out.map(late))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_job_has_one_kind() {
        for (mut job, kind, containers) in [
            (json!({"command":"true"}), Kind::Shell, true),
            (
                json!({"workflow":"","runner":"","lane":"","repoId":0}),
                Kind::Shell,
                true,
            ),
            (json!({"volume":"w"}), Kind::Shell, true),
            (json!({"workflow":"w","sourceId":7}), Kind::Step, true),
            (json!({"workflow":"w","os":"macos"}), Kind::Step, false),
            (
                json!({"workflow":"w","repoId":7,"lane":"build"}),
                Kind::Lane,
                false,
            ),
            (
                json!({"workflow":"w","sourceId":7,"lane":"build"}),
                Kind::Guest,
                false,
            ),
            (json!({"profile":"a".repeat(64)}), Kind::Profile, false),
            (json!({"runner":"org/repo"}), Kind::Runner, true),
            (
                json!({"runner":"org/repo","os":"linux"}),
                Kind::Runner,
                true,
            ),
            (
                json!({"runner":"org/repo","os":"macos"}),
                Kind::Runner,
                false,
            ),
            (
                json!({"runner":"org/repo","os":"windows"}),
                Kind::Runner,
                false,
            ),
            (json!({"command":"true","os":"windows"}), Kind::Shell, true),
            (
                json!({"workflow":"w","sourceId":7,"os":"windows"}),
                Kind::Step,
                true,
            ),
        ] {
            assert_eq!(Kind::of(&job), kind);
            job["id"] = json!("j");
            job["status"] = json!("queued");
            let typed = Job::from_json(&job).unwrap();
            assert_eq!(typed.kind(), kind);
            assert_eq!(typed.needs_containers(), containers, "{typed:?}");
        }
    }

    #[test]
    fn backend_for_job_keeps_windows_host_routing_strictly_runner_only() {
        assert_eq!(Backend::for_job(Kind::Runner, None), Backend::Container);
        assert_eq!(
            Backend::for_job(Kind::Runner, Some(Os::Linux)),
            Backend::Container
        );
        assert_eq!(
            Backend::for_job(Kind::Runner, Some(Os::Macos)),
            Backend::Guest
        );
        assert_eq!(
            Backend::for_job(Kind::Runner, Some(Os::Windows)),
            Backend::ApprovedHost
        );
        for kind in [Kind::Shell, Kind::Step] {
            assert_eq!(Backend::for_job(kind, None), Backend::Container);
            assert_eq!(Backend::for_job(kind, Some(Os::Linux)), Backend::Container);
            assert_eq!(Backend::for_job(kind, Some(Os::Macos)), Backend::Guest);
            assert_eq!(
                Backend::for_job(kind, Some(Os::Windows)),
                Backend::Container
            );
        }
        for kind in [Kind::Profile, Kind::Lane, Kind::Guest] {
            for os in [None, Some(Os::Linux), Some(Os::Macos), Some(Os::Windows)] {
                assert_eq!(Backend::for_job(kind, os), Backend::ApprovedHost);
            }
        }
        let wire: Os = serde_json::from_value(json!("windows")).unwrap();
        assert_eq!(wire, Os::Windows);
        assert_eq!(json!(wire), json!("windows"));
        assert!(serde_json::from_value::<Os>(json!("Windows")).is_err());
        assert!(serde_json::from_value::<Os>(json!("win32")).is_err());
    }

    #[test]
    fn typed_ids_and_architectures_keep_the_wire_contract() -> Result<()> {
        for (label, expected) in [
            ("x64", Arch::X64),
            ("arm64", Arch::Arm64),
            ("arm", Arch::Arm),
        ] {
            let row = json!({"id":"j", "device":"", "status":"queued", "arch":label, "executionArch":label,
                "volume":"old-id", "serviceCount":1.5, "requires":{"arch":label}});
            let job = Job::from_json(&row)?;
            assert_eq!(job.volume_id().unwrap().as_str(), "old-id");
            assert_eq!(job.spec.budget.service_cpu, Some(1.5));
            assert_eq!(job.required_arch()?, Some(expected));
            assert_eq!(job.placement.execution_arch, Some(expected));
            assert_eq!(expected.as_str(), label);
            assert_eq!(job.to_json(), row);
        }
        let legacy = json!({"id":"j","device":"","status":"queued","requires":{"arch":"arm64"}});
        let job = Job::from_json(&legacy)?;
        assert_eq!(job.required_arch()?, Some(Arch::Arm64));
        assert_eq!(job.to_json(), legacy);
        Ok(())
    }

    #[test]
    fn malformed_profile_cannot_be_restored_as_a_runnable_command() {
        for profile in ["", "build", &"a".repeat(63), &"F".repeat(64)] {
            let row = json!({"id":"j","status":"queued","profile":profile,"command":"true"});
            assert!(Job::from_json(&row).is_err());
            assert_eq!(
                Job::restore(0, &row).unwrap().unwrap().state.status,
                Status::Interrupted
            );
        }
    }

    /// Rows as the hub before typed jobs wrote them, at least one of each kind. The
    /// last two are of kinds that stay in the recent list until they age out.
    #[test]
    fn stored_extensions_cannot_shadow_typed_mutations() -> Result<()> {
        let row = json!({"id":"a","status":"queued","cpu":1,"requires":{"ram":1},
            "volume":null,"waitForMain":false,"secrets":[],"caches":[],
            "services":{"db":{"image":"one"}},"extension":{"key":42}});
        let mut job = Job::from_json(&row)?;
        assert_eq!(json!(job.other), json!({"extension":{"key":42}}));
        job.spec.budget.cpu = Some(2.);
        job.spec.constraints.requires = None;
        job.spec.environment.services = None;
        job.spec.step.wait_for_main = true;
        let saved = job.to_json();
        assert_eq!(saved["cpu"], 2);
        assert_eq!(saved["waitForMain"], true);
        assert!(!saved.as_object().unwrap().contains_key("requires"));
        assert!(!saved.as_object().unwrap().contains_key("services"));
        assert_eq!(saved["extension"]["key"], 42);
        Ok(())
    }

    #[test]
    fn stored_jobs_of_every_kind_preserve_values_and_omit_explicit_null_requirements() {
        let rows: Vec<Value> = serde_json::from_str(include_str!("job/stored.json")).unwrap();
        for mut row in rows {
            let parsed = Job::restore(0, &row).unwrap().unwrap();
            let stored = parsed.to_json();
            if let Some(fields) = row.get_mut("requires").and_then(Value::as_object_mut) {
                fields.retain(|_, v| !v.is_null());
            }
            assert_eq!(stored, row);
        }
    }

    #[test]
    fn an_unreadable_row_ends_with_the_fields_that_can_be_read() {
        let row = json!({"id":"j","status":"paused","command":"true","cpu":"two","new":1});
        let j = Job::restore(0, &row).unwrap().unwrap();
        assert_eq!(
            (j.state.status, j.spec.command.as_deref()),
            (Status::Interrupted, Some("true"))
        );
        assert!(j.state.ended.is_some() && j.other["new"] == 1);
        let why = j.output.error.unwrap();
        assert!(
            why.contains("jobs[0]") && why.contains("(status, cpu)"),
            "{why}"
        );
        for lost in [
            json!({"id":"j","status":"paused","ended":1}),
            json!({"id":7}),
            json!(null),
        ] {
            assert!(Job::restore(0, &lost).unwrap().is_none());
        }
    }
}
