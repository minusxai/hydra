// Pure scheduling decisions. The host provides a single snapshot and commits
// the winning reservation synchronously, before examining another ready job.

#![expect(
    clippy::manual_range_contains,
    reason = "Aeneas translates RangeInclusive::contains to an unproved axiom"
)]

pub mod distributed;
pub mod github;
pub mod network;
pub mod persistence;
pub mod services;
pub mod telemetry;
pub mod worker;

pub struct AdmitCheck {
    pub ready: bool,
    pub compatible: bool,
    pub required: u32,
    pub arch: u32,
    pub gpu: u32,
    pub available: u32,
    pub cpu: u32,
    pub usable: u32,
    pub service: u32,
    pub permanent: u32,
    pub ram: u32,
    pub memory: u32,
    pub disk: u32,
    pub storage: u32,
}

pub struct ReplaceCheck {
    pub candidate: AdmitCheck,
    pub occupied: bool,
    pub explore: bool,
    pub cost: u32,
    pub best: u32,
    pub rank: u32,
    pub best_rank: u32,
}

pub struct RequeueLostInput {
    pub running: bool,
    pub hosted: bool,
    pub delivered: bool,
    pub available: bool,
}

pub struct PreflightRetryInput {
    pub running: bool,
    pub delivered: bool,
    pub prepared: bool,
    pub declined: bool,
    pub has_error: bool,
    pub has_exit: bool,
    pub repository: bool,
    pub service_error: bool,
}

pub struct LeaseInvalidInput {
    pub error: bool,
    pub present: bool,
    pub valid: bool,
    pub changed: bool,
    pub ready: bool,
    pub age_ms: u32,
}

pub struct ReservationBlockInput {
    pub active: bool,
    pub runner: bool,
    pub idle: bool,
    pub allow_idle: bool,
    pub cancelling: bool,
}

// Storage consumes only disk. Its consumers account for their own compute.
pub struct VolumeAdmitInput {
    pub online: bool,
    pub compute: bool,
    pub exclusive: bool,
    pub disk: u32,
    pub available_disk: u32,
}

pub struct PersistentServiceInput {
    pub online: bool,
    pub compute: bool,
    pub exclusive: bool,
    pub volume_ready: bool,
    pub cpu: u32,
    pub available_cpu: u32,
    pub ram: u32,
    pub available_ram: u32,
}

// A job may borrow idle CPU from a persistent service. Its sidecars must
// fit within the permanently available CPU budget.
pub fn admit(c: AdmitCheck) -> bool {
    c.ready
        && c.compatible
        && (c.required == 0 || c.required == c.arch)
        && c.gpu <= c.available
        && c.cpu <= c.usable
        && c.service <= c.permanent
        && c.ram <= c.memory
        && c.disk <= c.storage
}

// Milliseconds. A failed infrastructure attempt costs an estimated retry.
// The host bounds all inputs. Use u64 intermediates for the products.
pub fn estimate(
    runtime: u32,
    wait: u32,
    failure_pct: u32,
    pressure_pct: u32,
    discount_pct: u32,
) -> u32 {
    if runtime > 86_400_000
        || wait > 86_400_000
        || failure_pct > 100
        || pressure_pct > 100
        || discount_pct > 100
    {
        return 4_294_967_295;
    }
    let base = runtime as u64;
    let penalty = failure_pct as u64 + pressure_pct as u64;
    let cost = base + wait as u64 + base * penalty / 100;
    (cost - base * (discount_pct as u64) / 100) as u32
}

// Never accept an ineligible challenger, even for exploration. Exploration
// uses a lower rank for less sampled candidates, with a seeded tie break.
pub fn replace(r: ReplaceCheck) -> bool {
    if !admit(r.candidate) {
        return false;
    }
    if !r.occupied {
        return true;
    }
    if r.explore {
        return r.rank < r.best_rank;
    }
    r.cost < r.best
}

// Exponential smoothing. Keep 75% of the preceding estimate.
pub fn update(previous: u32, sample: u32) -> u32 {
    ((previous as u64 * 3 + sample as u64 + 2) / 4) as u32
}

