// An authenticated worker may report only its own assignments. Every change of
// a job's state is decided in the shared lifecycle kernel, including timeouts.
use super::*;
use scheduler::distributed::RunnerState as Listener;
use serde::Deserialize;

fn tail(text: &str, units: usize) -> String {
    let mut remain = units;
    let mut from = text.len();
    for (i, c) in text.char_indices().rev() {
        if c.len_utf16() > remain {
            break;
        }
        remain -= c.len_utf16();
        from = i
    }
    text[from..].to_owned()
}
fn service_node(b: &Value) -> Value {
    let capabilities = crate::accelerator::service::restricted_capabilities(&b["capabilities"]);
    let mut core =
        json!({"os":s(&b["os"]),"arch":s(&b["arch"]),"seen":now(),"capabilities":capabilities});
    if truth(&b["hardware"]) {
        for k in ["cores", "ram", "free", "load"] {
            core["hardware"][k] = num(n(&b["hardware"][k]))
        }
    }
    core
}

fn reported_runner_os(b: &Value) -> Option<crate::job::Os> {
    match b.get("runnerOs") {
        None | Some(Value::Null) => Some(crate::job::Os::Linux),
        Some(value) => serde_json::from_value(value.clone()).ok(),
    }
}

fn runner_host_supported(os: crate::job::Os, b: &Value) -> bool {
    match os {
        crate::job::Os::Linux => true,
        crate::job::Os::Macos => {
            b["os"] == "darwin"
                && Arch::parse(s(&b["arch"])) == Some(Arch::Arm64)
                && capabilities::guest_arm64_ready(b)
        }
        crate::job::Os::Windows => {
            b["os"] == "win32" && Arch::parse(s(&b["arch"])) == Some(Arch::X64)
        }
    }
}

fn runner_engine_error(os: crate::job::Os, b: &Value) -> bool {
    truth(&b["error"])
        || (os == crate::job::Os::Linux && (truth(&b["linuxError"]) || truth(&b["engineDown"])))
}

fn runner_fits_budget(cfg: &Value, job: &Job) -> bool {
    let load = job.load();
    if job.macos() && truth(&cfg["guest"]) {
        let guest = &cfg["guest"];
        n(&cfg["cpu"]) >= 1.
            && n(&cfg["ram"]) >= 1.
            && load.cpu <= n(&guest["cpu"])
            && load.ram <= n(&guest["ram"])
            && load.disk <= n(&cfg["disk"])
    } else {
        load.cpu <= n(&cfg["cpu"]) && load.ram <= n(&cfg["ram"]) && load.disk <= n(&cfg["disk"])
    }
}

fn listener(state: Option<RunnerState>) -> Listener {
    match state {
        Some(RunnerState::Idle) => Listener::Idle,
        Some(RunnerState::Busy) => Listener::Busy,
        _ => Listener::Unknown,
    }
}
/// Only these fields may move a job or confirm it has stopped. Decode them
/// before advancing a ticket so a bad report can be retried on the same revision.
#[derive(Deserialize)]
struct RunEvidence<'a> {
    #[serde(default)]
    prepared: bool,
    #[serde(default)]
    running: bool,
    incompatible: Option<&'a str>,
    error: Option<&'a str>,
    exit: Option<i64>,
}

impl<'a> RunEvidence<'a> {
    fn read(run: &'a Value, kind: Kind, prepared: bool) -> Option<Self> {
        if !run.is_object() {
            return None;
        }
        let r = Self::deserialize(run).ok()?;
        if r.error
            .is_some_and(|e| e.trim().is_empty() || r.running && r.exit.is_none())
        {
            return None;
        }
        // Only unstarted container steps can fail preflight. A refusal that
        // crosses a cancellation can confirm a stop under the same condition.
        if let Some(reason) = r.incompatible {
            if reason.trim().is_empty()
                || kind != Kind::Step
                || prepared
                || r.prepared
                || r.running
                || r.exit.is_some()
                || r.error.is_some()
            {
                return None;
            }
        }
        Some(r)
    }

    fn finished(&self, cancelling: bool) -> bool {
        self.exit.is_some() || self.error.is_some() || cancelling && self.incompatible.is_some()
    }
}

