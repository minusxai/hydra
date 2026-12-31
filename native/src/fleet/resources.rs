// Public inventory deliberately projects fields. Worker grants, commands,
// endpoint credentials and executor-specific recovery state stay private.
use super::*;
use serde::Serialize;

/// What the hub currently wants the worker to do.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum Desired {
    /// Start or continue the job once eligible.
    Run,
    /// Stop the job or leave it stopped.
    Stop,
}

/// What the hub can establish about execution from current evidence.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum Observed {
    /// No placement yet.
    Queued,
    /// Capacity is reserved with no accepted progress yet.
    Assigned,
    /// A worker acknowledged the ticket without current running evidence.
    Acknowledged,
    /// A current report confirms a live process.
    Running,
    /// The hub cannot confirm whether the process is running or stopped.
    Unknown,
    /// A terminal report or exit code confirms execution has ended.
    Exited,
    /// The job ended before it could run.
    NeverStarted,
}

// Views borrow validated fields and never serialize an entire worker report.
/// Public view of an enrolled device and the capacity it offers.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Node<'a> {
    /// Device ID used for targeting and placement.
    id: &'a str,
    /// Display name supplied for this device.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    /// Operating system of the host.
    #[serde(skip_serializing_if = "Option::is_none")]
    os: Option<&'a str>,
    /// CPU architecture of the host. Executors can differ.
    #[serde(skip_serializing_if = "Option::is_none")]
    arch: Option<&'a str>,
    /// Whether the hub considers the latest heartbeat healthy and fresh.
    online: bool,
    /// Last heartbeat time in Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    seen: Option<i64>,
    /// Outstanding stop confirmations that block new assignments.
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_stops: Option<u64>,
    /// Configured resource ceiling.
    budget: Capacity<'a>,
    /// Remaining capacity reported by the scheduler.
    available: Capacity<'a>,
    /// Separate feature and readiness reports for each runtime.
    executors: Vec<capabilities::Probe<'a>>,
}

/// Resource amounts for a device. Missing measurements stay absent.
#[derive(Serialize)]
struct Capacity<'a> {
    /// CPU cores, including fractional cores.
    #[serde(skip_serializing_if = "Option::is_none")]
    cpu: Option<&'a serde_json::Number>,
    /// Memory in GiB.
    #[serde(skip_serializing_if = "Option::is_none")]
    ram: Option<&'a serde_json::Number>,
    /// Disk space in GiB.
    #[serde(skip_serializing_if = "Option::is_none")]
    disk: Option<&'a serde_json::Number>,
}

impl<'a> From<&'a Value> for Node<'a> {
    fn from(d: &'a Value) -> Self {
        let capacity = |cpu: &str, ram: &str, disk: &str| Capacity {
            cpu: d[cpu].as_number(),
            ram: d[ram].as_number(),
            disk: d[disk].as_number(),
        };
        Self {
            id: s(&d["id"]),
            name: d["name"].as_str(),
            os: d["os"].as_str(),
            arch: d["arch"].as_str(),
            online: truth(&d["online"]),
            seen: d["seen"].as_i64(),
            pending_stops: d["pendingStops"].as_u64(),
            budget: capacity("cpu", "ram", "disk"),
            available: capacity("free", "ramFree", "diskFree"),
            executors: capabilities::inventory(d),
        }
    }
}

/// Public inventory of storage on a node.
#[derive(Serialize)]
struct VolumeView<'a> {
    /// Volume UUID referenced by JobSpec.volume_id.
    id: &'a VolumeId,
    /// Display name chosen when creating the volume.
    name: &'a str,
    /// Device that owns the files and reservation.
    node: &'a str,
    /// Latest provisioning state.
    status: VolumeStatus,
    /// Reserved disk space in GiB.
    disk: u64,
}

