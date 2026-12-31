// Build complete DAGs before committing any job. Dependency advancement uses
// immutable keys, so fan-in and failure propagation are independent of order.
use super::*;
use std::borrow::Borrow;

/// Forget old finished work. The archive keeps it.
pub fn trim<J: Borrow<Job>>(data: &mut Value, jobs: &mut Vec<J>) {
    let mut count = 0;
    let mut keep = HashSet::new();
    list(&mut data["workflows"]).retain(|r| {
        let id = s(&r["id"]);
        if truth(&r["ended"]) {
            count += arr(&r["jobs"]).len().max(1);
            // Whoever reports the result still has to read a run that just ended.
            if count > 200 && age(now(), r["ended"].as_i64().unwrap_or(0)) > 600_000 {
                return false;
            }
        }
        keep.insert(id.to_string());
        true
    });
    let mut finished = 0;
    jobs.retain(|j| {
        let j = j.borrow();
        if let Some(run) = &j.spec.step.workflow {
            return keep.contains(run);
        }
        if j.state.ended.is_some() {
            finished += 1;
            return finished <= 100;
        }
        true
    });
}

fn exclusions(devices: &[Value], j: &Job) -> String {
    devices
        .iter()
        .filter(|d| {
            !truth(&d["inferenceOnly"]) && j.allows(s(&d["id"])) && d["workflowVersion"] == 1
        })
        .filter_map(|d| mismatch(d, j).map(|reason| format!("{} — {reason}", s(&d["id"]))))
        .collect::<Vec<_>>()
        .join(" · ")
}
fn secrets(cap: &Value, j: &Job) -> bool {
    let mut seen = HashSet::new();
    (1..=16).contains(&j.spec.environment.secrets.len())
        && j.spec.environment.secrets.iter().all(|name| {
            !name.is_empty()
                && name.len() <= 64
                && seen.insert(name)
                && name.bytes().enumerate().all(|(i, b)| {
                    b == b'_' || b.is_ascii_uppercase() || i > 0 && b.is_ascii_digit()
                })
                && {
                    let hash = digest(&json!([
                        j.source.source_id,
                        j.source.repo,
                        j.source.workflow_path,
                        j.spec.step.key,
                        name
                    ]));
                    arr(&cap["secretJobs"]).iter().any(|k| *k == hash)
                }
        })
}
pub(super) fn compatible(d: &Value, j: &Job) -> bool {
    if mismatch(d, j).is_some() || !j.spec.environment.caches.is_empty() && !truth(&d["cache"]) {
        return false;
    }
    let has = |ids: &Value, id: Option<u64>| id.is_some_and(|id| arr(ids).iter().any(|v| *v == id));
    if j.kind() == Kind::Lane {
        return has(&d["repositoryIds"], j.source.repo_id);
    }
    let cap = &d["capabilities"];
    if let Some(lane) = &j.spec.step.lane {
        let source = j.source.source_id.unwrap_or_default().to_string();
        if !arr(&cap["guestLanes"][source]).iter().any(|v| v == lane) {
            return false;
        }
    }
    if !j.spec.environment.secrets.is_empty() && !secrets(cap, j) {
        return false;
    }
    if j.source.checkout == Some(true)
        && (cap["version"] != 2 || !has(&cap["sourceIds"], j.source.source_id))
    {
        return false;
    }
    if j.spec.environment.image.is_some() {
        let source = j.source.source_id.unwrap_or_default().to_string();
        let trust = crate::services::trust(j.source.event.as_deref().unwrap_or(""));
        if !arr(&cap["imageBuilds"][source]).iter().any(|v| v == trust) {
            return false;
        }
    }
    if !platform_matches(d, j) {
        return false;
    }
    storage(
        d,
        j.spec
            .environment
            .volumes
            .iter()
            .flatten()
            .map(String::as_str),
    ) && j.spec.environment.services().all(|(_, svc)| {
        if svc.native() {
            truth(&cap["transport"])
        } else {
            storage(d, volumes(svc))
        }
    }) && d["workflowVersion"] == 1
        && j.allows(s(&d["id"]))
}
fn fits(devices: &[Value], j: &Job) -> bool {
    devices.iter().any(|d| fits_on(devices, d, j))
}
fn fits_on(devices: &[Value], d: &Value, j: &Job) -> bool {
    let need = j.load();
    let budget = if j.macos() && truth(&d["guest"]) {
        &d["guest"]
    } else {
        d
    };
    compatible(d, j)
        && n(&budget["cpu"]) >= need.cpu
        && n(&budget["ram"]) >= need.ram
        && n(&d["disk"]) >= need.disk
        && plan(devices, j, d, None).is_some()
}

