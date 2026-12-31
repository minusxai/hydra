// A proposed plan has no side effects. The selected plan reserves endpoints
// atomically and exposes each endpoint only to that lease's active consumers.
use super::lease::LeasePhase;
use super::service::ServiceBudget;
use super::*;
use crate::job::ServiceSpec;
use std::net::Ipv4Addr;

pub(super) fn storage<'a>(d: &Value, volumes: impl IntoIterator<Item = &'a str>) -> bool {
    let cap = &d["capabilities"];
    volumes.into_iter().all(|v| {
        let mut p = v.split(':');
        let name = p.next().unwrap_or_default();
        let mode = p.nth(1);
        scheduler::distributed::volume_permitted(
            arr(&cap["volumes"]).iter().any(|k| k == name),
            mode == Some("ro"),
            arr(&cap["writableVolumes"]).iter().any(|k| k == name),
        )
    })
}
pub(super) fn volumes(svc: &ServiceSpec) -> impl Iterator<Item = &str> {
    svc.volumes.iter().map(String::as_str)
}
fn matches(d: &Value, svc: &ServiceSpec) -> bool {
    let cap = &d["capabilities"];
    let a = &cap["accelerator"];
    let r = svc.resources();
    truth(&cap["transport"])
        && crate::accelerator::service::supports(a, svc)
        && storage(d, volumes(svc))
        && r.gpu.is_none_or(|gpu| a["gpu"] == gpu.as_str())
        && n(&a["gpuMemory"]) >= f64::from(r.gpu_memory.unwrap_or(0))
}
// Find an augmenting path when a later service needs a device previously
// selected for a flexible one. GPU hosts can have a single owner.
fn assign(
    alias: usize,
    hosts: &[Vec<usize>],
    seen: &mut HashSet<usize>,
    owners: &mut [Option<usize>],
) -> bool {
    for &host in &hosts[alias] {
        if seen.insert(host) && owners[host].is_none_or(|other| assign(other, hosts, seen, owners))
        {
            owners[host] = Some(alias);
            return true;
        }
    }
    false
}
pub(super) fn plan(
    devices: &[Value],
    j: &Job,
    d: &Value,
    live: Option<&[ServiceLease]>,
) -> Option<Vec<ServiceLease>> {
    let need = j.load();
    let mut assigned = Vec::new();
    let mut services = Vec::new();
    let mut hosts = Vec::new();
    for (alias, svc) in j
        .spec
        .environment
        .services()
        .filter(|(_, svc)| svc.native())
    {
        let want_reuse = svc.reuse.unwrap_or(false);
        if let Some(l) = live.unwrap_or_default().iter().find(|l| {
            scheduler::distributed::can_reuse_lease(scheduler::distributed::ReuseLeaseInput {
                want_reuse,
                same_workflow: j.spec.step.workflow.as_deref() == Some(l.workflow.as_str()),
                stopping: l.phase == LeasePhase::Stopping,
                same_alias: l.alias == *alias,
                same_spec: l.spec == *svc,
                host_online: devices
                    .iter()
                    .any(|node| node["id"] == l.device && truth(&node["online"])),
            })
        }) {
            assigned.push(l.clone());
            continue;
        }
        let budget = ServiceBudget::on_demand(svc);
        let required = svc.resources().arch;
        let mut indices = Vec::new();
        for (i, host) in devices.iter().enumerate() {
            let local = host["id"] == d["id"];
            let current = live.is_some();
            let amount = |request: u32, job: f64| f64::from(request) + if local { job } else { 0. };
            if admit(
                host,
                f64::from(budget.gpu_memory),
                (required, capabilities::host_arch(host)),
                current,
                !current || truth(&host["online"]) && !truth(&host["exclusive"]),
                matches(host, svc)
                    && !(local && j.spec.constraints.resources().gpu_memory.is_some()),
                [
                    amount(budget.cpu, need.cpu),
                    if current {
                        n(&host["free"]).floor()
                    } else {
                        n(&host["cpu"])
                    },
                    0.,
                    0.,
                    amount(budget.ram, need.ram),
                    n(&host[if current { "ramFree" } else { "ram" }]),
                    amount(budget.disk, need.disk),
                    n(&host[if current { "diskFree" } else { "disk" }]),
                ],
            )
            .is_some()
            {
                indices.push(i)
            }
        }
        indices.sort_by_key(|i| devices[*i]["id"] != d["id"]);
        services.push((alias, svc));
        hosts.push(indices);
    }
    if !services.is_empty() {
        let mut owners = vec![None; devices.len()];
        for i in 0..services.len() {
            if !assign(i, &hosts, &mut HashSet::new(), &mut owners) {
                return None;
            }
        }
        for (idx, owner) in owners.into_iter().enumerate() {
            if let Some(i) = owner {
                let (alias, svc) = services[i];
                assigned.push(ServiceLease {
                    alias: alias.clone(),
                    workflow: j.spec.step.workflow.clone().unwrap_or_default(),
                    spec: svc.clone(),
                    device: s(&devices[idx]["id"]).to_owned(),
                    ..Default::default()
                });
            }
        }
    }
    Some(assigned)
}

