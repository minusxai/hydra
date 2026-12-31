// The operator creates a stopped container locally. Only its immutable ID can
// receive a grant. The hub never receives the image, argv or host bindings.
use super::*;
use crate::application::ContainerState;
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
/// A local service's identity and compute request. Only the worker holds the launch manifest.
pub(super) struct Request {
    /// Immutable container ID. Imported reservations use a non-startable placeholder until discovery.
    pub id: String,
    /// Persistent files on the same node.
    pub volume: VolumeId,
    /// Display name from the local container engine.
    pub name: String,
    /// Requested CPU cores.
    pub cpu: u32,
    /// Requested memory in GiB.
    pub ram: u32,
}

#[derive(Deserialize)]
struct Report {
    #[serde(flatten)]
    request: Request,
    state: ContainerState,
    usage: f64,
}

/// A durable claim tied to a container. A missing scan invalidates live
/// evidence but cannot free a grant that may already have been delivered.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Reservation {
    /// Worker that owns this reservation.
    pub node: String,
    /// Identity and budget checked on each report.
    #[serde(flatten)]
    pub request: Request,
    /// The hub has reserved capacity for this instance.
    pub granted: bool,
    /// Fresh evidence from the worker. Missing after a restart or an incomplete scan.
    #[serde(skip)]
    pub live: Option<ContainerState>,
    /// CPU cores in use. Only a running service can lend its idle cores.
    #[serde(skip)]
    usage: f64,
}

impl Reservation {
    pub fn restored(node: String, request: Request) -> Self {
        Self {
            node,
            request,
            granted: true,
            live: None,
            usage: 0.,
        }
    }

    pub fn charged_cpu(&self) -> f64 {
        let limit = f64::from(self.request.cpu);
        if self.live == Some(ContainerState::Running) {
            self.usage.clamp(0., limit)
        } else {
            limit
        }
    }
}

impl Fleet {
    pub(super) fn reservations<'a>(
        &'a self,
        node: &'a str,
    ) -> impl Iterator<Item = &'a Reservation> {
        self.persistent
            .iter()
            .filter(move |p| p.node == node && p.granted)
    }

    pub(super) fn reconcile_persistent(&mut self, node: &str, body: &Value) -> Result<()> {
        let Some(rows) = body
            .get("persistent")
            .filter(|_| body["volumeVersion"] == 1 && !truth(&body["engineDown"]))
        else {
            for p in self.persistent.iter_mut().filter(|p| p.node == node) {
                p.live = None;
            }
            return Ok(());
        };
        let reports = Vec::<Report>::deserialize(rows).context("Invalid service inventory")?;
        let mut seen = HashSet::new();
        let mut next = Vec::new();
        for Report {
            request,
            state,
            usage,
        } in reports
        {
            ensure!(
                valid_hex(&request.id, 64)
                    && seen.insert(request.id.clone())
                    && request.cpu > 0
                    && request.ram > 0
                    && text(&request.name, 128)
                    && usage.is_finite()
                    && usage >= 0.,
                "Invalid persistent service"
            );
            ensure!(
                self.volumes
                    .iter()
                    .any(|v| v.id == request.volume && v.device == node),
                "Service volume does not belong to worker"
            );
            let prior = self.persistent.iter().find(|p| p.request.id == request.id);
            if let Some(p) = prior {
                ensure!(
                    p.node == node && p.request == request,
                    "Service identity changed"
                );
            }
            // Account for running containers discovered after a hub restore
            // before considering any new requests in this same scan.
            let granted = state == ContainerState::Running || prior.is_some_and(|p| p.granted);
            next.push(Reservation {
                node: node.to_owned(),
                request,
                granted,
                live: Some(state),
                usage,
            });
        }
        self.persistent.retain(|p| p.node != node);
        let start = self.persistent.len();
        self.persistent.extend(next);
        for i in start..self.persistent.len() {
            let p = &self.persistent[i];
            let instance = p.service();
            if !matches!(
                instance.status,
                service::ServiceStatus::Pending | service::ServiceStatus::Starting
            ) {
                continue;
            }
            let d = self.device(node)?;
            let ready = self
                .volumes
                .iter()
                .any(|v| v.id == p.request.volume && v.status == VolumeStatus::Ready);
            // A retry can count its own reservation once. A smaller node
            // budget or newly discovered service may already have consumed
            // part of it. Free CPU is clamped after borrowing, so check both
            // permanent reservations and the load currently charged to jobs.
            let committed = n(&d["reserved"]) + n(&d["serviceCpu"]);
            let headroom = n(&d["cpu"]) - committed.max(n(&d["used"]));
            let free_cpu = n(&d["free"]).min(headroom);
            let available = |free: f64, held: u32| {
                (free
                    + if instance.reserved {
                        f64::from(held)
                    } else {
                        0.
                    }) as u32
            };
            let admit = scheduler::persistent_service_admit(scheduler::PersistentServiceInput {
                online: truth(&d["online"]) && capabilities::container_ready(&d),
                compute: !truth(&d["inferenceOnly"]),
                exclusive: truth(&d["exclusive"]),
                volume_ready: ready,
                cpu: instance.budget.cpu,
                available_cpu: available(free_cpu, instance.budget.cpu),
                ram: instance.budget.ram,
                available_ram: available(n(&d["ramFree"]), instance.budget.ram),
            });
            if instance.reserved && !admit {
                self.persistent[i].live = None;
            } else {
                self.persistent[i].granted = admit;
            }
        }
        Ok(())
    }
}

