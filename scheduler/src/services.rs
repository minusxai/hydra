// Verified cache safety, eviction, worker preparation, service network
// isolation, source verification, mount ACL and secret isolation rules.

pub enum CacheCmdAction {
    Keep,
    Remove,
    KeepWithError,
}

pub enum PrepState {
    None,
    Starting,
    Ready,
    Saving,
}

pub enum FinishAction {
    StartSave,
    WaitSave,
    EmitExit,
}

pub enum NetMode {
    None,
    Bridge,
    JobPrivate,
}

pub enum WorkdirMode {
    CacheRestore,
    Checkout,
    Volume,
    Tmpfs,
}

pub enum ServiceNetMode {
    NativeRelay,
    JobPrivate,
    WorkflowHome,
}

pub enum PreflightVerdict {
    Ok,
    Incompatible,
    HardError,
}

pub enum ServiceReadiness {
    Ready,
    Starting,
    Failed,
}

pub enum CacheOpKind {
    Budget,
    DeleteEntry,
    PruneBefore,
}

pub const MAX_CACHE_BUDGET: u64 = 1_099_511_627_776; // 1 TiB

pub struct CacheScope {
    pub manual: bool,
    pub source_id: u64,
    pub is_pr: bool,
    pub pr_number: u64,
    pub arch: u32,
}

pub struct ManageCacheInput {
    pub online: bool,
    pub has_cache: bool,
    pub inference_only: bool,
    pub pending_cmd: bool,
    pub op: CacheOpKind,
    pub budget_bytes: u64,
    pub entry_exists: bool,
    pub entry_busy: bool,
    pub before_ms: u64,
    pub now_ms: u64,
}

pub struct CacheEvictCand {
    pub users: u32,
    pub superseded: bool,
    pub last_used: i64,
    pub created: i64,
}

pub struct CacheEvictBest {
    pub has_best: bool,
    pub superseded: bool,
    pub last_used: i64,
    pub created: i64,
}

pub struct SaveCacheInput {
    pub exit_zero: bool,
    pub running: bool,
    pub active: bool,
    pub budget: u64,
    pub was_exact_hit: bool,
    pub exact_exists_now: bool,
}

pub struct CacheSpecInput {
    pub is_linux: bool,
    // Persistent volume mounted at /work.
    pub has_volume: bool,
    pub has_workflow: bool,
    pub has_scope: bool,
    pub n_caches: u32,
    pub n_paths: u32,
    pub n_restore: u32,
    pub has_overlap: bool,
    pub uses_hash_files: bool,
    pub checkout: bool,
}

pub struct MountInput {
    pub count: u32,
    pub is_mac: bool,
    pub mac_volumes_ok: bool,
    pub linux_safe_target: bool,
    pub overlaps_prior: bool,
    pub host_dir_valid: bool,
    pub is_ro: bool,
    pub in_writable: bool,
}

pub struct SecretJobInput {
    pub has_repo_grant: bool,
    pub has_job_grant: bool,
    pub checkout: bool,
    pub local_only: bool,
    pub is_linux: bool,
    // Persistent volume mounted at /work.
    pub has_volume: bool,
    pub pr_number: u64,
    pub has_merge: bool,
    pub allowed_event: bool,
    pub no_caches: bool,
    // Additional workflow mounts from the worker configuration.
    pub no_volumes: bool,
    pub no_services: bool,
    pub key_count: u32,
    pub all_keys_granted: bool,
}

pub fn cache_scope_equal(a: CacheScope, b: CacheScope) -> bool {
    if a.arch != b.arch || a.manual != b.manual {
        false
    } else if a.manual {
        true
    } else {
        a.source_id == b.source_id && a.is_pr == b.is_pr && (!a.is_pr || a.pr_number == b.pr_number)
    }
}

