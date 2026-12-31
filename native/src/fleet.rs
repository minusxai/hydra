// Hub state machine. Checkpoint upgrades run once at the input boundary.
// Jobs become JSON for the database, dashboard and workers.
// Live endpoints and historical performance are deliberately out of band.
use crate::job::{Arch, Job, Kind, ProfileId, RunnerState, Status, VolumeId};
use crate::util::{
    age_ms as age, as_f64 as n, as_slice as arr, as_str as s, json_digest as digest,
    merge_object as merge, new_id as uuid, now_ms as now, num, truthy as truth,
    valid_hex_lower as valid_hex, valid_text as text,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

mod allocation;
mod cache;
mod capabilities;
use capabilities::{arch, engine_ready, mismatch, platform_matches};
mod lease;
mod persistent;
pub(crate) mod upgrade;
use persistent::Reservation;
mod state;
use lease::ServiceLease;
pub use state::Snapshot;
use state::{NodeReport, Volume, VolumeStatus};
use std::collections::BTreeMap;
mod report;
mod resources;
mod service;
mod services;
#[cfg(test)]
mod tests;
mod workflow;
pub use allocation::identity;
use allocation::*;
use cache::*;
use services::*;
pub use workflow::trim;
use workflow::*;

fn or<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if a.is_null() {
        b
    } else {
        a
    }
}
fn val(v: &Value, default: f64) -> f64 {
    v.as_f64().unwrap_or(default)
}
fn entries(v: &Value) -> impl Iterator<Item = (&String, &Value)> {
    v.as_object().into_iter().flatten()
}
fn list(v: &mut Value) -> &mut Vec<Value> {
    if !v.is_array() {
        *v = json!([])
    }
    v.as_array_mut().unwrap()
}
fn pick(v: &Value, keys: &str) -> Value {
    let mut out = json!({});
    for k in keys.split_whitespace() {
        if let Some(x) = v.get(k) {
            out[k] = x.clone()
        }
    }
    out
}
fn remove(v: &mut Value, keys: &str) {
    if let Some(obj) = v.as_object_mut() {
        for k in keys.split_whitespace() {
            obj.shift_remove(k);
        }
    }
}
fn exclusive_job(j: &Job) -> bool {
    j.macos() || j.kind().owns_device()
}
fn blocks(j: &Job, allow_idle: bool) -> bool {
    scheduler::blocks_reservation(scheduler::ReservationBlockInput {
        active: j.active(),
        runner: j.kind() == Kind::Runner,
        idle: j.listener.runner_state == Some(RunnerState::Idle),
        allow_idle: allow_idle && !exclusive_job(j),
        cancelling: j.state.status == Status::Cancelling,
    })
}
// Older hubs also tracked jobs that other programs ran. Nothing reports on
// those any more, so end what an upgrade finds still open.
fn end_retired(data: &mut Value) {
    const RETIRED: [&str; 5] = ["external", "managed", "lease", "nativePr", "nativeMain"];
    for kind in ["jobs", "workflows"] {
        for item in list(&mut data[kind])
            .iter_mut()
            .filter(|item| !truth(&item["ended"]) && RETIRED.iter().any(|key| truth(&item[*key])))
        {
            merge(
                item,
                json!({"status":"interrupted","ended":now(),"error":"Hydra no longer runs this kind of job"}),
            );
        }
    }
}
fn integer(v: &Value) -> bool {
    v.as_u64().is_some_and(|v| v <= 9007199254740991)
}
fn positive(v: &Value) -> bool {
    integer(v) && n(v) > 0.
}
/// A provider advertises bounded capacity and an eligibility predicate.
/// The scheduler owns the slot count. Remote calls happen after commit.
#[derive(Clone)]
pub(crate) struct Overflow {
    /// Provider ID recorded on remote placements.
    pub id: &'static str,
    /// Architecture available to jobs using this provider.
    pub arch: Arch,
    /// Maximum concurrent assignments.
    pub slots: u32,
    /// Provider eligibility check run before reserving a slot.
    pub accepts: std::sync::Arc<dyn Fn(&Job) -> bool + Send + Sync>,
}