fn stop(l: &mut ServiceLease, jobs: &mut [Job], endpoints: &mut HashMap<String, Value>) -> bool {
    const LOST: &str = "Service unavailable. Check worker diagnostics.";
    endpoints.remove(&l.id);
    for j in jobs
        .iter_mut()
        .filter(|j| j.state.status == Status::Running && l.consumers.contains(&j.id))
    {
        j.state.service_error = Some(LOST.into());
        j.state.status = Status::from_kernel(scheduler::service_loss(j.state.delivered));
        if !j.active() {
            j.state.ended = Some(now());
            j.output.error = j.state.service_error.clone()
        }
    }
    l.phase.stop()
}

impl Fleet {
    pub(super) fn commit_services(&mut self, index: usize, assigned: &[ServiceLease]) {
        let j = &mut self.jobs[index];
        for planned in assigned {
            let id = if planned.id.is_empty() {
                uuid()
            } else {
                planned.id.clone()
            };
            if let Some(existing) = self.leases.iter_mut().find(|l| l.id == id) {
                existing.consumers.push(j.id.clone());
            } else {
                self.leases.push(ServiceLease {
                    id: id.clone(),
                    created: Some(now()),
                    consumers: vec![j.id.clone()],
                    ..planned.clone()
                });
            }
            j.placement
                .service_devices
                .insert(planned.alias.clone(), planned.device.clone());
            j.placement.leases.insert(planned.alias.clone(), id);
        }
    }

    pub(super) fn release_unused(&mut self) {
        self.leases.retain_mut(|l| {
            l.consumers.retain(|key| {
                self.jobs.iter().any(|j| {
                    j.active() && *key == j.id && j.placement.leases.get(&l.alias) == Some(&l.id)
                })
            });
            if l.lifetime().should_stop() {
                self.endpoints.remove(&l.id);
                return l.phase.stop();
            }
            true
        });
    }

    pub(super) fn expire_services(&mut self, time: i64) -> bool {
        let mut changed = false;
        self.leases.retain_mut(|l| {
            if l.phase == LeasePhase::Stopping {
                return true;
            }
            let seen = self
                .nodes
                .get(&l.device)
                .and_then(|n| n.seen)
                .unwrap_or(self.started);
            if scheduler::expired(true, age(time, seen)) {
                changed = true;
                return stop(l, &mut self.jobs, &mut self.endpoints);
            }
            true
        });
        changed
    }

    pub(super) fn update_services(&mut self, id: &str, reports: &Value) {
        self.leases.retain_mut(|l| {
            if l.device != id {
                return true;
            }
            let key = l.id.as_str();
            let r = &reports[key];
            // Only a complete inventory can confirm removal. A missing
            // report or an entry without an endpoint proves no such thing.
            let present = !reports.is_object() || reports.get(key).is_some();
            if l.phase == LeasePhase::Stopping {
                return scheduler::distributed::retain_lease_on_report(true, present);
            }
            let e = &r["endpoint"];
            let ip = s(&e["host"]).parse::<Ipv4Addr>().ok();
            let [o0, o1, ..] = ip.map_or([0; 4], |addr| addr.octets());
            let port = e["port"]
                .as_u64()
                .and_then(|p| u32::try_from(p).ok())
                .unwrap_or(0);
            let valid = scheduler::distributed::valid_service_endpoint(
                ip.is_some(),
                o0,
                o1,
                port,
                valid_hex(s(&e["token"]), 64),
            );
            let changed = self
                .endpoints
                .get(key)
                .is_some_and(|prior| prior["token"] != e["token"]);
            if scheduler::lease_invalid(scheduler::LeaseInvalidInput {
                error: truth(&r["error"]),
                present: truth(e),
                valid,
                changed,
                ready: l.phase == LeasePhase::Confirmed,
                age_ms: age(now(), l.created.unwrap_or(self.started)),
            }) {
                return stop(l, &mut self.jobs, &mut self.endpoints);
            } else if valid {
                self.endpoints
                    .insert(key.to_string(), pick(e, "host port token"));
                l.phase = LeasePhase::Confirmed
            }
            true
        });
    }
    pub(super) fn offer(&mut self, id: &str, allowed: &HashSet<String>) -> Value {
        let mut leases = Vec::new();
        for l in self.leases.iter_mut().filter(|l| {
            l.device == id && l.service(self.endpoints.contains_key(&l.id)).should_offer()
        }) {
            l.phase.record_offer();
            leases.push(json!({"id":l.id,"spec":l.spec}));
        }
        let mut pending = Vec::new();
        let ticketed = self
            .nodes
            .get(id)
            .is_some_and(|n| n.execution_version == Some(1));
        for j in self.jobs.iter_mut().filter(|j| allowed.contains(&j.id)) {
            let has_leases = !j.placement.leases.is_empty();
            let mut endpoints = json!({});
            let mut ready = true;
            for (alias, key) in &j.placement.leases {
                if let Some(e) = self.endpoints.get(key) {
                    endpoints[alias] = e.clone()
                } else {
                    ready = false
                }
            }
            if !scheduler::distributed::deliver_job_with_leases(
                has_leases,
                ready,
                j.state.delivered,
            ) {
                continue;
            }
            j.state.deliver(ticketed, j.placement.allocation.is_some());
            let mut assignment = j.to_json();
            if has_leases {
                assignment["endpoints"] = endpoints
            }
            pending.push(assignment)
        }
        json!({"leases":leases,"jobs":pending})
    }
}