// Saving always uses cache_scope_equal. Restoring also lets a pull request
// borrow from its own repository's main scope on the same architecture.
pub fn cache_scope_readable(job: CacheScope, entry: CacheScope) -> bool {
    let borrows_main = !job.manual
        && !entry.manual
        && job.is_pr
        && !entry.is_pr
        && job.source_id == entry.source_id
        && job.arch == entry.arch;
    borrows_main || cache_scope_equal(job, entry)
}

// Higher wins and zero never restores: own exact key, main's exact key, own
// prefix match, main's prefix match.
pub fn cache_restore_rank(own: bool, readable: bool, exact: bool, prefix: bool) -> u32 {
    if !readable {
        0
    } else if exact {
        if own {
            4
        } else {
            3
        }
    } else if prefix {
        if own {
            2
        } else {
            1
        }
    } else {
        0
    }
}

pub fn cache_warmth_entry(readable_paths: bool, exact: bool, template_or_prefix: bool) -> u32 {
    if !readable_paths {
        0
    } else if exact {
        10
    } else if template_or_prefix {
        1
    } else {
        0
    }
}

pub fn manage_cache_admit(r: ManageCacheInput) -> bool {
    if !r.online || !r.has_cache || r.inference_only || r.pending_cmd {
        return false;
    }
    match r.op {
        CacheOpKind::Budget => r.budget_bytes <= MAX_CACHE_BUDGET,
        CacheOpKind::DeleteEntry => r.entry_exists && !r.entry_busy,
        CacheOpKind::PruneBefore => r.before_ms > 0 && r.before_ms <= r.now_ms,
    }
}

// Fail fast without evicting any entries when pinned bytes + extra already exceed budget.
pub fn cache_can_admit_extra(pinned: u64, extra: u64, budget: u64) -> bool {
    if extra == 0 {
        true
    } else if extra > budget {
        false
    } else {
        pinned <= budget - extra
    }
}

pub fn cache_needs_eviction(used: u64, extra: u64, budget: u64, count: u32) -> bool {
    if extra > budget || used > budget - extra {
        true
    } else if extra > 0 {
        count >= 256
    } else {
        count > 256
    }
}

// An in-use (pinned) cache entry is never eligible for eviction.
pub fn cache_evict_eligible(users_count: u32) -> bool {
    users_count == 0
}

// Superseded snapshots go first, so frequent saves under one template cannot
// push out the newest snapshot of another. Then least recently used.
pub fn cache_evict_better(cand: CacheEvictCand, best: CacheEvictBest) -> bool {
    if !cache_evict_eligible(cand.users) {
        false
    } else if !best.has_best {
        true
    } else if cand.superseded != best.superseded {
        cand.superseded
    } else if cand.last_used != best.last_used {
        cand.last_used < best.last_used
    } else {
        cand.created < best.created
    }
}

pub fn cache_cmd_entry_action(
    already_acked: bool,
    is_single_entry: bool,
    matches: bool,
    pinned: bool,
) -> CacheCmdAction {
    if already_acked || !matches {
        CacheCmdAction::Keep
    } else if !pinned {
        CacheCmdAction::Remove
    } else if is_single_entry {
        CacheCmdAction::KeepWithError
    } else {
        CacheCmdAction::Keep
    }
}

pub fn can_save_cache(r: SaveCacheInput) -> bool {
    r.exit_zero && r.running && r.active && r.budget > 0 && !r.was_exact_hit && !r.exact_exists_now
}

pub fn cache_spec_admit(r: CacheSpecInput) -> bool {
    r.is_linux
        && !r.has_volume
        && r.has_workflow
        && r.has_scope
        && r.n_caches <= 4
        && r.n_paths >= 1
        && r.n_paths <= 8
        && r.n_restore <= 8
        && !r.has_overlap
        && (!r.uses_hash_files || r.checkout)
}