impl Job {
    fn observation(&self, available: bool, pending: bool, time: i64) -> Observed {
        let state = &self.state;
        let exec = state.execution.as_ref();
        if state.status == Status::Queued {
            return Observed::Queued;
        }
        if pending {
            return Observed::Unknown;
        }
        if state.ended.is_some() {
            if self.output.exit.is_some()
                || exec.is_some_and(|e| e.finished)
                || crate::integrations::confirmed_completion(self)
            {
                return Observed::Exited;
            }
            // Placement can be cancelled while waiting for the first offer.
            if state.placed_at.is_none()
                || (!state.delivered
                    && exec.is_none()
                    && self.placement.provider.is_none()
                    && (self.kind().in_workflow() || self.kind() == Kind::Runner)
                    && state.status == Status::Cancelled)
            {
                return Observed::NeverStarted;
            }
            return Observed::Unknown;
        }
        if !available {
            return Observed::Unknown;
        }
        if let Some(e) = exec {
            let last = e.observed_at.unwrap_or(e.offered_at);
            if scheduler::expired(true, age(time, last)) {
                return Observed::Unknown;
            }
            if e.running {
                return Observed::Running;
            }
            if e.observed_at.is_some() {
                return Observed::Acknowledged;
            }
        }
        Observed::Assigned
    }
}

impl Fleet {
    fn job_resource(&self, job: &Job, online: &HashSet<&str>, time: i64) -> Value {
        let node = job.placement.device.as_str();
        let pending = self.data["pendingStops"][node].get(&job.id).is_some();
        let desired = match job.state.status {
            Status::Running | Status::Queued => Desired::Run,
            _ => Desired::Stop,
        };
        let observed = job.observation(
            job.placement.provider.is_none()
                && online.contains(node)
                && !self.container_unreachable(job),
            pending,
            time,
        );
        let execution = job.state.execution.as_ref().map(|e| {
            json!({
                "id": e.ticket.id, "offeredAt": e.offered_at, "observedAt": e.observed_at
            })
        });
        json!({
            "id":job.id,"name":job.spec.name,"status":job.state.status,"desired":desired,"observed":observed,
            "node":(!node.is_empty()).then_some(node),"volume":job.volume_id(),"execution":execution,
            "stopPending":pending,"exit":job.output.exit,"endedAt":job.state.ended
        })
    }

    pub fn resources(&self) -> Value {
        let devices = self.devices();
        let nodes: Vec<_> = devices.iter().map(Node::from).collect();
        let online: HashSet<_> = nodes.iter().filter(|d| d.online).map(|d| d.id).collect();
        let services = self.service_inventory(&online);
        let mut volumes = Vec::new();
        for w in &self.volumes {
            volumes.push(VolumeView {
                id: &w.id,
                name: &w.name,
                node: &w.device,
                status: w.status,
                disk: w.disk,
            });
        }
        let time = now();
        let jobs: Vec<_> = self
            .jobs
            .iter()
            .map(|j| self.job_resource(j, &online, time))
            .collect();
        json!({"nodes":nodes,"jobs":jobs,"volumes":volumes,"services":services})
    }
}
#[test]
fn resource_projection_omits_grants_and_runtime_credentials() {
    let mut fleet = Fleet::new(
        json!({"pc":{"cpu":2,"ram":2,"disk":4,"repositoryIds":[7]}}),
        json!({"nodes":{"pc":{"seen":now(),"arch":"x64","capabilities":{
            "version":2,"secretJobs":["private-grant"],"sourceIds":[7],
            "guestLanes":{"7":["private-lane"]},"volumes":["private-volume"]}}},
            "serviceLeases":[{"id":"lease","device":"pc","alias":"db","spec":{"secret":"private-spec"}}]}),
    ).unwrap();
    fleet
        .endpoints
        .insert("lease".into(), json!({"token":"private-token","port":8080}));
    let mut job = Job::new();
    job.spec.command = Some("private-command".into());
    job.output.log = Some("private-log".into());
    job.state.execution = Some(crate::execution::Execution::offer());
    fleet.insert_job(job);
    let resources = fleet.resources();
    assert_eq!(resources["services"][0]["status"], "ready");
    assert!(resources["jobs"][0]["execution"]["id"].is_string());
    for private in [
        "private-",
        "revision",
        "sourceIds",
        "secretJobs",
        "guestLanes",
        "token",
    ] {
        assert!(!resources.to_string().contains(private), "{private}");
    }
}