// Exploration cannot send work to a host predicted to be over 25% slower.
pub fn near(cost: u32, fastest: u32) -> bool {
    cost as u64 * 4 <= fastest as u64 * 5
}

// A deterministic sample from a uniformly distributed request identifier.
// A cold start always uses existing operator preferences.
#[expect(
    clippy::manual_is_multiple_of,
    reason = "Aeneas extracts remainder directly but treats is_multiple_of as opaque"
)]
pub fn explore(learned: bool, alternatives: bool, draw: u32) -> bool {
    learned && alternatives && draw % 20 == 0
}

// Recompute each running job's CPU ceiling after persistent services reclaim capacity.
pub fn throttle(request: u32, remaining: u32) -> u32 {
    if request <= remaining {
        request
    } else {
        remaining
    }
}

// Lifecycle transitions use stable numeric codes shared with the host.
// Job states: queued 0, running 1, cancelling 2, succeeded 3, failed 4,
// cancelled 5, interrupted 6. DAG decisions: wait 0, dispatch 1, skip 2.
pub fn dag_step(parent_failed: bool, all_succeeded: bool, wait_main: bool) -> u32 {
    if parent_failed {
        2
    } else if all_succeeded && !wait_main {
        1
    } else {
        0
    }
}

pub fn workflow_state(
    finished: bool,
    failed: bool,
    cancelled: bool,
    cancelling: bool,
    started: bool,
) -> u32 {
    if finished {
        if failed {
            4
        } else if cancelled {
            5
        } else {
            3
        }
    } else if cancelling {
        2
    } else if started {
        1
    } else {
        0
    }
}

pub fn cancel_now(queued: bool, workflow: bool, delivered: bool) -> bool {
    queued || (workflow && !delivered)
}

// A lost contact is never evidence that the worker did not start executing.
pub fn requeue_lost(r: RequeueLostInput) -> bool {
    r.running && !r.hosted && !r.delivered && !r.available
}

// An explicit image mismatch before preparation can revoke a delivered offer.
pub fn retry_preflight(r: PreflightRetryInput) -> bool {
    r.running
        && r.delivered
        && !r.prepared
        && r.declined
        && !r.has_error
        && !r.has_exit
        && !r.repository
        && !r.service_error
}

// A job stopped for running too long failed. Nobody cancelled it.
pub fn completion(
    service_error: bool,
    timed_out: bool,
    cancelling: bool,
    error: bool,
    nonzero: bool,
) -> u32 {
    if service_error {
        6
    } else if timed_out {
        4
    } else if cancelling {
        5
    } else if error {
        6
    } else if nonzero {
        4
    } else {
        3
    }
}

// Zero means the workflow set no limit. Use the one GitHub Actions applies.
pub fn timeout_minutes(requested: u32) -> u32 {
    if requested == 0 {
        360
    } else if requested > 1440 {
        1440
    } else {
        requested
    }
}

/// Whether a job may start before an older one that still waits for room. It may
/// when the older job fits beside it once the jobs ahead of both have finished.
pub fn leaves_room(free: u32, ahead: u32, job: u32, waiting: u32) -> bool {
    job as u64 + waiting as u64 <= free as u64 + ahead as u64
}

pub fn timed_out(running: bool, elapsed_ms: u64, requested_minutes: u32) -> bool {
    running && elapsed_ms >= timeout_minutes(requested_minutes) as u64 * 60_000
}

pub fn expired(active: bool, age_ms: u32) -> bool {
    active && age_ms >= 90_000
}

pub fn release_lease(consumers: u32) -> bool {
    consumers == 0
}

pub fn lease_invalid(r: LeaseInvalidInput) -> bool {
    r.error
        || (r.present && !r.valid)
        || r.changed
        || (!r.present && (r.ready || r.age_ms > 300_000))
}

pub fn service_loss(delivered: bool) -> u32 {
    if delivered {
        2
    } else {
        6
    }
}