#[derive(Clone)]
pub struct Fleet {
    config: Value,
    nodes: BTreeMap<String, NodeReport>,
    volumes: Vec<Volume>,
    persistent: Vec<Reservation>,
    leases: Vec<ServiceLease>,
    /// Workflow DAGs, cache policy and outstanding stop requests.
    data: Value,
    /// Newest first.
    jobs: Vec<Job>,
    pub(crate) overflow: Option<Overflow>,
    learning: HashMap<String, Value>,
    endpoints: HashMap<String, Value>,
    started: i64,
}
impl Fleet {
    pub fn new(config: Value, mut data: Value) -> Result<Self> {
        if !data.is_object() {
            data = json!({})
        }
        upgrade::checkpoint(&mut data)?;
        let mut take = |key: &str, default: Value| {
            data.as_object_mut()
                .unwrap()
                .shift_remove(key)
                .unwrap_or(default)
        };
        let nodes =
            serde_json::from_value(take("nodes", json!({}))).context("Invalid node reports")?;
        let volumes = serde_json::from_value(take("volumes", json!([])))
            .context("Invalid volume reservations")?;
        let persistent = serde_json::from_value(take("persistent", json!([])))
            .context("Invalid persistent service reservations")?;
        let leases =
            lease::restore(take("serviceLeases", json!([]))).context("Invalid service leases")?;
        for k in ["workflows", "jobs"] {
            list(&mut data[k]);
        }
        end_retired(&mut data);
        let jobs = arr(&data["jobs"])
            .iter()
            .enumerate()
            .filter_map(|(index, row)| Job::restore(index, row).transpose())
            .collect::<Result<_>>()?;
        remove(&mut data, "jobs");
        Ok(Self {
            config,
            data,
            jobs,
            nodes,
            volumes,
            persistent,
            leases,
            overflow: None,
            learning: HashMap::new(),
            endpoints: HashMap::new(),
            started: now(),
        })
    }
    pub(crate) fn checkpoint_mut(
        &mut self,
    ) -> (&mut Value, &mut Vec<Job>, &mut HashMap<String, Value>) {
        (&mut self.data, &mut self.jobs, &mut self.learning)
    }
    #[cfg(test)]
    pub(crate) fn data_mut(&mut self) -> &mut Value {
        &mut self.data
    }
    #[cfg(test)]
    pub(crate) fn learning(&self) -> &HashMap<String, Value> {
        &self.learning
    }
    pub fn device_has_service(&self, device_id: &str) -> bool {
        self.leases.iter().any(|l| l.device == device_id)
            || self.persistent.iter().any(|p| p.node == device_id)
    }
    pub fn jobs(&self) -> &[Job] {
        &self.jobs
    }
    pub(crate) fn jobs_mut(&mut self) -> &mut Vec<Job> {
        &mut self.jobs
    }
    pub fn job(&self, id: &str) -> Option<&Job> {
        self.jobs.iter().find(|j| j.id == id)
    }
    pub fn job_mut(&mut self, id: &str) -> Result<&mut Job> {
        self.jobs
            .iter_mut()
            .find(|j| j.id == id)
            .context("Unknown assignment")
    }
    pub fn insert_job(&mut self, job: Job) {
        self.jobs.insert(0, job);
    }
    pub fn workflows(&self) -> &[Value] {
        arr(&self.data["workflows"])
    }
    pub fn workflow_by_id(&self, id: &Value) -> Option<&Value> {
        arr(&self.data["workflows"]).iter().find(|w| w["id"] == *id)
    }
    pub fn workflow_mut(&mut self, id: &Value) -> Result<&mut Value> {
        list(&mut self.data["workflows"])
            .iter_mut()
            .find(|w| w["id"] == *id)
            .context("Unknown assignment")
    }
    pub fn workflows_mut(&mut self) -> Result<&mut Vec<Value>> {
        self.data["workflows"]
            .as_array_mut()
            .context("Malformed workflow list")
    }
    pub fn workflow_at_mut(&mut self, index: usize) -> Option<&mut Value> {
        list(&mut self.data["workflows"]).get_mut(index)
    }
    pub fn active_workflow_is_cancellable(&self, id: &str) -> bool {
        arr(&self.data["workflows"])
            .iter()
            .any(|w| w["id"] == id && w["ended"].is_null() && w["status"] != "cancelling")
    }
    pub(crate) fn enrolled(&self, id: &str) -> bool {
        self.config.get(id).is_some()
    }
    pub fn devices(&self) -> Vec<Value> {
        entries(&self.config)
            .filter_map(|(id, _)| self.device(id).ok())
            .collect()
    }
    pub fn device(&self, id: &str) -> Result<Value> {
        let cfg = self
            .config
            .get(id)
            .ok_or_else(|| anyhow!("Unknown device"))?;
        let node = self.nodes.get(id);
        let mut d = pick(cfg, "cpu ram disk name guest");
        d["id"] = json!(id);
        if let Some(report) = node {
            merge(&mut d, json!(report));
        }
        let seen = node.and_then(|n| n.seen);
        d["online"] = json!(scheduler::distributed::node_online(
            seen.is_some(),
            seen.map_or(0, |ms| age(now(), ms)),
            truth(&d["error"]),
        ));
        let pending = entries(&self.data["pendingStops"][id]).count();
        if pending > 0 {
            d["pendingStops"] = json!(pending);
            d["online"] = json!(false);
        }
        d["inferenceOnly"] = json!(truth(&cfg["inferenceOwner"]) || cfg["inferenceOnly"] == true);
        if truth(&d["cache"]) {
            d["cachePolicy"] = policy_summary(&policy(&self.data, id))
        }
        let (mut ram, mut disk) = (n(&d["ram"]), n(&d["disk"]));
        let (mut reserved, mut service, mut gpu) = (0., 0., 0.);
        for w in self.volumes.iter().filter(|w| w.device == id) {
            disk -= w.disk as f64;
        }
        for svc in self.services().filter(|svc| svc.node == id && svc.reserved) {
            let budget = svc.budget;
            match svc.lifetime {
                service::Lifetime::Persistent { .. } => reserved += f64::from(budget.cpu),
                service::Lifetime::OnDemand { .. } => service += f64::from(budget.cpu),
            }
            ram -= f64::from(budget.ram);
            disk -= f64::from(budget.disk);
            gpu += f64::from(budget.gpu_memory);
        }
        let mut used: f64 = self.reservations(id).map(Reservation::charged_cpu).sum();
        let mut free = n(&d["cpu"]) - reserved - service;
        let mut lendable = reserved - used;
        used += service;
        let (mut guest_busy, mut exclusive, mut borrowed) = (false, false, 0.);
        for j in self
            .jobs
            .iter()
            .filter(|j| j.placement.on_node(id) && j.active())
        {
            exclusive |= exclusive_job(j);
            let need = j.load();
            disk -= need.disk;
            if j.macos() && truth(&d["guest"]) {
                guest_busy = true;
                continue;
            }
            ram -= need.ram;
            gpu += f64::from(j.spec.constraints.resources().gpu_memory.unwrap_or(0));
            let services = j.spec.budget.service_cpu.unwrap_or(0.);
            service += services;
            let load = charged_job_cpu(&d, j);
            let borrow = (load - free).max(0.);
            free = (free - load).max(0.);
            used += load;
            borrowed += borrow;
            lendable = (lendable - borrow).max(0.);
        }
        merge(
            &mut d,
            json!({"reserved":num(reserved),"used":num(used),"serviceCpu":num(service),"gpuReserved":num(gpu),"free":num(free),"lendable":num(lendable),"borrowed":num(borrowed),"ramFree":num(ram),"diskFree":num(disk),"guestBusy":guest_busy,"exclusive":exclusive}),
        );
        Ok(d)
    }
    pub fn state(&self) -> Value {
        let mut out = json!({});
        for (k, v) in entries(&self.data) {
            if !matches!(
                k.as_str(),
                "nodes" | "cachePolicies" | "serviceLeases" | "pendingStops"
            ) {
                out[k] = v.clone()
            }
        }
        out["jobs"] = self.jobs.iter().map(Job::to_json).collect();
        out["devices"] = Value::Array(self.devices());
        out["hostedEnabled"] = json!(self.overflow.as_ref().is_some_and(|p| p.slots > 0));
        out["volumes"] = json!(self.volumes);
        let online = arr(&out["devices"])
            .iter()
            .filter(|d| d["online"] == true)
            .map(|d| s(&d["id"]))
            .collect();
        out["services"] = json!(self.service_inventory(&online));
        out
    }
    fn container_unreachable(&self, j: &Job) -> bool {
        j.state.delivered
            && j.needs_containers()
            && self
                .nodes
                .get(&j.placement.device)
                .is_some_and(|node| node.engine_down)
    }
    fn blocks(&self, j: &Job, allow_idle: bool) -> bool {
        blocks(j, allow_idle && !self.container_unreachable(j))
    }
    pub fn busy(&self, id: &str, allow_idle: bool) -> bool {
        if entries(&self.data["pendingStops"][id]).next().is_some() {
            return true;
        }
        self.jobs
            .iter()
            .any(|j| j.placement.on_node(id) && self.blocks(j, allow_idle))
    }
    pub fn can_reserve(&self, d: &Value, allow_idle: bool) -> bool {
        scheduler::host_available(
            truth(&d["online"]),
            !truth(&d["inferenceOnly"]),
            !truth(&d["gpuReserved"]),
            ["free", "ramFree", "diskFree"]
                .iter()
                .all(|k| n(&d[*k]) >= 1.),
            truth(&d["exclusive"]) || self.busy(s(&d["id"]), allow_idle),
        )
    }
    fn reserve(&mut self, d: &Value, profile: ProfileId, name: Option<&str>) -> Result<Value> {
        ensure!(self.can_reserve(d, true), "Device busy or unavailable");
        let j = Job::new();
        self.insert_job(Job {
            placement: crate::job::Placement {
                device: s(&d["id"]).to_owned(),
                limit: d["free"].as_f64(),
                ..j.placement
            },
            spec: crate::job::JobSpec {
                name: name.map(str::to_owned),
                command: Some("Device profile".into()),
                profile: Some(profile),
                budget: crate::job::Budget {
                    cpu: d["free"].as_f64(),
                    ram: d["ramFree"].as_f64(),
                    ..Default::default()
                },
                ..j.spec
            },
            state: crate::job::Lifecycle {
                placed_at: j.state.created,
                status: Status::Running,
                attempt: Some(1),
                ..j.state
            },
            ..j
        });
        Ok(self.jobs[0].to_json())
    }
    fn create(&mut self, b: &Value) -> Result<Value> {
        let d = self.device(s(&b["device"]))?;
        ensure!(
            !truth(&d["inferenceOnly"]) && truth(&d["online"]) && !truth(&d["exclusive"]),
            "Device unavailable"
        );
        ensure!(
            d["volumeVersion"] == 1 && capabilities::container_ready(&d),
            "Volume support requires an updated worker with Docker"
        );
        let name = s(&b["name"]).trim();
        ensure!(
            text(name, 64) && !self.volumes.iter().any(|w| w.name == name),
            "Choose a unique volume name"
        );
        let as_u32 = |v: &Value| {
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or_default()
        };
        ensure!(
            b.get("cpu").is_none() && b.get("ram").is_none(),
            "Set CPU and RAM on jobs or services"
        );
        ensure!(
            scheduler::volume_admit(scheduler::VolumeAdmitInput {
                online: truth(&d["online"]),
                compute: !truth(&d["inferenceOnly"]),
                exclusive: truth(&d["exclusive"]),
                disk: as_u32(&b["disk"]),
                available_disk: as_u32(&d["diskFree"]),
            }),
            "Insufficient capacity"
        );
        let volume = Volume {
            id: VolumeId::new(),
            name: name.to_owned(),
            device: s(&b["device"]).to_owned(),
            status: VolumeStatus::Creating,
            disk: u64::from(as_u32(&b["disk"])),
            error: None,
        };
        let out = json!(volume);
        self.volumes.push(volume);
        self.place();
        Ok(out)
    }
    fn remove_volume(&mut self, id: &str) -> Result<()> {
        let w = self.volumes.iter_mut().find(|w| w.id.as_str() == id);
        let has_service = self
            .persistent
            .iter()
            .any(|p| p.request.volume.as_str() == id);
        let has_open_job =
            self.jobs.iter().any(|j| {
                j.volume_id().map(VolumeId::as_str) == Some(id) && j.state.ended.is_none()
            }) || entries(&self.data["pendingStops"])
                .any(|(_, stops)| entries(stops).any(|(_, stop)| stop["volume"] == id));
        if !scheduler::distributed::can_remove_volume(w.is_some(), has_service, has_open_job) {
            ensure!(w.is_some(), "Unknown volume");
            ensure!(!has_service, "Stop the service before deleting its volume");
            bail!("Finish or cancel jobs first");
        }
        let volume = w.context("Unknown volume")?;
        volume.status = VolumeStatus::Deleting;
        volume.error = None;
        Ok(())
    }
    fn submit(&mut self, b: &Value) -> Result<Value> {
        ensure!(
            text(s(&b["command"]), 8192),
            "Enter a command up to 8192 characters"
        );
        ensure!(
            b.get("workspace").is_none()
                && ["volume", "device"]
                    .iter()
                    .all(|k| b.get(*k).is_none_or(Value::is_string)),
            "Invalid target"
        );
        let mut device = s(&b["device"]).to_owned();
        let volume_id = match s(&b["volume"]) {
            "" => None,
            id => {
                let volume = self
                    .volumes
                    .iter()
                    .find(|v| {
                        v.id.as_str() == id
                            && v.status == VolumeStatus::Ready
                            && (device.is_empty() || v.device == device)
                    })
                    .context("Volume unavailable")?;
                device = volume.device.clone();
                Some(volume.id.clone())
            }
        };
        let cpu = b.get("cpu").cloned().unwrap_or(json!(1));
        let ram = b.get("ram").cloned().unwrap_or(json!(1));
        ensure!(
            positive(&cpu)
                && positive(&ram)
                && self.devices().iter().any(|d| !truth(&d["inferenceOnly"])
                    && (device.is_empty() || d["id"] == device)
                    && n(&d["cpu"]) >= n(&cpu)
                    && n(&d["ram"]) >= n(&ram)),
            "No single device fits"
        );
        let name = s(&b["name"]).trim();
        let mut job = Job::new();
        job.placement.device = device;
        job.spec = crate::job::JobSpec {
            name: Some(if text(name, 64) { name } else { "Shell job" }.to_owned()),
            command: b["command"].as_str().map(str::to_owned),
            volume_id,
            budget: crate::job::Budget {
                cpu: cpu.as_f64(),
                ram: ram.as_f64(),
                ..Default::default()
            },
            ..Default::default()
        };
        self.insert_job(job);
        self.place();
        Ok(self.jobs[0].to_json())
    }
    pub fn cancel_workflow(&mut self, id: &str) -> Result<()> {
        let run = list(&mut self.data["workflows"])
            .iter_mut()
            .find(|r| r["id"] == id && !truth(&r["ended"]))
            .ok_or_else(|| anyhow!("Workflow is no longer active"))?;
        run["status"] = json!("cancelling");
        for j in self
            .jobs
            .iter_mut()
            .filter(|j| j.spec.step.workflow.as_deref() == Some(id) && j.state.ended.is_none())
        {
            if scheduler::cancel_now(j.state.status == Status::Queued, true, j.state.delivered) {
                j.end(Status::Cancelled, now())
            } else {
                j.state.status = Status::Cancelling
            }
        }
        self.place();
        Ok(())
    }
    pub fn cancel(&mut self, id: &str) -> Result<()> {
        let j = self
            .jobs
            .iter_mut()
            .find(|j| j.id == id && matches!(j.state.status, Status::Queued | Status::Running))
            .ok_or_else(|| anyhow!("Job is no longer active"))?;
        let kind = j.kind();
        match scheduler::distributed::cancel_job_decision(scheduler::distributed::CancelJobInput {
            queued: j.state.status == Status::Queued,
            running: j.state.status == Status::Running,
            protected: kind == Kind::Profile,
            is_workflow: kind.in_workflow(),
            delivered: j.state.delivered,
        }) {
            scheduler::distributed::CancelDecision::Reject => {
                bail!("A device profile can only be stopped on its device")
            }
            scheduler::distributed::CancelDecision::CancelNow => {
                j.end(Status::Cancelled, now());
                self.place()
            }
            scheduler::distributed::CancelDecision::MarkCancelling => {
                j.state.status = Status::Cancelling
            }
        }
        Ok(())
    }
    pub fn call(&mut self, action: &str, body: Value) -> Result<Value> {
        let id = s(&body["id"]);
        match action {
            "create" => return self.create(&body),
            "remove" => self.remove_volume(id)?,
            "submit" => return self.submit(&body),
            "workflow" => return self.workflow(body["plan"].clone(), id),
            "cancelWorkflow" => self.cancel_workflow(id)?,
            "cancel" => self.cancel(id)?,
            "report" => return self.report(id, &body["body"], s(&body["address"])),
            "expire" => return Ok(json!(self.expire(now())?)),
            "place" => self.place(),
            "manageCache" => return self.manage_cache(&body),
            "profile" => {
                let d = self.device(s(&body["device"]))?;
                let profile = or(&body["profile"], &body["id"]);
                let approved = arr(&d["profiles"])
                    .iter()
                    .find(|p| p["id"] == *profile && truth(&d["online"]))
                    .context("Unavailable profile")?;
                let id = ProfileId::try_from(s(profile).to_owned())
                    .map_err(|_| anyhow!("Unavailable profile"))?;
                return self.reserve(&d, id, approved["name"].as_str());
            }
            _ => bail!("Unknown fleet action"),
        }
        Ok(Value::Null)
    }
}

#[cfg(test)]
mod regressions;
