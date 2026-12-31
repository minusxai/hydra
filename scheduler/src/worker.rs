// Verified worker lifecycle, container observation, host adapter, capacity
// lock, and accelerator/GPU/Llama/Tart/transport execution decisions.

pub enum DispatchTarget {
    Host,
    Guest,
    Container,
}

pub enum RegKind {
    None,
    Online,
    Offline,
    Busy,
}

pub enum HealthGate {
    SkipBusy,
    SkipRateLimit,
    SkipRateLimitUnknown,
    Probe,
}

pub enum LeaseAcquire {
    Reuse,
    BusyForeign,
    SpawnNew,
}

pub enum CapWait {
    Ready,
    RetryBusy,
    Failed,
}

pub enum RepoStep {
    Done,
    Cancel,
    Timeout,
    Wait,
}

pub enum CudaStep {
    Clear,
    Reuse,
    Probe,
}

pub enum GpuStart {
    Deny,
    Reuse,
    Reprobe,
}

pub enum TartAction {
    PollRunning,
    CancelImmediate,
    InterruptMarked,
    WaitRecovery,
    Spawn,
}

pub enum BootStep {
    Cancel,
    Ready,
    Exited,
    Timeout,
    Wait,
}

pub enum Handshake {
    Reject,
    Probe,
    Tunnel,
}

pub enum RelayPath {
    Ready,
    Tcp,
    Other,
}

pub enum RelayReply {
    SignalReady,
    ReadyDone,
    OpenTunnel,
    Reject,
}

pub fn verify_hub_identity(
    running: bool,
    node_ok: bool,
    peer_match: bool,
    has_self_ip: bool,
) -> bool {
    running && node_ok && peer_match && has_self_ip
}

// Look again sooner while the container engine is failing, and at once when
// the clock was set back.
pub fn platform_probe_due(now_ms: u64, last_ms: u64, failing: bool) -> bool {
    let every = if failing { 10_000 } else { 30_000 };
    now_ms < last_ms || now_ms - last_ms > every
}

pub fn dispatch_target(is_host: bool, is_macos: bool) -> DispatchTarget {
    if is_host {
        DispatchTarget::Host
    } else if is_macos {
        DispatchTarget::Guest
    } else {
        DispatchTarget::Container
    }
}

// The host monitor also reconciles its process marker after a terminal report.
pub fn should_reconcile(is_host: bool, terminal: bool) -> bool {
    is_host || !terminal
}

// A responsive engine can still refuse to stop a workload. Release the
// reservation only after removal or an independent observation of absence.
pub fn reconcile_failure_step(failures: u32, stopped: bool) -> (u32, bool) {
    let next = if failures < 1_000_000 {
        failures + 1
    } else {
        1_000_000
    };
    let set_error = next >= 3 && stopped;
    (next, set_error)
}

pub struct ListenerObsInput {
    pub was_busy: bool,
    pub marker_io_err: bool,
    pub marked: bool,
    pub has_worker: bool,
    pub has_listener: bool,
    pub log_ok: bool,
    pub log_claimed: bool,
    pub log_listening: bool,
    pub was_idle: bool,
}

pub struct RegistrationInput {
    pub len: u32,
    pub total: u32,
    pub id: u64,
    pub name_ok: bool,
    pub has_busy: bool,
    pub busy: bool,
    pub status_online: bool,
    pub status_offline: bool,
}

pub struct RepoIsolationInput {
    pub cache_ok: bool,
    pub distro_ok: bool,
    pub lane_ok: bool,
    pub lane_listed: bool,
    pub user_ok: bool,
    pub not_root: bool,
    pub push_neq_pr: bool,
}

pub struct ElfRelayInput {
    pub magic_ok: bool,
    pub class64: bool,
    pub little_endian: bool,
    pub version1: bool,
    pub machine: u16,
    pub arch_is_arm64: bool,
    pub size: u64,
}

// Sticky busy observer: once busy or marked, never reverts to idle or unknown;
// marker IO errors fail closed to unknown (0).
pub fn observe_listener_state(r: ListenerObsInput) -> u32 {
    if r.was_busy {
        2
    } else if r.marker_io_err {
        0
    } else {
        let claimed = r.marked || r.has_worker || (r.log_ok && r.log_claimed);
        let listening = r.log_ok && (r.log_listening || (r.was_idle && !r.log_claimed));
        crate::worker_listener(claimed, listening, r.has_listener)
    }
}