// The host counts conflicting work independently of capacity reservations.
pub fn repo_slot(gpu_free: bool, enough_cpu: bool, other_workflow: bool, lanes: u32) -> bool {
    gpu_free && enough_cpu && !other_workflow && lanes < 2
}

// Worker actions: monitor 0, create 1, start 2, interrupt 3, cancel 4,
// kill 5, pause 6, resume 7, collect exit 8. An existing assignment marker
// prevents replay after a crash between marking and starting a container.
pub fn worker_action(state: u32, cancel: bool, marked: bool, has_cpu: bool, retire: bool) -> u32 {
    if state <= 1 {
        if cancel {
            4
        } else if marked {
            3
        } else if state == 0 {
            1
        } else {
            2
        }
    } else if state == 2 {
        if cancel || retire {
            5
        } else if !has_cpu {
            6
        } else {
            0
        }
    } else if state == 3 {
        if has_cpu || cancel {
            7
        } else {
            0
        }
    } else if state == 4 {
        8
    } else {
        0
    }
}

pub fn worker_result(reported: bool, cancel: bool, marked: bool) -> u32 {
    if reported {
        0
    } else if cancel {
        4
    } else if marked {
        3
    } else {
        1
    }
}

// A listener may coexist with new work only when idle sharing is allowed.
// A cancelling listener still owns its reservation until shutdown completes.
pub fn blocks_reservation(r: ReservationBlockInput) -> bool {
    r.active && !(r.runner && r.idle && r.allow_idle && !r.cancelling)
}

pub fn host_available(
    online: bool,
    compute: bool,
    gpu_free: bool,
    has_room: bool,
    conflict: bool,
) -> bool {
    online && compute && gpu_free && has_room && !conflict
}

// Listener status: unknown 0, idle 1, busy 2. Claims outrank stale idle signals.
pub fn worker_listener(claimed: bool, listening: bool, has_listener: bool) -> u32 {
    if claimed {
        2
    } else if listening && has_listener {
        1
    } else {
        0
    }
}

// Recompute from live reservations, never credit a release twice. A reduction
// in the configured budget cannot turn an existing deficit into free capacity.
#[expect(
    clippy::implicit_saturating_sub,
    reason = "Keep subtraction transparent to Aeneas"
)]
pub fn remaining(capacity: u32, reserved: u32) -> u32 {
    if reserved <= capacity {
        capacity - reserved
    } else {
        0
    }
}

// Durations and byte counts use the same clamped subtraction as capacity.
#[expect(
    clippy::implicit_saturating_sub,
    reason = "Keep subtraction transparent to Aeneas"
)]
pub(crate) fn remaining_u64(total: u64, used: u64) -> u64 {
    if used <= total {
        total - used
    } else {
        0
    }
}

pub fn volume_admit(r: VolumeAdmitInput) -> bool {
    r.online && r.compute && !r.exclusive && r.disk > 0 && r.disk <= r.available_disk
}

// The hub supplies unreserved capacity on the volume's owning node.
pub fn persistent_service_admit(r: PersistentServiceInput) -> bool {
    r.online
        && r.compute
        && !r.exclusive
        && r.volume_ready
        && r.cpu > 0
        && r.cpu <= r.available_cpu
        && r.ram > 0
        && r.ram <= r.available_ram
}

// Claim under the fleet lock, recording the nonce before the network request.
pub enum HostedDispatch {
    Ignore,
    Cancel,
    Send,
}

pub fn hosted_dispatch(ended: bool, claimed: bool, cancelling: bool) -> HostedDispatch {
    if ended || claimed {
        HostedDispatch::Ignore
    } else if cancelling {
        HostedDispatch::Cancel
    } else {
        HostedDispatch::Send
    }
}

// Retire an idle listener only on corroborated registration loss. A worker
// claim observed at recheck wins over an earlier offline observation.
pub fn retire_listener(
    same_registration: bool,
    offline_twice: bool,
    listener_present: bool,
    claimed: bool,
) -> bool {
    same_registration && offline_twice && listener_present && !claimed
}