#[test]
fn start_retries_need_current_readiness_but_reuse_the_same_reservation() -> Result<()> {
    let mut f = Fleet::new(json!({"pc":{"cpu":2,"ram":3,"disk":4}}), json!({}))?;
    let mut report = json!({"volumeVersion":1,"arch":"x64"});
    f.report("pc", &report, "")?;
    let volume = f.create(&json!({"name":"test","device":"pc","disk":4}))?;
    let id = s(&volume["id"]);
    let key = "c".repeat(64);
    report["volumes"] = json!({(id):{"ready":true}});
    report["persistent"] = json!([{"id":key,"volume":id,"name":"app","cpu":2,"ram":3,
        "state":"created","usage":0.}]);
    assert_eq!(f.report("pc", &report, "")?["persistent"], json!([key]));
    for cause in [
        json!({"volumes":{(id):{"error":"mount failed"}}}),
        json!({"linuxError":"offline"}),
    ] {
        let mut outage = report.clone();
        merge(&mut outage, cause);
        assert_eq!(f.report("pc", &outage, "")?["persistent"], json!([]));
        let svc = &f.resources()["services"][0];
        assert_eq!(svc["reserved"], true);
        assert_eq!(svc["status"], "unavailable");
        assert_eq!(f.device("pc")?["ramFree"], 0);
        assert_eq!(f.report("pc", &report, "")?["persistent"], json!([key]));
    }
    Ok(())
}

#[test]
fn retries_withhold_a_reserved_start_that_no_longer_fits() -> Result<()> {
    let mut f = Fleet::new(json!({"pc":{"cpu":4,"ram":4,"disk":8}}), json!({}))?;
    let mut report = json!({"volumeVersion":1,"arch":"x64"});
    f.report("pc", &report, "")?;
    let volume = f.create(&json!({"name":"test","device":"pc","disk":4}))?;
    let id = s(&volume["id"]);
    let key = "c".repeat(64);
    let intent = json!({"id":key,"volume":id,"name":"app","cpu":2,"ram":2,
        "state":"created","usage":0.});
    report["volumes"] = json!({(id):{"ready":true}});
    report["persistent"] = json!([intent]);
    assert_eq!(f.report("pc", &report, "")?["persistent"], json!([key]));
    for (cpu, ram, first) in [(3, 1, true), (1, 3, false), (3, 3, true)] {
        let running = json!({"id":"d".repeat(64),"volume":id,"name":"other","cpu":cpu,
            "ram":ram,"state":"running","usage":0.});
        let mut over = report.clone();
        over["persistent"] = if first {
            json!([intent, running])
        } else {
            json!([running, intent])
        };
        assert_eq!(f.report("pc", &over, "")?["persistent"], json!([]));
        let inventory = f.resources();
        let held = arr(&inventory["services"])
            .iter()
            .find(|svc| svc["id"] == key)
            .unwrap();
        assert_eq!(held["reserved"], true);
        assert_eq!(held["status"], "unavailable");
        assert_eq!(f.report("pc", &report, "")?["persistent"], json!([key]));
    }

    // A job clamps the displayed free CPU to zero, masking a budget deficit.
    let job = f.submit(&json!({"device":"pc","command":"true","cpu":2,"ram":2}))?;
    assert_eq!(job["status"], "running");
    f.config["pc"]["cpu"] = json!(3);
    assert_eq!(f.device("pc")?["free"], 0);
    assert_eq!(f.report("pc", &report, "")?["persistent"], json!([]));
    f.config["pc"]["cpu"] = json!(4);
    assert_eq!(f.report("pc", &report, "")?["persistent"], json!([key]));
    Ok(())
}
