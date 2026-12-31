// Verified distributed fleet, volume, service-lease, hosted-isolation and
// workflow compilation decisions. Every function is translated to Lean via
// Charon and Aeneas. The safety invariants proved about them are in proofs/.

pub enum RunnerState {
    Unknown,
    Idle,
    Busy,
}

pub enum VolumeStatus {
    Creating,
    Ready,
    Deleting,
    Error,
}

pub enum VolumeTransition {
    KeepCreating,
    KeepReady,
    KeepDeleting,
    KeepError,
    Remove,
}

pub enum CancelDecision {
    Reject,
    CancelNow,
    MarkCancelling,
}

pub enum UnplacedAction {
    Interrupt,
    WaitRunner,
    WaitService,
    WaitCapacity,
}

pub enum EventKind {
    Manual,
    Push,
    PullRequest,
    WorkflowDispatch,
    Schedule,
}

pub enum LlamaParam {
    CtxSize,
    Parallel,
    BatchSize,
    UbatchSize,
    CtxCheckpoints,
}

pub struct VersionCheck {
    pub has_min: bool,
    pub has_actual: bool,
    pub act_maj: u32,
    pub act_min: u32,
    pub act_pat: u32,
    pub req_maj: u32,
    pub req_min: u32,
    pub req_pat: u32,
}

pub struct CancelJobInput {
    pub queued: bool,
    pub running: bool,
    pub protected: bool,
    pub is_workflow: bool,
    pub delivered: bool,
}

pub struct ReplenishInput {
    pub valid_slug: bool,
    pub engine_error: bool,
    pub has_prior: bool,
    pub prior_ended: bool,
    pub prior_succeeded: bool,
    pub prior_retired: bool,
    pub age_since_end_ms: u32,
}

pub struct ReuseLeaseInput {
    pub want_reuse: bool,
    pub same_workflow: bool,
    pub stopping: bool,
    pub same_alias: bool,
    pub same_spec: bool,
    pub host_online: bool,
}

pub struct UnplacedInput {
    pub is_workflow: bool,
    pub has_rejections: bool,
    pub can_host: bool,
    pub fits: bool,
    pub blocked_runner: bool,
    pub pending_service: bool,
}

pub struct TriggerAdmitInput {
    pub event: EventKind,
    pub has_on: bool,
    pub all_triggers_valid: bool,
    pub contains_event: bool,
    pub only_dispatch: bool,
    pub has_filters: bool,
}

pub fn node_online(has_seen: bool, age_ms: u32, has_error: bool) -> bool {
    has_seen && age_ms < 30_000 && !has_error
}

pub fn effective_gpu_available(
    live: bool,
    gpu_reserved: bool,
    req_gpu: u32,
    has_metric: bool,
    metric_gpu: u32,
) -> u32 {
    if req_gpu == 0 || (live && gpu_reserved) || !has_metric {
        0
    } else {
        metric_gpu
    }
}

pub fn cache_discount(warmth: u32) -> u32 {
    if warmth >= 13 {
        25
    } else {
        warmth * 2
    }
}

pub fn pressure_pct(used_centis: u32, cpu_centis: u32) -> u32 {
    if cpu_centis == 0 {
        0
    } else {
        let p = ((used_centis as u64) * 20 + (cpu_centis as u64) / 2) / (cpu_centis as u64);
        if p > 100 {
            100
        } else {
            p as u32
        }
    }
}

// Lexicographic (major, minor, patch) comparison avoids decimal-packing carry bugs.
pub fn version_enough(r: VersionCheck) -> bool {
    if !r.has_min {
        true
    } else if !r.has_actual {
        false
    } else if r.act_maj != r.req_maj {
        r.act_maj > r.req_maj
    } else if r.act_min != r.req_min {
        r.act_min > r.req_min
    } else {
        r.act_pat >= r.req_pat
    }
}