#[test]
fn restored_lease_waits_for_its_own_host_to_confirm_teardown() {
    let mut fleet = Fleet::new(
        json!({}),
        json!({"serviceLeases":[{"id":"lease","device":"host","offered":true,
            "ready":true,"consumers":["completed"]}]}),
    )
    .unwrap();
    fleet
        .endpoints
        .insert("lease".into(), json!({"token":"test-secret"}));
    assert!(!fleet.durable_data().to_string().contains("test-secret"));
    fleet.release_unused();
    assert!(fleet.endpoints.is_empty());
    assert_eq!(fleet.leases[0].phase, LeasePhase::Stopping);
    assert!(fleet.leases[0].consumers.is_empty());
    assert_eq!(fleet.offer("host", &HashSet::new())["leases"], json!([]));

    let mut restored = Fleet::new(json!({}), fleet.durable_data()).unwrap();
    restored.update_services("other", &json!({}));
    restored.update_services("host", &json!({"lease":{}}));
    assert_eq!(restored.leases.len(), 1);
    restored.update_services("host", &json!({}));
    assert!(restored.leases.is_empty());
}

#[test]
fn repeated_offers_never_forget_an_endpoint_was_confirmed() -> Result<()> {
    let mut f = Fleet::new(
        json!({}),
        json!({"serviceLeases":[
            {"id":"db","alias":"db","device":"pc","consumers":["one"],"phase":"offered"}
        ]}),
    )?;
    let endpoint = json!({"host":"100.65.0.1","port":12345,"token":"a".repeat(64)});
    f.update_services("pc", &json!({"db":{"endpoint":endpoint}}));
    assert_eq!(f.leases[0].phase, LeasePhase::Confirmed);
    for _ in 0..2 {
        assert_eq!(f.offer("pc", &HashSet::new())["leases"][0]["id"], "db");
        assert_eq!(f.leases[0].phase, LeasePhase::Confirmed);
    }
    let mut f = Fleet::new(json!({}), f.durable_data())?;
    assert!(f.endpoints.is_empty());
    f.update_services("pc", &json!({"db":{}}));
    assert_eq!(f.leases[0].phase, LeasePhase::Stopping);
    assert_eq!(f.offer("pc", &HashSet::new())["leases"], json!([]));
    f.update_services("pc", &json!({}));
    assert!(f.leases.is_empty());
    Ok(())
}

#[test]
fn restored_consumers_keep_their_ticket_while_waiting_for_fresh_service_reports() -> Result<()> {
    let mut f = Fleet::new(
        json!({}),
        json!({
            "nodes":{"pc":{"executionVersion":1}},
            "serviceLeases":[{"id":"s","device":"host","alias":"db","phase":"offered","consumers":["j"]}],
            "jobs":[{"id":"j","device":"pc","workflow":"w","status":"running",
                     "cpu":1,"ram":1,"leases":{"db":"s"}}]
        }),
    )?;
    let allowed = HashSet::from(["j".into()]);
    assert_eq!(f.offer("pc", &allowed)["jobs"], json!([]));
    let endpoint = json!({"host":"100.65.0.1","port":12345,"token":"a".repeat(64)});
    let ready = json!({"s":{"endpoint":endpoint}});
    f.update_services("host", &ready);
    let first = f.offer("pc", &allowed)["jobs"][0].clone();
    assert_eq!(first["endpoints"]["db"], endpoint);
    assert!(first["execution"]["ticket"]["id"].is_string());
    let mut data = f.durable_data();
    data["jobs"] = json!([f.jobs[0].to_json()]);
    assert!(!data.to_string().contains(s(&endpoint["token"])));
    let mut f = Fleet::new(json!({}), data)?;
    let waiting = f.offer("pc", &allowed)["jobs"][0].clone();
    assert_eq!(waiting["execution"], first["execution"]);
    assert_eq!(waiting["leases"], json!({"db":"s"}));
    assert_eq!(waiting["endpoints"], json!({}));
    f.update_services("host", &ready);
    let resumed = f.offer("pc", &allowed)["jobs"][0].clone();
    assert_eq!(resumed["execution"], first["execution"]);
    assert_eq!(resumed["endpoints"], first["endpoints"]);
    Ok(())
}