fn advance(data: &mut Value, jobs: &mut [Job]) -> HashSet<String> {
    let mut ready = HashSet::new();
    let ids: HashMap<_, _> = jobs
        .iter()
        .enumerate()
        .map(|(i, j)| (j.id.clone(), i))
        .collect();
    for k in 0..arr(&data["workflows"]).len() {
        let run = &data["workflows"][k];
        if truth(&run["ended"]) {
            continue;
        }
        let indices: Vec<usize> = arr(&run["jobs"])
            .iter()
            .filter_map(|id| ids.get(s(id)).copied())
            .collect();
        // Nobody knows how a job ended that could not be read back at startup.
        let lost = indices.len() < arr(&run["jobs"]).len();
        let keys: HashMap<_, _> = indices
            .iter()
            .map(|i| (jobs[*i].spec.step.key.clone().unwrap_or_default(), *i))
            .collect();
        // A newly skipped parent can invalidate a child that appeared earlier.
        loop {
            let mut changed = false;
            for &i in &indices {
                let job = &jobs[i];
                if job.state.status != Status::Queued {
                    continue;
                }
                let (mut failed, mut passed) = (false, true);
                for key in job.spec.step.needs.iter().flatten() {
                    let parent = keys.get(key).map(|i| &jobs[*i]);
                    let succeeded = parent.is_some_and(|p| p.state.status == Status::Succeeded);
                    failed |= !succeeded && parent.is_none_or(|p| p.state.ended.is_some());
                    passed &= succeeded;
                }
                match scheduler::dag_step(failed, passed, job.spec.step.wait_for_main) {
                    1 => {
                        ready.insert(job.id.clone());
                    }
                    2 => {
                        jobs[i].end(Status::Skipped, now());
                        changed = true
                    }
                    _ => {}
                }
            }
            if !changed {
                break;
            }
        }
        let mut cells = indices.iter().map(|i| &jobs[*i]);
        let finished = cells.clone().all(|j| j.state.ended.is_some());
        let code = scheduler::workflow_state(
            finished,
            lost || cells
                .clone()
                .any(|j| matches!(j.state.status, Status::Failed | Status::Interrupted)),
            cells.clone().any(|j| j.state.status == Status::Cancelled),
            data["workflows"][k]["status"] == "cancelling",
            cells.any(|j| j.state.placed_at.is_some()),
        );
        data["workflows"][k]["status"] = json!(Status::from_kernel(code));
        if finished {
            data["workflows"][k]["ended"] = json!(now())
        }
    }
    ready
}

/// Host CPU demand that cannot be throttled or satisfied by borrowing idle
/// persistent service CPU.
fn permanent_cpu(j: &Job) -> f64 {
    if j.needs_containers() {
        j.spec.budget.service_cpu.unwrap_or(0.)
    } else {
        j.load().cpu
    }
}

/// A requested limit cannot be enforced while Docker is unreachable. A
/// delivered job may still use its full CPU budget alongside its sidecars.
pub(super) fn charged_job_cpu(d: &Value, j: &Job) -> f64 {
    let load = j.load();
    if j.needs_containers() && !(j.state.delivered && d["engineDown"] == true) {
        j.placement.limit.map_or(load.cpu, |limit| {
            limit + j.spec.budget.service_cpu.unwrap_or(0.)
        })
    } else {
        load.cpu
    }
}

