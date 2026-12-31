// Verified persistence, checkpointing, SQLite archival, pagination, cleanup
// receipt admission and performance learning ledger decisions.

pub const MAX_SAFE_INT: u64 = 9_007_199_254_740_991; // 2^53 - 1
pub const MAX_SAFE_I64: i64 = 9_007_199_254_740_991;
pub const MAX_DURATION_MS: u32 = 86_400_000;

pub enum BlockAction {
    Skip,
    Append,
    NewBlock,
}

pub enum LedgerMode {
    Skip,
    Incremental,
    Replay,
}

pub struct ProfileRow {
    pub runtime: u32,
    pub wait: u32,
    pub failures: u32,
    pub samples: u64,
}

pub struct CleanupReceiptInput {
    pub idx: u32,
    pub ms_valid: bool,
    pub found: bool,
    pub ended: bool,
    pub same_dev: bool,
    pub already_set: bool,
}

pub struct ObservationInput {
    pub excluded_kind: bool,
    pub is_hosted: bool,
    pub interrupted: bool,
    pub succeeded: bool,
    pub start: i64,
    pub end: i64,
}

pub struct ProfileUpdateInput {
    pub has_rt: bool,
    pub rt: u32,
    pub has_w: bool,
    pub w: u32,
    pub fail: u32,
    pub samples: u64,
    pub dur: u64,
    pub wait: u64,
    pub failed: bool,
}

pub fn valid_hydrated_job(found: bool, ended: bool, id_match: bool) -> bool {
    found && ended && id_match
}

pub fn validate_cursor(is_null: bool, val: i64) -> (bool, u64) {
    if is_null {
        (true, MAX_SAFE_INT)
    } else if val >= 1 && val <= MAX_SAFE_I64 {
        (true, val as u64)
    } else {
        (false, 0)
    }
}

pub fn sum_cache_bytes(acc: u64, entry: i64) -> (bool, u64) {
    if entry < 0 || entry > MAX_SAFE_I64 {
        (false, acc)
    } else {
        let e = entry as u64;
        if acc <= MAX_SAFE_INT && e <= MAX_SAFE_INT - acc {
            (true, acc + e)
        } else {
            (false, acc)
        }
    }
}

pub fn append_transition(has_prior: bool, same: bool) -> bool {
    !has_prior || !same
}

pub fn sample_block_action(
    is_job: bool,
    has_block: bool,
    block_len: u32,
    last_sampled: bool,
    same_fields: bool,
) -> BlockAction {
    if is_job && has_block && last_sampled && same_fields {
        BlockAction::Skip
    } else if has_block && block_len < 120 {
        BlockAction::Append
    } else {
        BlockAction::NewBlock
    }
}

// Late cleanup receipts are write-once, bounded to 256 per batch, and strictly device-scoped.
pub fn admit_cleanup_receipt(r: CleanupReceiptInput) -> bool {
    r.idx < 256 && r.ms_valid && r.found && r.ended && r.same_dev && !r.already_set
}

pub fn list_page_has_more(fetched: u32) -> (u32, bool) {
    if fetched > 40 {
        (40, true)
    } else {
        (fetched, false)
    }
}

pub fn observation_eligible(r: ObservationInput) -> bool {
    let status_ok = r.interrupted || r.succeeded;
    let time_ok = r.start >= -MAX_SAFE_I64 && r.end <= MAX_SAFE_I64 && r.start <= r.end;
    !r.excluded_kind && !r.is_hosted && status_ok && time_ok
}

pub fn clamp_obs_wait(start: i64, end: i64, has_offer: bool, offer: i64) -> u64 {
    if !has_offer || end <= start || offer <= start {
        0
    } else if offer >= end {
        (end - start) as u64
    } else {
        (offer - start) as u64
    }
}

pub fn update_profile(r: ProfileUpdateInput) -> ProfileRow {
    let next_samples = if r.samples < MAX_SAFE_INT {
        r.samples + 1
    } else {
        MAX_SAFE_INT
    };
    let clamped_fail = if r.fail <= 100 { r.fail } else { 100 };
    if r.failed {
        let next_fail = crate::update(clamped_fail, 100);
        ProfileRow {
            runtime: r.rt,
            wait: r.w,
            failures: next_fail,
            samples: next_samples,
        }
    } else {
        let raw_rt = if r.dur > r.wait { r.dur - r.wait } else { 1 };
        let clipped_rt = if raw_rt < 1 {
            1
        } else if raw_rt > MAX_DURATION_MS as u64 {
            MAX_DURATION_MS
        } else {
            raw_rt as u32
        };
        let clipped_w = if r.wait > MAX_DURATION_MS as u64 {
            MAX_DURATION_MS
        } else {
            r.wait as u32
        };
        let next_rt = if r.has_rt {
            let base = if r.rt >= 1 && r.rt <= MAX_DURATION_MS {
                r.rt
            } else {
                clipped_rt
            };
            crate::update(base, clipped_rt)
        } else {
            clipped_rt
        };
        let next_w = if r.has_w {
            let base = if r.w <= MAX_DURATION_MS {
                r.w
            } else {
                clipped_w
            };
            crate::update(base, clipped_w)
        } else {
            clipped_w
        };
        let next_fail = crate::update(clamped_fail, 0);
        ProfileRow {
            runtime: next_rt,
            wait: next_w,
            failures: next_fail,
            samples: next_samples,
        }
    }
}

pub fn ledger_mode(inserted: bool, has_prior: bool, prior_at: i64, obs_at: i64) -> LedgerMode {
    if !inserted {
        LedgerMode::Skip
    } else if !has_prior || prior_at <= obs_at {
        LedgerMode::Incremental
    } else {
        LedgerMode::Replay
    }
}

pub fn accept_replay(replayed_samples: u64, prior_samples: u64) -> bool {
    prior_samples < MAX_SAFE_INT && replayed_samples == prior_samples + 1
}

pub fn record_obs(ended: bool, has_alloc: bool, observed: bool) -> bool {
    ended && has_alloc && !observed
}