pub fn can_remove_volume(exists: bool, has_service: bool, has_open_job: bool) -> bool {
    exists && !has_service && !has_open_job
}

pub fn volume_step(
    state: VolumeStatus,
    removed: bool,
    has_error: bool,
    ready: bool,
) -> VolumeTransition {
    match state {
        VolumeStatus::Deleting => {
            if removed {
                VolumeTransition::Remove
            } else if has_error {
                VolumeTransition::KeepError
            } else {
                VolumeTransition::KeepDeleting
            }
        }
        VolumeStatus::Creating => {
            if has_error {
                VolumeTransition::KeepError
            } else if ready {
                VolumeTransition::KeepReady
            } else {
                VolumeTransition::KeepCreating
            }
        }
        VolumeStatus::Ready => {
            if has_error {
                VolumeTransition::KeepError
            } else {
                VolumeTransition::KeepReady
            }
        }
        VolumeStatus::Error => {
            if ready && !has_error {
                VolumeTransition::KeepReady
            } else {
                VolumeTransition::KeepError
            }
        }
    }
}

pub fn volume_slot_free(volume_ready: bool, active_jobs: u32) -> bool {
    volume_ready && active_jobs == 0
}

pub fn cancel_job_decision(r: CancelJobInput) -> CancelDecision {
    if (!r.queued && !r.running) || r.protected {
        CancelDecision::Reject
    } else if crate::cancel_now(r.queued, r.is_workflow, r.delivered) {
        CancelDecision::CancelNow
    } else {
        CancelDecision::MarkCancelling
    }
}

// Once a single-use Actions runner claims a job (Busy), it never reverts to Idle or Unknown.
pub fn next_runner_state(current: RunnerState, reported: RunnerState) -> RunnerState {
    match current {
        RunnerState::Busy => RunnerState::Busy,
        RunnerState::Unknown | RunnerState::Idle => reported,
    }
}

pub fn should_retire_runner(
    done: bool,
    is_runner: bool,
    reported_retired: bool,
    state: RunnerState,
) -> bool {
    let not_busy = match state {
        RunnerState::Busy => false,
        RunnerState::Unknown | RunnerState::Idle => true,
    };
    done && is_runner && reported_retired && not_busy
}

pub fn replenish_runner(r: ReplenishInput) -> bool {
    r.valid_slug
        && !r.engine_error
        && (!r.has_prior
            || (r.prior_ended
                && (r.prior_succeeded || r.prior_retired || r.age_since_end_ms > 60_000)))
}

pub fn endpoint_host_authorized(
    restricted_owner: bool,
    has_endpoint: bool,
    peer_present: bool,
    host_matches_peer: bool,
) -> bool {
    !restricted_owner || !has_endpoint || (peer_present && host_matches_peer)
}

pub fn volume_permitted(in_volumes: bool, is_ro: bool, in_writable: bool) -> bool {
    in_volumes && (is_ro || in_writable)
}

pub fn can_reuse_lease(r: ReuseLeaseInput) -> bool {
    r.want_reuse && r.same_workflow && !r.stopping && r.same_alias && r.same_spec && r.host_online
}

pub fn retain_lease_on_release(stopping: bool, offered: bool) -> bool {
    !stopping || offered
}

pub fn retain_lease_on_report(stopping: bool, report_present: bool) -> bool {
    !stopping || report_present
}

pub fn is_tailnet_cgnat(o0: u8, o1: u8) -> bool {
    o0 == 100 && o1 >= 64 && o1 <= 127
}

pub fn valid_service_endpoint(ip_v4: bool, o0: u8, o1: u8, port: u32, valid_token: bool) -> bool {
    ip_v4 && is_tailnet_cgnat(o0, o1) && port >= 1 && port <= 65_535 && valid_token
}

pub fn deliver_job_with_leases(has_leases: bool, all_ready: bool, delivered: bool) -> bool {
    !has_leases || all_ready || delivered
}