impl Fleet {
    pub fn can_host(&self, j: &Job) -> bool {
        self.overflow.as_ref().is_some_and(|p| {
            p.slots > 0
                && j.spec.constraints.os != Some(crate::job::Os::Windows)
                && j.spec.constraints.local_only != Some(true)
                && j.allows(p.id)
                && j.required_arch()
                    .is_ok_and(|a| a.is_none_or(|a| a == p.arch))
                && (p.accepts)(j)
        })
    }
    fn overflow_slot(&self, j: &Job) -> Option<Value> {
        let provider = self.overflow.as_ref()?;
        let used = self
            .jobs
            .iter()
            .filter(|o| o.placement.provider.as_deref() == Some(provider.id) && o.active())
            .count() as u32;
        let workflow = j.kind().in_workflow();
        scheduler::distributed::hosted_slot_available(
            workflow,
            workflow && self.can_host(j),
            used,
            provider.slots,
        )
        .then(|| json!({"id":provider.id,"provider":provider.id,"arch":provider.arch,"free":j.spec.budget.cpu}))
    }
    pub fn repository(&mut self, row: Value) -> Result<Value> {
        let label = if row["event"] == "push" {
            "main".into()
        } else {
            format!("PR #{}", row["number"])
        };
        let name = format!(
            "{} · {} · {}",
            s(&row["repo"]),
            label,
            s(&row["sha"]).chars().take(8).collect::<String>()
        );
        let jobs:Vec<_>=arr(&row["lanes"]).iter().map(|lane|{
     let mut j=pick(&row,"repo repoId event number sha base merge");
     merge(&mut j,json!({"lane":lane,"key":lane,"name":format!("{} · {}",name,s(lane)),"command":format!("Repository check · {}",s(lane)),"needs":[],"services":{},"cpu":2,"ram":2}));
     j
   }).collect();
        self.workflow(json!({"name":name,"jobs":jobs}), s(&row["id"]))
    }
    pub fn workflow(&mut self, plan: Value, id: &str) -> Result<Value> {
        let id = if id.is_empty() { uuid() } else { id.to_owned() };
        if let Some(old) = arr(&self.data["workflows"]).iter().find(|r| r["id"] == id) {
            return Ok(old.clone());
        }
        let devices = self.devices();
        let time = now();
        let mut jobs = Vec::new();
        let mut ids = Vec::new();
        for spec in arr(&plan["jobs"]) {
            let mut row = spec.clone();
            merge(&mut row, json!({"id":uuid(),"status":Status::Queued}));
            let mut j = Job::from_json(&row)?;
            j.spec.step.workflow = Some(id.clone());
            j.spec.constraints.target = Some(std::mem::take(&mut j.placement.device));
            ensure!(
                j.volume_id().is_none(),
                "Use configured named mounts in workflows"
            );
            let mut disk = f64::from(j.spec.constraints.resources().disk.unwrap_or(1));
            let (mut cpu, mut ram) = (0., 0.);
            for (_, svc) in j
                .spec
                .environment
                .services()
                .filter(|(_, svc)| !svc.native())
            {
                let r = svc.resources();
                cpu += f64::from(r.cpu.unwrap_or(1));
                ram += f64::from(r.ram.unwrap_or(1));
                disk += f64::from(r.disk.unwrap_or(0));
            }
            j.spec.budget.service_cpu = Some(cpu);
            j.spec.budget.service_ram = Some(ram);
            j.spec.budget.disk = Some(disk);
            j.enqueue(time);
            ensure!(
                j.kind() == Kind::Lane || self.can_host(&j) || fits(&devices, &j),
                "No workflow client fits {} including services. Check device, architecture and budget. {}",
                j.spec.step.key.as_deref().unwrap_or(""),
                exclusions(&devices, &j)
            );
            ids.push(j.id.clone());
            jobs.push(j)
        }
        self.jobs.splice(..0, jobs.into_iter().rev());
        list(&mut self.data["workflows"]).insert(
            0,
            json!({"id":id,"name":plan["name"],"created":time,"status":"queued","jobs":ids}),
        );
        self.place();
        Ok(self.data["workflows"][0].clone())
    }
    fn unthrottled_host_cpu(&self, d: &Value) -> f64 {
        let id = s(&d["id"]);
        let guest_vm = truth(&d["guest"]);
        self.jobs
            .iter()
            .filter(|j| {
                j.placement.on_node(id)
                    && j.active()
                    && !(j.macos() && guest_vm)
                    && !j.needs_containers()
            })
            .map(|j| j.spec.budget.cpu.unwrap_or(0.))
            .sum()
    }