pub fn finish_step(state: PrepState, has_cache: bool, save_done: bool) -> FinishAction {
    match state {
        PrepState::Ready => {
            if has_cache {
                FinishAction::StartSave
            } else {
                FinishAction::EmitExit
            }
        }
        PrepState::Saving => {
            if save_done {
                FinishAction::EmitExit
            } else {
                FinishAction::WaitSave
            }
        }
        PrepState::None | PrepState::Starting => FinishAction::EmitExit,
    }
}

pub fn select_network(has_secrets: bool, grant_net: bool, has_services: bool) -> NetMode {
    if has_secrets {
        if grant_net {
            NetMode::Bridge
        } else {
            NetMode::None
        }
    } else if has_services {
        NetMode::JobPrivate
    } else {
        NetMode::None
    }
}

pub fn select_workdir(has_caches: bool, has_checkout: bool, has_volume: bool) -> WorkdirMode {
    if has_caches {
        WorkdirMode::CacheRestore
    } else if has_checkout {
        WorkdirMode::Checkout
    } else if has_volume {
        WorkdirMode::Volume
    } else {
        WorkdirMode::Tmpfs
    }
}

pub fn service_network_mode(is_native: bool, declared_reuse: bool) -> ServiceNetMode {
    if is_native {
        ServiceNetMode::NativeRelay
    } else if declared_reuse {
        ServiceNetMode::WorkflowHome
    } else {
        ServiceNetMode::JobPrivate
    }
}

pub fn preflight_verdict(
    pinned: bool,
    expected_supported: bool,
    image_matches: bool,
    pull_failed: bool,
    manifest_mismatch: bool,
) -> PreflightVerdict {
    if !pinned {
        if pull_failed {
            PreflightVerdict::HardError
        } else {
            PreflightVerdict::Ok
        }
    } else if !expected_supported {
        PreflightVerdict::HardError
    } else if pull_failed {
        if manifest_mismatch {
            PreflightVerdict::Incompatible
        } else {
            PreflightVerdict::HardError
        }
    } else if image_matches {
        PreflightVerdict::Ok
    } else {
        PreflightVerdict::Incompatible
    }
}

pub fn container_readiness(running: bool, healthy: bool, unhealthy: bool) -> ServiceReadiness {
    if !running || unhealthy {
        ServiceReadiness::Failed
    } else if healthy {
        ServiceReadiness::Ready
    } else {
        ServiceReadiness::Starting
    }
}

pub fn sweep_net_disconnect(net_wanted: bool, container_wanted: bool) -> bool {
    !net_wanted && container_wanted
}

pub fn revision_verified(is_pr: bool, pr_exact_parents: bool, main_is_ancestor: bool) -> bool {
    if is_pr {
        pr_exact_parents
    } else {
        main_is_ancestor
    }
}

pub fn mount_admit(r: MountInput) -> bool {
    let target_ok = if r.is_mac {
        r.mac_volumes_ok
    } else {
        r.linux_safe_target
    };
    r.count < 8 && target_ok && !r.overlaps_prior && r.host_dir_valid && (r.is_ro || r.in_writable)
}

pub fn use_repo_image(
    checkout: bool,
    local_only: bool,
    has_image: bool,
    valid_image: bool,
) -> bool {
    checkout && local_only && has_image && valid_image
}

// Unified worker/compile secret-job admission boundary: PRs, non-Linux, non-local,
// or jobs with persistent storage, caches, mounts or services can never receive secrets.
pub fn secret_job_admit(r: SecretJobInput) -> bool {
    r.has_repo_grant
        && r.has_job_grant
        && r.checkout
        && r.local_only
        && r.is_linux
        && !r.has_volume
        && r.pr_number == 0
        && !r.has_merge
        && r.allowed_event
        && r.no_caches
        && r.no_volumes
        && r.no_services
        && r.key_count >= 1
        && r.key_count <= 16
        && r.all_keys_granted
}

pub fn valid_secret_file_len(is_file: bool, len: u64) -> bool {
    is_file && len >= 1 && len <= 65_536
}