pub fn hosted_slot_available(
    is_workflow: bool,
    can_host: bool,
    active_hosted: u32,
    limit: u32,
) -> bool {
    is_workflow && can_host && active_hosted < limit
}

pub fn unplaced_action(r: UnplacedInput) -> UnplacedAction {
    if r.is_workflow && r.has_rejections && !r.can_host && !r.fits {
        UnplacedAction::Interrupt
    } else if r.blocked_runner {
        UnplacedAction::WaitRunner
    } else if r.pending_service {
        UnplacedAction::WaitService
    } else {
        UnplacedAction::WaitCapacity
    }
}

pub fn matrix_product_step(rows: u32, axis_len: u32) -> u32 {
    if axis_len == 0 || axis_len > 64 || rows > 64 {
        0
    } else {
        let next = (rows as u64) * (axis_len as u64);
        if next > 64 {
            0
        } else {
            next as u32
        }
    }
}

pub fn matrix_admit_limits(fail_fast: bool, axes: u32, final_rows: u32) -> bool {
    !fail_fast && axes <= 16 && final_rows >= 1 && final_rows <= 64
}

pub fn cron_utc_minute(min: u32, hour: u32) -> u32 {
    if min < 60 && hour < 24 {
        hour * 60 + min
    } else {
        1440
    }
}

pub fn trigger_admit(r: TriggerAdmitInput) -> bool {
    match r.event {
        EventKind::Manual => {
            !r.has_on || (r.all_triggers_valid && r.only_dispatch && !r.has_filters)
        }
        EventKind::Schedule => r.has_on && r.all_triggers_valid && r.contains_event,
        EventKind::Push | EventKind::PullRequest | EventKind::WorkflowDispatch => {
            r.has_on && r.all_triggers_valid && r.contains_event && !r.has_filters
        }
    }
}

pub fn compile_budget_floor(is_macos: bool, req_cpu: u32, req_ram: u32) -> (u32, u32) {
    let min_cpu = if is_macos { 2 } else { 1 };
    let min_ram = if is_macos { 4 } else { 1 };
    let cpu = if req_cpu > min_cpu { req_cpu } else { min_cpu };
    let ram = if req_ram > min_ram { req_ram } else { min_ram };
    (cpu, ram)
}

pub fn cache_key_len_ok(out_len: u32, has_hash: bool, token_len: u32) -> bool {
    if !has_hash {
        out_len <= 512
    } else if token_len > out_len {
        false
    } else {
        out_len - token_len <= 448
    }
}

pub fn llama_param_valid(param: LlamaParam, val: u32) -> bool {
    if val == 0 {
        return false;
    }
    match param {
        LlamaParam::CtxSize => val <= 262_144,
        LlamaParam::Parallel => val <= 16,
        LlamaParam::BatchSize | LlamaParam::UbatchSize => val <= 8_192,
        LlamaParam::CtxCheckpoints => val <= 32,
    }
}

pub fn yaml_budget_charge(remaining: u64, cost: u64) -> (bool, u64) {
    if cost <= remaining {
        (true, remaining - cost)
    } else {
        (false, 0)
    }
}

/// Each offer carries the last revision committed by the hub. A worker
/// acknowledges that revision with its next observation. Duplicate or delayed
/// observations cannot advance the same execution twice, even after restart.
pub enum Observation {
    /// Discard a stale report or one for a closed execution.
    Ignore,
    /// Accept progress and return the next ticket revision.
    Advance(u64),
    /// Accept a terminal report and close this execution.
    Finish,
}

pub fn observe_execution(
    current: u64,
    acknowledged: u64,
    active: bool,
    finished: bool,
) -> Observation {
    if !active || current != acknowledged {
        Observation::Ignore
    } else if finished {
        Observation::Finish
    } else if current == 0xffff_ffff_ffff_ffff {
        Observation::Ignore
    } else {
        Observation::Advance(current + 1)
    }
}