    fn permanent_free(&self, d: &Value) -> f64 {
        (n(&d["cpu"]) - n(&d["reserved"]) - n(&d["serviceCpu"]) - self.unthrottled_host_cpu(d))
            .max(0.)
    }

    fn recompute_cpu_limits(&mut self) {
        for d in self.devices() {
            let id = s(&d["id"]);
            let guest_vm = truth(&d["guest"]);
            let active_host =
                |j: &Job| j.placement.on_node(id) && j.active() && !(j.macos() && guest_vm);
            let fixed = n(&d["serviceCpu"]) + self.unthrottled_host_cpu(&d);
            let charged: f64 = self.reservations(id).map(Reservation::charged_cpu).sum();
            let mut spare = (n(&d["cpu"]) - n(&d["reserved"]) - fixed).max(0.);
            let mut total = (n(&d["cpu"]) - charged - fixed).max(0.);
            for j in self.jobs.iter_mut().rev().filter(|j| active_host(j)) {
                if !j.needs_containers() {
                    j.placement.limit = j.spec.budget.cpu;
                    j.placement.borrowed = Some(0.);
                    continue;
                }
                let limit = throttle(j.spec.budget.cpu.unwrap_or(0.), total);
                j.placement.limit = Some(limit);
                total = (total - limit).max(0.);
                j.placement.borrowed = Some((limit - spare).max(0.));
                spare = (spare - limit).max(0.);
            }
        }
    }