fn job_result(j: &mut Job, r: &Value, evidence: &RunEvidence<'_>) {
    let kind = j.kind();
    if kind == Kind::Runner {
        let reported = RunnerState::deserialize(&r["runnerState"])
            .ok()
            .filter(|state| {
                // The worker keeps its last listener status between polls. A
                // ticketed worker must also confirm a live process before sharing.
                *state != RunnerState::Idle || j.state.execution.is_none() || evidence.running
            });
        j.listener.runner_state = Some(
            match scheduler::distributed::next_runner_state(
                listener(j.listener.runner_state),
                listener(reported),
            ) {
                Listener::Idle => RunnerState::Idle,
                Listener::Busy => RunnerState::Busy,
                Listener::Unknown => RunnerState::Unknown,
            },
        );
    }
    if truth(&r["telemetry"]) {
        merge(
            &mut j.output.telemetry,
            crate::history::measured(&r["telemetry"]),
        )
    }
    if kind.in_workflow() && (evidence.prepared || evidence.running) {
        j.state.prepared = true
    }
    if kind.in_workflow()
        && scheduler::retry_preflight(scheduler::PreflightRetryInput {
            running: j.state.status == Status::Running,
            delivered: j.state.delivered,
            prepared: j.state.prepared,
            declined: evidence.incompatible.is_some(),
            has_error: evidence.error.is_some(),
            has_exit: evidence.exit.is_some(),
            repository: kind.on_host(),
            service_error: j.state.service_error.is_some(),
        })
    {
        let why = s(&r["incompatible"]).chars().take(160).collect();
        j.placement.rejected.insert(j.placement.device.clone(), why);
        j.requeue();
        return;
    }
    if let Some(results) = r["cacheResults"]
        .as_array()
        .filter(|_| !j.spec.environment.caches.is_empty())
    {
        j.output.cache_results = Some(
            results
                .iter()
                .take(j.spec.environment.caches.len())
                .cloned()
                .collect(),
        )
    }
    if let Some(log) = r["log"].as_str() {
        j.output.log = Some(tail(log, 12000))
    }
    let done = evidence.finished(j.state.status == Status::Cancelling);
    if done {
        if scheduler::distributed::should_retire_runner(
            done,
            kind == Kind::Runner,
            r["runnerRetired"] == true,
            listener(j.listener.runner_state),
        ) {
            j.listener.runner_retired = true
        }
        let code = scheduler::completion(
            j.state.service_error.is_some(),
            j.state.timed_out.is_some(),
            j.state.status == Status::Cancelling || j.listener.runner_retired,
            evidence.error.is_some(),
            evidence.exit.is_some_and(|code| code != 0),
        );
        j.end(Status::from_kernel(code), now());
        j.output.exit = evidence.exit;
        j.output.error = j
            .stop_reason()
            .or_else(|| evidence.error.map(str::to_owned));
    }
}

/// How long after its limit an online device may take to report a stopped job.
const REPORT_GRACE: i64 = 120_000;
/// How long the hub follows a hosted run past its limit before giving up on it.
const HOSTED_GRACE: i64 = 26 * 3_600_000;