pub fn classify_registration(r: RegistrationInput) -> RegKind {
    if r.len != 1 || r.total != 1 || r.id == 0 || !r.name_ok || !r.has_busy {
        RegKind::None
    } else if r.busy {
        RegKind::Busy
    } else if r.status_online {
        RegKind::Online
    } else if r.status_offline {
        RegKind::Offline
    } else {
        RegKind::None
    }
}

pub fn listener_health_gate(busy: bool, elapsed_ms: u64, has_offline: bool) -> HealthGate {
    if busy {
        HealthGate::SkipBusy
    } else if elapsed_ms < 20_000 {
        if has_offline {
            HealthGate::SkipRateLimitUnknown
        } else {
            HealthGate::SkipRateLimit
        }
    } else {
        HealthGate::Probe
    }
}

pub fn listener_offline_streak(
    last_id: u64,
    probe_id: u64,
    elapsed_ms: u64,
    kind: RegKind,
) -> bool {
    let is_offline = match kind {
        RegKind::Offline => true,
        RegKind::None | RegKind::Online | RegKind::Busy => false,
    };
    is_offline && last_id != 0 && last_id == probe_id && elapsed_ms <= 40_000
}

pub fn container_cpu_centis(limit_centis: u32) -> u32 {
    if limit_centis >= 1 {
        limit_centis
    } else {
        1
    }
}

// A process limit is an opt-in for Linux jobs. Threads count towards it.
pub fn job_pids_ok(is_linux: bool, pids: u32) -> bool {
    is_linux && pids >= 1 && pids <= 2048
}

// Zero means the job asked for nothing. The ceiling holds for any request.
pub fn container_pids(requested: u32) -> u32 {
    if requested == 0 {
        128
    } else if requested > 2048 {
        2048
    } else {
        requested
    }
}

// A volume mount does not grant scheduling priority.
pub fn container_shares() -> u32 {
    64
}

pub fn should_update_limit(phase: u32, cached_centis: u32, next_centis: u32) -> bool {
    phase == 2 && cached_centis != next_centis
}

pub fn lease_acquire_check(occupied: bool, same_workflow: bool, alive: bool) -> LeaseAcquire {
    if !occupied {
        LeaseAcquire::SpawnNew
    } else if !same_workflow {
        LeaseAcquire::BusyForeign
    } else if alive {
        LeaseAcquire::Reuse
    } else {
        LeaseAcquire::SpawnNew
    }
}

pub fn capacity_cmd_step(ready_line: bool, exit_code: i32) -> CapWait {
    if ready_line {
        CapWait::Ready
    } else if exit_code == 2 {
        CapWait::RetryBusy
    } else {
        CapWait::Failed
    }
}

pub fn lease_release_count(users: u32) -> (u32, bool) {
    if users <= 1 {
        (0, true)
    } else {
        (users - 1, false)
    }
}

pub fn repo_isolation_ok(r: RepoIsolationInput) -> bool {
    r.cache_ok
        && r.distro_ok
        && r.lane_ok
        && r.lane_listed
        && r.user_ok
        && r.not_root
        && r.push_neq_pr
}

pub fn repo_wait_step(exited: bool, cancelled: bool, elapsed_s: u32) -> RepoStep {
    if exited {
        RepoStep::Done
    } else if cancelled {
        RepoStep::Cancel
    } else if elapsed_s >= 1_860 {
        RepoStep::Timeout
    } else {
        RepoStep::Wait
    }
}

pub fn cuda_cache_step(is_cuda: bool, has_prior: bool, age_s: u64) -> CudaStep {
    if !is_cuda {
        CudaStep::Clear
    } else if has_prior && age_s < 300 {
        CudaStep::Reuse
    } else {
        CudaStep::Probe
    }
}

pub fn gpu_start_step(
    has_flags: bool,
    is_cuda: bool,
    req_gib: u64,
    free_gib: u64,
    age_s: u64,
) -> GpuStart {
    if !is_cuda || req_gib == 0 || free_gib < req_gib {
        GpuStart::Deny
    } else if has_flags && age_s < 300 {
        GpuStart::Reuse
    } else {
        GpuStart::Reprobe
    }
}