    fn eligible_devices<'a>(
        &self,
        devices: &'a [Value],
        j: &Job,
        guest: bool,
    ) -> (Vec<&'a Value>, bool) {
        let mut blocked = false;
        let mut options: Vec<_> = devices
            .iter()
            .filter(|d| {
                if truth(&d["inferenceOnly"])
                    || !truth(&d["online"])
                    || !j.placement.device.is_empty() && d["id"] != j.placement.device
                    || j.volume_id().is_some() && d["volumeVersion"] != 1
                    || !engine_ready(d, j)
                    || self.guest_taken(d, j)
                {
                    return false;
                }
                if j.kind() != Kind::Lane {
                    return !truth(&d["exclusive"]);
                }
                let busy: Vec<_> = self
                    .jobs
                    .iter()
                    .filter(|o| {
                        o.placement.on_node(s(&d["id"]))
                            && (self.blocks(o, true) || o.active() && o.macos())
                    })
                    .collect();
                blocked |= compatible(d, j) && busy.iter().any(|o| o.kind() == Kind::Runner);
                scheduler::repo_slot(
                    !truth(&d["gpuReserved"]),
                    n(&d["free"]) >= j.spec.budget.cpu.unwrap_or(0.),
                    busy.iter()
                        .any(|o| o.spec.step.workflow != j.spec.step.workflow),
                    busy.len() as u32,
                )
            })
            .collect();
        if !guest {
            options.sort_by(|a, b| {
                warmth(b, j)
                    .cmp(&warmth(a, j))
                    .then_with(|| n(&b["free"]).total_cmp(&n(&a["free"])))
                    .then_with(|| n(&a["used"]).total_cmp(&n(&b["used"])))
            });
        }
        (options, blocked)
    }

    fn evaluate_candidates<'a>(
        &self,
        devices: &'a [Value],
        options: &[&'a Value],
        j: &Job,
        workflow: bool,
        guest: bool,
    ) -> (Vec<Candidate<'a>>, bool) {
        let need = j.load();
        let fixed_need = if guest { 0. } else { permanent_cpu(j) };
        let mut pending_service = false;
        let mut candidates = Vec::new();
        let Ok(required) = j.required_arch() else {
            return (candidates, false);
        };
        for &d in options {
            let Some(args) = admit(
                d,
                f64::from(j.spec.constraints.resources().gpu_memory.unwrap_or(0)),
                (required, arch(d, j)),
                true,
                !guest || self.can_reserve(d, true),
                !workflow || compatible(d, j),
                [
                    need.cpu,
                    if guest {
                        n(or(&d["guest"]["cpu"], &d["free"]))
                    } else {
                        n(&d["cpu"]) - n(&d["used"])
                    }
                    .floor(),
                    fixed_need,
                    if guest {
                        0.
                    } else {
                        self.permanent_free(d).floor()
                    },
                    need.ram,
                    if guest {
                        n(or(&d["guest"]["ram"], &d["ramFree"]))
                    } else {
                        n(&d["ramFree"])
                    },
                    need.disk,
                    n(&d["diskFree"]),
                ],
            ) else {
                continue;
            };
            if let Some(services) = plan(devices, j, d, Some(&self.leases)) {
                candidates.push(Candidate { d, args, services })
            } else {
                pending_service = true
            }
        }
        (candidates, pending_service)
    }

    /// Lanes share the guest's ports and container names, so one runs at a time.
    /// Another would only hold its budget while it waits.
    fn guest_taken(&self, d: &Value, j: &Job) -> bool {
        j.kind() == Kind::Guest
            && self
                .jobs
                .iter()
                .any(|o| o.kind() == Kind::Guest && o.active() && o.placement.on_node(s(&d["id"])))
    }

    /// Whether `j` can start on `d` and still leave the older job `waiting` its
    /// room there once everything ahead of that one has finished: what is older
    /// and what ran before it had to wait. Without this a large job waits for as
    /// long as small ones keep arriving.
    fn leaves_room(&self, d: &Value, j: &Job, waiting: usize) -> bool {
        let mut ahead = crate::job::Load::default();
        let mut ahead_permanent = 0.;
        let since = self.jobs[waiting].placement.waiting_since;
        let guest_vm = truth(&d["guest"]);
        for (k, o) in self.jobs.iter().enumerate() {
            if (k > waiting || o.state.placed_at < since)
                && o.placement.on_node(s(&d["id"]))
                && o.active()
                && !(o.macos() && guest_vm)
            {
                let load = o.load();
                // A volume job releases its compute like any other job.
                // Throttled CPU is already available to the service using it.
                ahead.cpu += charged_job_cpu(d, o);
                ahead_permanent += permanent_cpu(o);
                ahead.ram += load.ram;
                ahead.disk += load.disk;
            }
        }
        let (need, older) = (j.load(), self.jobs[waiting].load());
        [
            (n(&d["cpu"]) - n(&d["used"]), ahead.cpu, need.cpu, older.cpu),
            (
                self.permanent_free(d),
                ahead_permanent,
                permanent_cpu(j),
                permanent_cpu(&self.jobs[waiting]),
            ),
            (n(&d["ramFree"]), ahead.ram, need.ram, older.ram),
            (n(&d["diskFree"]), ahead.disk, need.disk, older.disk),
        ]
        .iter()
        .all(|&(free, ahead, job, waiting)| {
            scheduler::leaves_room(
                free.max(0.).floor() as u32,
                ahead.ceil() as u32,
                job.ceil() as u32,
                waiting.ceil() as u32,
            )
        })
    }

    /// Finishing jobs cannot free a volume's disk or a persistent service's
    /// memory. Commands may borrow idle service CPU, container services cannot.
    fn fits_after_jobs(&self, d: &Value, j: &Job) -> bool {
        let id = s(&d["id"]);
        let (mut cpu, mut ram, mut disk) = (n(&d["cpu"]), n(&d["ram"]), n(&d["disk"]));
        for volume in self.volumes.iter().filter(|v| v.device == id) {
            disk -= volume.disk as f64;
        }
        for service in self.reservations(id) {
            cpu -= service.charged_cpu();
            ram -= f64::from(service.request.ram);
        }
        let need = j.load();
        need.cpu <= cpu
            && need.ram <= ram
            && need.disk <= disk
            && permanent_cpu(j) <= n(&d["cpu"]) - n(&d["reserved"])
    }

    /// The device to keep room on for job `i`, which waits for nothing but room.
    fn claim(&self, i: usize, devices: &[Value], claims: &[(String, usize)]) -> Option<String> {
        let j = &self.jobs[i];
        // Those wait for the whole device, the guest or the GPU, not for a share.
        if j.kind().owns_device()
            || j.macos()
            || j.spec.constraints.resources().gpu_memory.is_some()
        {
            return None;
        }
        devices
            .iter()
            .find(|d| {
                truth(&d["online"])
                    && engine_ready(d, j)
                    && !self.guest_taken(d, j)
                    && self.fits_after_jobs(d, j)
                    && fits_on(devices, d, j)
                    && !claims.iter().any(|(id, _)| *id == s(&d["id"]))
            })
            .map(|d| s(&d["id"]).to_owned())
    }

    fn handle_unplaced(
        &mut self,
        i: usize,
        devices: &[Value],
        options: &[&Value],
        blocked: bool,
        pending_service: bool,
        behind: Option<usize>,
    ) {
        let j = &self.jobs[i];
        let why = exclusions(devices, j);
        let has_rejections = !j.placement.rejected.is_empty();
        let can_host = has_rejections && self.can_host(j);
        // Soon after a restart, a device that fits may not have reported yet.
        let waking = !scheduler::expired(true, age(now(), self.started))
            && devices
                .iter()
                .any(|d| !truth(&d["inferenceOnly"]) && !truth(&d["seen"]));
        let can_fit = has_rejections && !can_host && (waking || fits(devices, j));
        let blocked_runner = blocked && !options.iter().any(|d| compatible(d, j));
        let waiting =
            match scheduler::distributed::unplaced_action(scheduler::distributed::UnplacedInput {
                is_workflow: true,
                has_rejections,
                can_host,
                fits: can_fit,
                blocked_runner,
                pending_service,
            }) {
                scheduler::distributed::UnplacedAction::Interrupt => {
                    let j = &mut self.jobs[i];
                    j.end(Status::Interrupted, now());
                    j.output.error = Some(why);
                    advance(&mut self.data, &mut self.jobs);
                    return;
                }
                scheduler::distributed::UnplacedAction::WaitRunner => {
                    "Waiting for the external runner to confirm it is idle or finish its job"
                }
                scheduler::distributed::UnplacedAction::WaitService => {
                    "Waiting for a service host with enough free GPU memory and capacity"
                }
                scheduler::distributed::UnplacedAction::WaitCapacity => {
                    "Waiting for an eligible device and free capacity"
                }
            };
        let mut waiting = waiting.to_string();
        if let Some(older) = behind.map(|k| &self.jobs[k]) {
            waiting.push_str(&format!(
                " · Leaves room for {}, which has waited longer",
                older.spec.step.key.as_deref().unwrap_or("an older job")
            ))
        }
        if !why.is_empty() {
            waiting.push_str(" · ");
            waiting.push_str(&why)
        }
        for d in devices
            .iter()
            .filter(|d| truth(&d["online"]) && !engine_ready(d, j) && compatible(d, j))
        {
            waiting.push_str(&format!(" · Containers unavailable on {}", s(&d["id"])))
        }
        for d in devices.iter().filter(|d| self.guest_taken(d, j)) {
            waiting.push_str(&format!(
                " · Another lane runs in the guest of {}",
                s(&d["id"])
            ))
        }
        self.jobs[i].placement.waiting = Some(waiting);
    }

    /// The choice `place` makes between idle devices, for a given draw.
    #[cfg(test)]
    pub(crate) fn decide(&self, j: &Job, seed: &Value) -> Option<(Value, crate::job::Allocation)> {
        let devices = self.devices();
        let options: Vec<_> = devices.iter().collect();
        let (candidates, _) = self.evaluate_candidates(&devices, &options, j, false, false);
        self.choose(j, &candidates, seed)
            .map(|(i, allocation)| (candidates[i].d["id"].clone(), allocation))
    }

    pub fn place(&mut self) {
        self.release_unused();
        self.recompute_cpu_limits();
        let ready = advance(&mut self.data, &mut self.jobs);
        // The oldest job that waits for room on each device. Newer ones come after it.
        let mut claims: Vec<(String, usize)> = Vec::new();
        let mut placed = false;
        for i in (0..self.jobs.len()).rev() {
            let j = &self.jobs[i];
            let workflow = j.kind().in_workflow();
            let guest = j.macos();
            if j.state.status != Status::Queued || workflow && !ready.contains(&j.id) {
                continue;
            }
            if let Some(id) = j.volume_id() {
                let volume_ready = self.volumes.iter().any(|w| {
                    &w.id == id && w.device == j.placement.device && w.status == VolumeStatus::Ready
                });
                let writers = self
                    .jobs
                    .iter()
                    .filter(|o| o.volume_id() == Some(id) && o.active())
                    .count() as u32;
                if !scheduler::distributed::volume_slot_free(volume_ready, writers) {
                    continue;
                }
            }
            let devices = self.devices();
            let (options, blocked) = self.eligible_devices(&devices, j, guest);
            let (mut candidates, pending_service) =
                self.evaluate_candidates(&devices, &options, j, workflow, guest);
            let mut behind = None;
            candidates.retain(|c| {
                let claim = claims.iter().find(|(id, _)| *id == s(&c.d["id"]));
                let refused = claim.filter(|(_, k)| !guest && !self.leaves_room(c.d, j, *k));
                behind = behind.or(refused.map(|(_, k)| *k));
                refused.is_none()
            });
            let selection = self.choose(j, &candidates, &json!(j.id));
            let hosted;
            let d = if let Some((idx, _)) = &selection {
                Some(candidates[*idx].d)
            } else {
                hosted = self.overflow_slot(j);
                hosted.as_ref()
            };
            let Some(d) = d else {
                if workflow {
                    if !blocked && !pending_service {
                        if let Some(device) = self.claim(i, &devices, &claims) {
                            claims.push((device, i));
                            self.jobs[i].placement.waiting_since.get_or_insert_with(now);
                        }
                    }
                    self.handle_unplaced(i, &devices, &options, blocked, pending_service, behind);
                }
                continue;
            };
            let device = s(&d["id"]).to_owned();
            let borrowed = if guest || !j.needs_containers() {
                0.
            } else {
                (j.load().cpu - n(&d["free"])).max(0.)
            };
            let execution_arch = arch(d, j).filter(|_| workflow);
            let cache_scope =
                (workflow && !j.spec.environment.caches.is_empty()).then(|| scope(j, d));
            if let Some((idx, allocation)) = selection {
                self.commit_services(i, &candidates[idx].services);
                self.jobs[i].placement.allocation = Some(allocation);
            }
            let j = &mut self.jobs[i];
            if let Some(run) = list(&mut self.data["workflows"])
                .iter_mut()
                .find(|r| workflow && r["id"].as_str() == j.spec.step.workflow.as_deref())
            {
                run["status"] = json!(Status::Running)
            }
            j.placement.waiting = None;
            j.state.status = Status::Running;
            j.placement.provider = d["provider"].as_str().map(str::to_owned);
            j.placement.device = device;
            j.state.attempt = Some(1);
            j.state.placed_at = Some(now());
            j.placement.limit = j.spec.budget.cpu;
            j.placement.borrowed = Some(borrowed);
            j.placement.execution_arch = execution_arch;
            j.placement.cache_scope = cache_scope;
            placed = true;
        }
        if placed {
            self.recompute_cpu_limits();
        }
    }
}

#[cfg(test)]
#[path = "fairness_tests.rs"]
mod fairness_tests;