impl Fleet {
    pub fn expire(&mut self, time: i64) -> Result<bool> {
        let mut changed = self.expire_services(time);
        changed |= self.expire_jobs(time);
        for i in 0..self.jobs.len() {
            let j = &self.jobs[i];
            if !j.kind().in_workflow() {
                continue;
            }
            let lost = |available| {
                scheduler::requeue_lost(scheduler::RequeueLostInput {
                    running: j.state.status == Status::Running,
                    hosted: j.placement.provider.is_some(),
                    delivered: j.state.delivered,
                    available,
                })
            };
            if !lost(false) {
                continue;
            }
            let ok = self
                .device(&j.placement.device)
                .is_ok_and(|d| truth(&d["online"]) && engine_ready(&d, j) && compatible(&d, j))
                && j.placement
                    .service_devices
                    .values()
                    .all(|id| self.device(id).is_ok_and(|d| truth(&d["online"])));
            if lost(ok) {
                let j = &mut self.jobs[i];
                j.requeue();
                changed = true
            }
        }
        if changed {
            self.place()
        }
        Ok(changed)
    }
    // The device stops a job that is over its limit, or cancelled, and then
    // reports it. When that report cannot come the job ends here instead, and
    // the device removes it once it can.
    fn expire_jobs(&mut self, time: i64) -> bool {
        let mut changed = false;
        for i in 0..self.jobs.len() {
            let j = &self.jobs[i];
            if !j.active() {
                continue;
            }
            let limit = j.spec.timeout_minutes.unwrap_or(0);
            let ran = time.saturating_sub(j.state.placed_at.unwrap_or(time));
            let late = |grace| {
                scheduler::timed_out(
                    j.kind().in_workflow(),
                    ran.saturating_sub(grace).max(0) as u64,
                    limit,
                )
            };
            let hosted = j.placement.provider.is_some();
            let seen = self
                .nodes
                .get(&j.placement.device)
                .and_then(|node| node.seen);
            let gone = scheduler::expired(true, age(time, seen.unwrap_or(self.started)));
            // After a restart the device may be about to report a finished job.
            if !hosted && seen.is_none() && !gone {
                continue;
            }
            let mute = !hosted && gone;
            if !late(0) && !(mute && j.state.status == Status::Cancelling) {
                continue;
            }
            let silent = late(REPORT_GRACE) && time.saturating_sub(self.started) > REPORT_GRACE;
            let ends =
                !j.state.delivered || mute || !hosted && silent || hosted && late(HOSTED_GRACE);
            let j = &mut self.jobs[i];
            if j.state.status == Status::Running {
                j.state.status = Status::Cancelling;
                j.state.timed_out = Some(scheduler::timeout_minutes(limit));
                changed = true
            }
            if ends {
                let code = scheduler::completion(
                    j.state.service_error.is_some(),
                    j.state.timed_out.is_some(),
                    true,
                    false,
                    false,
                );
                // Finishing a workflow on deadline says nothing about whether
                // its process stopped. Keep a stop-only offer across restarts
                // and archive trimming until the owning executor responds.
                if let Some(execution) = &j.state.execution {
                    self.data["pendingStops"][&j.placement.device][&j.id] = json!({
                        "id":j.id,"execution":execution,"status":"cancelling","prepared":j.state.prepared,
                        "os":j.spec.constraints.os,"repo":j.source.repo,"repoId":j.source.repo_id,"sourceId":j.source.source_id,
                        "checkout":j.source.checkout,"event":j.source.event,"lane":j.spec.step.lane,"profile":j.spec.profile,
                        "volume":j.volume_id(),"secrets":(!j.spec.environment.secrets.is_empty()).then_some(&j.spec.environment.secrets),
                        "workflow":j.spec.step.workflow,"runner":j.listener.runner
                    });
                }
                j.end(Status::from_kernel(code), time);
                if let Some(why) = j.stop_reason() {
                    j.output.error = Some(why)
                }
                changed = true
            }
        }
        changed
    }
    fn validate_service_hosts(cfg: &Value, b: &Value, address: &str) -> Result<()> {
        let restricted_owner = truth(&cfg["inferenceOwner"])
            || cfg["inferenceOnly"] == true
            || truth(&cfg["workerOwner"])
            || cfg["workerOnly"] == true;
        for (_, r) in entries(&b["serviceReports"]) {
            ensure!(
                scheduler::distributed::endpoint_host_authorized(
                    restricted_owner,
                    truth(&r["endpoint"]),
                    !address.is_empty(),
                    r["endpoint"]["host"] == address,
                ),
                "Invalid service host"
            )
        }
        Ok(())
    }