pub fn tart_reconcile(
    has_task: bool,
    cancelling: bool,
    marked: bool,
    recovered: bool,
) -> TartAction {
    if has_task {
        TartAction::PollRunning
    } else if !recovered {
        // A previous worker may still own a guest. Even a stop-only offer
        // must wait until recovery has accounted for it.
        TartAction::WaitRecovery
    } else if cancelling {
        TartAction::CancelImmediate
    } else if marked {
        TartAction::InterruptMarked
    } else {
        TartAction::Spawn
    }
}

pub fn tart_recover_vm(owned: bool, is_base: bool) -> bool {
    owned && !is_base
}

pub fn tart_boot_step(cancelled: bool, elapsed_s: u32, vm_alive: bool, ready: bool) -> BootStep {
    if cancelled {
        BootStep::Cancel
    } else if ready {
        BootStep::Ready
    } else if !vm_alive {
        BootStep::Exited
    } else if elapsed_s >= 150 {
        BootStep::Timeout
    } else {
        BootStep::Wait
    }
}

pub fn tart_admit(cpu: u64, ram: u64, services_empty: bool, xcode_ok: bool) -> bool {
    cpu >= 2 && ram >= 4 && ram <= 18_014_398_509_481_983 && services_empty && xcode_ok
}

pub fn metal_free_mib(page_size: u64, free: u64, inactive: u64, file_backed: u64) -> u64 {
    let extra = if inactive >= file_backed {
        inactive
    } else {
        file_backed
    };
    if page_size == 0
        || page_size > 1_048_576
        || free > 1_000_000_000_000
        || extra > 1_000_000_000_000
    {
        return 0;
    }
    let bytes = page_size * (free + extra);
    let mib = bytes / 1_048_576;
    crate::remaining_u64(mib, 1024)
}

pub fn gpu_budget_gib(is_metal: bool, total_mib: u64, free_mib: u64, os_mib: u64) -> (u64, u64) {
    let capped_free = if free_mib <= total_mib {
        free_mib
    } else {
        total_mib
    };
    let effective_free = if is_metal && os_mib < capped_free {
        os_mib
    } else {
        capped_free
    };
    (total_mib / 1024, effective_free / 1024)
}

pub fn model_root_ok(is_abs: bool, is_dir: bool, overlaps_writable: bool) -> bool {
    is_abs && is_dir && !overlaps_writable
}

pub fn llama_fit_ok(used_mib: u64, budget_gib: u64, device_mib: u64) -> bool {
    let cap = if budget_gib <= 18_014_398_509_481_983 {
        let budget_mib = budget_gib * 1024;
        if budget_mib <= device_mib {
            budget_mib
        } else {
            device_mib
        }
    } else {
        device_mib
    };
    used_mib > 0 && used_mib <= cap
}

pub fn llama_handshake(token_ok: bool, mode: u8) -> Handshake {
    if !token_ok {
        Handshake::Reject
    } else if mode == 0 {
        Handshake::Probe
    } else if mode == 1 {
        Handshake::Tunnel
    } else {
        Handshake::Reject
    }
}

pub fn relay_can_accept(active: u32) -> bool {
    active < 64
}

pub fn relay_route(path: RelayPath, ready_pending: bool) -> RelayReply {
    match path {
        RelayPath::Ready => {
            if ready_pending {
                RelayReply::SignalReady
            } else {
                RelayReply::ReadyDone
            }
        }
        RelayPath::Tcp => RelayReply::OpenTunnel,
        RelayPath::Other => RelayReply::Reject,
    }
}

pub fn attach_admit(net_ok: bool, alias_ok: bool, is_localhost: bool) -> bool {
    net_ok && alias_ok && !is_localhost
}

pub fn valid_elf_relay(r: ElfRelayInput) -> bool {
    let expected_machine: u16 = if r.arch_is_arm64 { 183 } else { 62 };
    r.magic_ok
        && r.class64
        && r.little_endian
        && r.version1
        && r.machine == expected_machine
        && r.size >= 1
        && r.size <= 100_663_296
}
