// Both workers and the public inventory observe the same service decisions.
// The durable inputs differ because only dependencies need a set of consumers.
use super::*;
use crate::application::ContainerState;
use crate::job::ServiceSpec;
use serde::Serialize;

/// Who keeps the service alive and what ends its reservation.
#[derive(Serialize)]
#[serde(tag = "lifetime", rename_all = "camelCase")]
pub(super) enum Lifetime<'a> {
    /// The operator starts and stops this service on the volume owner.
    Persistent {
        /// Files retained across stops and restarts.
        volume: &'a VolumeId,
    },
    /// The last consumer leaving triggers teardown.
    OnDemand {
        /// Active jobs holding the lease.
        consumers: usize,
    },
}

impl Lifetime<'_> {
    pub(super) fn should_stop(&self) -> bool {
        match self {
            Self::Persistent { .. } => false,
            Self::OnDemand { consumers } => scheduler::release_lease(*consumers as u32),
        }
    }
}

/// Current evidence about a service, independent of its lifetime.
#[derive(Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) enum ServiceStatus {
    /// Awaiting capacity on the target node.
    Pending,
    /// Resources are reserved but readiness has not been reported.
    Starting,
    /// The worker has reported a running service or a usable endpoint.
    Ready,
    /// Shutdown requested. Capacity remains held until cleanup.
    Stopping,
    /// The worker is unreachable, the report is missing or the process cannot start.
    Unavailable,
}

/// Demand resolved once from a service's request and its runtime defaults.
#[derive(Serialize)]
pub(super) struct ServiceBudget {
    /// Requested CPU cores.
    pub cpu: u32,
    /// Requested memory in GiB.
    pub ram: u32,
    /// Additional scratch disk in GiB. A mounted volume pays for its own storage.
    #[serde(skip)]
    pub disk: u32,
    /// Device memory required by the service in GiB.
    #[serde(skip)]
    pub gpu_memory: u32,
}

impl ServiceBudget {
    pub(super) fn on_demand(spec: &ServiceSpec) -> Self {
        let r = spec.resources();
        Self {
            cpu: r.cpu.unwrap_or(1),
            ram: r.ram.unwrap_or(1),
            disk: r.disk.unwrap_or(1),
            gpu_memory: r.gpu_memory.unwrap_or(0),
        }
    }
}

/// An instance with a reservation decision and an independent observation.
#[derive(Serialize)]
pub(super) struct Service<'a> {
    /// Stable ID of the service instance.
    pub id: &'a str,
    /// Application name or the dependency alias declared in the workflow.
    name: &'a str,
    /// Worker that runs this process.
    pub node: &'a str,
    /// Resolved demand. The public inventory includes CPU and memory.
    #[serde(flatten)]
    pub budget: ServiceBudget,
    /// Policy determining when to keep or release capacity.
    #[serde(flatten)]
    pub lifetime: Lifetime<'a>,
    /// The hub holds capacity, even if the worker cannot be reached.
    pub reserved: bool,
    /// Latest lifecycle observation.
    pub status: ServiceStatus,
}

impl Service<'_> {
    // A persistent grant authorizes a single start. A dependency needs a
    // continuing offer while it serves jobs, including after it becomes ready.
    pub(super) fn should_offer(&self) -> bool {
        self.reserved
            && !self.lifetime.should_stop()
            && match self.status {
                ServiceStatus::Starting => true,
                ServiceStatus::Ready => matches!(self.lifetime, Lifetime::OnDemand { .. }),
                _ => false,
            }
    }
}

impl Reservation {
    pub(super) fn service(&self) -> Service<'_> {
        let r = &self.request;
        Service {
            id: &r.id,
            name: &r.name,
            node: &self.node,
            budget: ServiceBudget {
                cpu: r.cpu,
                ram: r.ram,
                disk: 0,
                gpu_memory: 0,
            },
            lifetime: Lifetime::Persistent { volume: &r.volume },
            reserved: self.granted,
            status: match self.live {
                None | Some(ContainerState::Unavailable) => ServiceStatus::Unavailable,
                Some(ContainerState::Created) if !self.granted => ServiceStatus::Pending,
                Some(ContainerState::Created) => ServiceStatus::Starting,
                Some(ContainerState::Running) => ServiceStatus::Ready,
            },
        }
    }
}

impl ServiceLease {
    pub(super) fn lifetime(&self) -> Lifetime<'static> {
        Lifetime::OnDemand {
            consumers: self.consumers.len(),
        }
    }

    pub(super) fn service(&self, endpoint: bool) -> Service<'_> {
        Service {
            id: &self.id,
            name: &self.alias,
            node: &self.device,
            budget: ServiceBudget::on_demand(&self.spec),
            lifetime: self.lifetime(),
            reserved: true,
            status: if self.phase == lease::LeasePhase::Stopping {
                ServiceStatus::Stopping
            } else if endpoint {
                ServiceStatus::Ready
            } else {
                ServiceStatus::Starting
            },
        }
    }
}

impl Fleet {
    pub(super) fn services(&self) -> impl Iterator<Item = Service<'_>> {
        self.persistent.iter().map(Reservation::service).chain(
            self.leases
                .iter()
                .map(|l| l.service(self.endpoints.contains_key(&l.id))),
        )
    }

    pub(super) fn service_inventory(&self, online: &HashSet<&str>) -> Vec<Service<'_>> {
        self.services()
            .map(|mut svc| {
                if !online.contains(svc.node) && svc.status != ServiceStatus::Stopping {
                    svc.status = ServiceStatus::Unavailable;
                }
                svc
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_lifetimes_hold_the_same_compute_until_confirmed_absence() -> Result<()> {
        let id = VolumeId::new();
        let container = "b".repeat(64);
        let mut f = Fleet::new(
            json!({"pc":{"cpu":4,"ram":6,"disk":10}}),
            json!({
                "nodes":{"pc":{"seen":now()}},
                "volumes":[{"device":"pc","id":id,"name":"files","disk":4,"status":"ready"}],
                "persistent":[{"node":"pc","id":container,"name":"editor","cpu":2,"ram":3,
                    "volume":id,"granted":true}],
                "serviceLeases":[{"device":"pc","id":"dep","alias":"model","consumers":["job"],
                    "offered":true,"spec":{"requires":{"cpu":2,"ram":3,"disk":1,"gpuMemory":8}}}]
            }),
        )?;
        let inventory = f.resources();
        for svc in arr(&inventory["services"]) {
            assert_eq!(svc["reserved"], true);
            assert_eq!(svc["cpu"], 2);
            assert_eq!(svc["ram"], 3);
        }
        assert_eq!(
            inventory["nodes"][0]["available"],
            json!({"cpu":0,"ram":0,"disk":5})
        );
        assert_eq!(f.device("pc")?["gpuReserved"], 8);
        // The consumer is gone, but an offered dependency is still held.
        f.release_unused();
        assert_eq!(f.resources()["services"][1]["status"], "stopping");
        assert!(!f.services().any(|svc| svc.should_offer()));
        f.update_services("pc", &Value::Null);
        f.reconcile_persistent("pc", &json!({}))?;
        assert_eq!(f.device("pc")?["ramFree"], 0);
        f.update_services("pc", &json!({}));
        assert_eq!(f.device("pc")?["ramFree"], 3);
        assert_eq!(f.device("pc")?["gpuReserved"], 0);
        f.reconcile_persistent("pc", &json!({"volumeVersion":1,"persistent":[]}))?;
        assert_eq!(
            f.resources()["nodes"][0]["available"],
            json!({"cpu":4,"ram":6,"disk":6})
        );
        Ok(())
    }
}