    fn build_node_snapshot(cfg: &Value, b: &Value) -> (Value, bool) {
        let filter = |ids: &Value| {
            Value::Array(
                arr(&cfg["repositoryIds"])
                    .iter()
                    .filter(|k| arr(ids).contains(k))
                    .cloned()
                    .collect(),
            )
        };
        let mut node = pick(
            b,
            "volumeVersion executionVersion linux linuxError engineDown storage os arch model hardware profiles runner error",
        );
        if b["runner"].is_string() {
            if let Some(os) = b
                .get("runnerOs")
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::from_value::<crate::job::Os>(v.clone()).ok())
            {
                node["runnerOs"] = json!(os);
            }
        }
        node["repositoryIds"] = filter(&b["repositoryIds"]);
        if b["capabilities"].is_object() {
            node["capabilities"] = b["capabilities"].clone();
            node["capabilities"]["sourceIds"] = filter(&b["capabilities"]["sourceIds"]);
        }
        node["workflowVersion"] = json!(u8::from(b["workflowVersion"] == 1));
        node["seen"] = json!(now());
        let has_cache = inventory(&b["cache"]);
        if has_cache {
            node["cache"] = b["cache"].clone();
        }
        (node, has_cache)
    }

    fn reconcile_reported_volumes(&mut self, id: &str, reports: &Value) -> Result<()> {
        let mut removed = HashSet::new();
        for volume in self.volumes.iter_mut().filter(|v| v.device == id) {
            if !volume.reconcile(&reports[volume.id.as_str()])? {
                removed.insert(volume.id.clone());
            }
        }
        if !removed.is_empty() {
            self.volumes.retain(|v| !removed.contains(&v.id));
        }
        Ok(())
    }

    fn reconcile_reported_jobs(&mut self, id: &str, b: &mut Value) {
        // Only observations accepted here may contribute history samples.
        // Move each accepted run into the checkpoint input without copying logs.
        let mut reported = b["runs"].take();
        let mut samples = json!({});
        for j in self
            .jobs
            .iter_mut()
            .filter(|j| j.placement.on_node(id) && j.active())
        {
            let run = &reported[&j.id];
            // Idle and running are per-heartbeat observations. A missing or
            // rejected report cannot extend either. An accepted claim stays busy.
            if j.listener.runner_state == Some(RunnerState::Idle) {
                j.listener.runner_state = Some(RunnerState::Unknown);
            }
            if let Some(execution) = &mut j.state.execution {
                execution.running = false;
            }
            let Some(evidence) = RunEvidence::read(run, j.kind(), j.state.prepared) else {
                continue;
            };
            if let Some(execution) = &mut j.state.execution {
                let finished = evidence.finished(j.state.status == Status::Cancelling);
                if !execution.observe(&b["tickets"][&j.id], finished) {
                    continue;
                }
                execution.running = !finished && evidence.running;
            } else if !j.state.delivered
                || b["executionVersion"] == 1
                || b["tickets"].get(&j.id).is_some()
            {
                // Unversioned reports are valid only for an already issued,
                // unversioned placement.
                continue;
            }
            job_result(j, run, &evidence);
            if run["telemetry"].is_object() {
                samples[&j.id] = reported[&j.id].take();
            }
        }
        b["runs"] = samples;
    }

    fn maybe_replenish_runner(&mut self, id: &str, b: &Value) {
        let requested = b.get("runner").and_then(Value::as_str).and_then(|slug| {
            let os = reported_runner_os(b)?;
            if !runner_host_supported(os, b) || runner_engine_error(os, b) {
                return None;
            }
            let job = crate::integrations::listener_request(slug, os, id)?;
            runner_fits_budget(&self.config[id], &job).then_some((slug, os, job))
        });

        // Retire any unissued listener that no longer matches the worker's
        // current valid configuration so disabled or reconfigured slots never linger.
        let at = now();
        for j in self.jobs.iter_mut().filter(|j| {
            j.placement.on_node(id)
                && j.kind() == Kind::Runner
                && j.state.ended.is_none()
                && !j.state.delivered
                && j.state.execution.is_none()
        }) {
            let matches = requested.as_ref().is_some_and(|(slug, os, _)| {
                j.listener.runner.as_deref() == Some(*slug)
                    && j.spec.constraints.os.unwrap_or(crate::job::Os::Linux) == *os
            });
            if !matches {
                j.listener.runner_retired = true;
                j.end(Status::Cancelled, at);
            }
        }

        if entries(&self.data["pendingStops"][id]).next().is_some() {
            return;
        }
        let Some((runner, os, job)) = requested else {
            return;
        };

        // Keep one slot total per device and never overlap across repo or OS changes.
        let open = self.jobs.iter().find(|j| {
            j.placement.on_node(id) && j.kind() == Kind::Runner && j.state.ended.is_none()
        });
        let last = open.or_else(|| {
            self.jobs.iter().find(|j| {
                j.placement.on_node(id)
                    && j.kind() == Kind::Runner
                    && j.listener.runner.as_deref() == Some(runner)
                    && j.spec.constraints.os.unwrap_or(crate::job::Os::Linux) == os
            })
        });
        let prior_end = last.and_then(|j| j.state.ended);
        if !scheduler::distributed::replenish_runner(scheduler::distributed::ReplenishInput {
            valid_slug: true,
            engine_error: false,
            has_prior: last.is_some(),
            prior_ended: prior_end.is_some(),
            prior_succeeded: last.is_some_and(|j| j.state.status == Status::Succeeded),
            prior_retired: last.is_some_and(|j| j.listener.runner_retired),
            age_since_end_ms: prior_end.map_or(0, |end| age(now(), end)),
        }) {
            return;
        }
        self.insert_job(job);
    }

    fn build_worker_offer(&mut self, id: &str, has_cache: bool) -> Value {
        let mut node = json!(self.nodes.get(id));
        node["id"] = json!(id);
        let allowed = self
            .jobs
            .iter()
            .filter(|j| {
                // Handing over a job binds it to the device, so keep one that
                // cannot start here. It moves at the next `expire`.
                // One it already has stays offered whatever the device now
                // lacks, or it would be removed without a result.
                j.placement.on_node(id)
                    && j.active()
                    && (j.volume_id().is_none() || node["volumeVersion"] == 1)
                    && (j.state.delivered
                        || engine_ready(&node, j)
                            && (!j.kind().in_workflow() || compatible(&node, j)))
            })
            .map(|j| j.id.clone())
            .collect();
        let mut out = self.offer(id, &allowed);
        list(&mut out["jobs"]).extend(entries(&self.data["pendingStops"][id]).map(
            |(job, stop)| {
                let mut stop = stop.clone();
                if stop["secrets"].as_array().is_some_and(Vec::is_empty) {
                    remove(&mut stop, "secrets");
                }
                if stop.get("checkout").is_none() {
                    if let Some(checkout) = self
                        .jobs
                        .iter()
                        .find(|j| j.id == *job && j.placement.on_node(id))
                        .and_then(|j| j.source.checkout)
                    {
                        stop["checkout"] = json!(checkout);
                    }
                }
                stop
            },
        ));
        out["persistent"] = self
            .reservations(id)
            .filter(|p| p.service().should_offer())
            .map(|p| json!(p.request.id))
            .collect();
        out["volumes"] = Value::Array(
            self.volumes
                .iter()
                .filter(|w| w.device == id)
                .map(|w| json!(w))
                .collect(),
        );
        if has_cache {
            out["cachePolicy"] = policy(&self.data, id)
        }
        out
    }

    pub fn report(&mut self, id: &str, b: &Value, address: &str) -> Result<Value> {
        self.ingest_report(id, &mut b.clone(), address)
    }

    pub(crate) fn ingest_report(
        &mut self,
        id: &str,
        b: &mut Value,
        address: &str,
    ) -> Result<Value> {
        ensure!(b.is_object(), "Expected a worker report");
        let cfg = self
            .config
            .get(id)
            .ok_or_else(|| anyhow!("Unknown device"))?;
        Self::validate_service_hosts(cfg, b, address)?;
        if truth(&cfg["inferenceOwner"]) || cfg["inferenceOnly"] == true {
            self.update_services(id, &b["serviceReports"]);
            self.nodes
                .insert(id.to_owned(), serde_json::from_value(service_node(b))?);
            remove(b, "runs");
            self.place();
            let mut out = self.offer(id, &HashSet::new());
            out["volumes"] = json!([]);
            out["persistent"] = json!([]);
            return Ok(out);
        }
        let (node, has_cache) = Self::build_node_snapshot(cfg, b);
        let previous = &self.data["cachePolicies"][id];
        if has_cache
            && truth(&previous["command"])
            && previous["command"]["id"] == b["cache"]["ack"]
        {
            remove(&mut self.data["cachePolicies"][id], "command")
        }
        self.update_services(id, &b["serviceReports"]);
        self.nodes
            .insert(id.to_owned(), serde_json::from_value(node)?);
        if let Some(stops) = self
            .data
            .get_mut("pendingStops")
            .and_then(|all| all.get_mut(id))
            .and_then(Value::as_object_mut)
        {
            stops.retain(|job, stop| {
                let run = &b["runs"][job];
                let ack = &b["tickets"][job];
                let Some(evidence) =
                    RunEvidence::read(run, Kind::of(stop), stop["prepared"] == true)
                else {
                    return true;
                };
                let Ok(mut execution) =
                    crate::execution::Execution::deserialize(&stop["execution"])
                else {
                    return true;
                };
                let finished = evidence.finished(true);
                if !execution.observe(ack, finished) {
                    return true;
                }
                // Progress while cancelling also fences delayed terminal reports.
                // Persist that fence even when the archived job has been trimmed.
                if !finished {
                    stop["execution"] = json!(execution);
                    if evidence.running || evidence.prepared {
                        stop["prepared"] = json!(true);
                    }
                }
                if let Some(j) = self
                    .jobs
                    .iter_mut()
                    .find(|j| &j.id == job && j.placement.device == id)
                {
                    j.state.execution = Some(execution);
                }
                !finished
            });
        }
        if !arr(&b["ci"]).is_empty() {
            self.data["ci"] = b["ci"].clone();
            if let Some(seen) = b.get("ciSeen") {
                self.data["ciSeen"] = seen.clone()
            } else {
                remove(&mut self.data, "ciSeen")
            }
        }
        self.reconcile_reported_volumes(id, &b["volumes"])?;
        self.reconcile_reported_jobs(id, b);
        self.reconcile_persistent(id, b)?;
        self.maybe_replenish_runner(id, b);
        self.place();
        Ok(self.build_worker_offer(id, has_cache))
    }
}

#[test]
fn oversized_listener_does_not_block_heartbeats_or_completed_jobs() -> Result<()> {
    let mut hub = crate::Hub::open(json!({"db":":memory:",
        "devices":{"pc":{"cpu":2,"ram":1,"disk":10}}}))?;
    let report = |hub: &mut crate::Hub, patch| {
        let mut body = json!({"arch":"x64","executionVersion":1});
        merge(&mut body, patch);
        hub.apply("report", json!({"id":"pc","body":body}))
    };
    report(&mut hub, json!({}))?;
    let job = hub.apply("submit", json!({"command":"true","device":"pc"}))?;
    let id = s(&job["id"]);
    let offer = report(&mut hub, json!({}))?;
    let ticket = &offer["jobs"][0]["execution"]["ticket"];
    assert!(ticket["id"].is_string());
    let reply = report(
        &mut hub,
        json!({"runner":"org/project",
        "tickets":{(id):ticket},"runs":{(id):{"exit":0}}}),
    )?;
    assert_eq!(reply["jobs"], json!([]));
    assert_eq!(hub.fleet.job(id).unwrap().state.status, Status::Succeeded);
    assert_eq!(hub.fleet.jobs().len(), 1);
    hub.fleet.config["pc"]["ram"] = json!(2);
    let next = report(&mut hub, json!({"runner":"org/project"}))?;
    assert_eq!(next["jobs"][0]["runner"], "org/project");
    Ok(())
}

#[test]
fn replace_retired_listener_immediately_but_back_off_on_registration_errors() {
    for (retired, expected) in [(true, 1), (false, 0)] {
        let mut fleet = Fleet::new(json!({"d":{"cpu":3,"ram":4,"disk":10}}), json!({})).unwrap();
        let mut report = json!({"runner":"org/project"});
        let first = fleet.report("d", &report, "").unwrap();
        let id = first["jobs"][0]["id"].as_str().unwrap();
        report["runs"][id] = json!({"runnerRetired":retired,"exit":137});
        let next = fleet.report("d", &report, "").unwrap();
        let outcome = if retired {
            Status::Cancelled
        } else {
            Status::Failed
        };
        assert_eq!(fleet.job(id).unwrap().state.status, outcome);
        assert_eq!(arr(&next["jobs"]).len(), expected);
        assert_ne!(next["jobs"][0]["id"], id);
    }
}

#[cfg(test)]
#[path = "execution_tests.rs"]
mod execution_tests;
