// Verified telemetry sanitization, metric monotonicity, observer placement
// classification, offline evaluation cohorts and causal backtest cuts.

use crate::persistence::{MAX_SAFE_I64, MAX_SAFE_INT};

pub enum Placement {
    Unknown,
    Hosted,
    Delegated,
    Mixed,
}

pub enum EvalBucket {
    Skip,
    LocalCi,
    OtherLocal,
}

pub enum AllocMode {
    Estimate,
    Explore,
    Only,
    Policy,
}

pub struct SampleUpdate {
    pub accepted: bool,
    pub samples: u64,
    pub peak_mem: u64,
    pub peak_cpu_bps: u32,
}

pub struct SampleRowInput {
    pub limit: u64,
    pub used: u64,
    pub samples: u64,
    pub peak_mem: u64,
    pub cpu_ok: bool,
    pub cpu_bps: u32,
    pub peak_cpu_bps: u32,
}

pub fn compute_execution_ms(start: i64, end: i64, already_set: bool) -> (bool, u64) {
    if already_set || start <= 0 || end < start || end > MAX_SAFE_I64 {
        (false, 0)
    } else {
        (true, (end - start) as u64)
    }
}

pub fn sample_row_update(r: SampleRowInput) -> SampleUpdate {
    if r.limit == 0 {
        return SampleUpdate {
            accepted: false,
            samples: r.samples,
            peak_mem: r.peak_mem,
            peak_cpu_bps: r.peak_cpu_bps,
        };
    }
    let next_samples = if r.samples < MAX_SAFE_INT {
        r.samples + 1
    } else {
        MAX_SAFE_INT
    };
    let next_mem = if r.used > r.peak_mem {
        r.used
    } else {
        r.peak_mem
    };
    let next_cpu = if r.cpu_ok && r.cpu_bps > r.peak_cpu_bps {
        r.cpu_bps
    } else {
        r.peak_cpu_bps
    };
    SampleUpdate {
        accepted: true,
        samples: next_samples,
        peak_mem: next_mem,
        peak_cpu_bps: next_cpu,
    }
}

pub fn poll_schedule(now_ms: u64, due_ms: u64, ok_iv: u64, err_iv: u64, ok: bool) -> (bool, u64) {
    if now_ms < due_ms {
        (false, due_ms)
    } else {
        let step = if ok { ok_iv } else { err_iv };
        let next = if now_ms <= MAX_SAFE_INT && step <= MAX_SAFE_INT - now_ms {
            now_ms + step
        } else {
            MAX_SAFE_INT
        };
        (true, next)
    }
}

// First tick has no prior CPU baseline; suppress cpuPct and report 0 load.
pub fn host_cpu_report(measured: bool, raw_pct: u32) -> (u32, bool) {
    if !measured {
        (0, false)
    } else if raw_pct > 100 {
        (100, true)
    } else {
        (raw_pct, true)
    }
}

pub fn mem_used(total: u64, free: u64) -> u64 {
    crate::remaining_u64(total, free)
}

pub fn classify_placement(local: bool, hosted: bool) -> Placement {
    if local && hosted {
        Placement::Mixed
    } else if local {
        Placement::Delegated
    } else if hosted {
        Placement::Hosted
    } else {
        Placement::Unknown
    }
}

pub fn duration_secs(created_ms: i64, end_ms: i64) -> u64 {
    if end_ms <= created_ms || created_ms < -MAX_SAFE_I64 || end_ms > MAX_SAFE_I64 {
        0
    } else {
        let diff = (end_ms - created_ms) as u64;
        if diff <= MAX_SAFE_INT - 500 {
            (diff + 500) / 1000
        } else {
            diff / 1000
        }
    }
}

pub fn eval_bucket(has_dev: bool, is_hosted: bool, excluded_kind: bool, is_ci: bool) -> EvalBucket {
    if !has_dev || is_hosted || excluded_kind {
        EvalBucket::Skip
    } else if is_ci {
        EvalBucket::LocalCi
    } else {
        EvalBucket::OtherLocal
    }
}

// Cold-start ordinals (Policy, or Only with 0 prior samples) are excluded from forecast errors.
pub fn forecast_eligible(
    succeeded: bool,
    mode: AllocMode,
    has_samples: bool,
    start: i64,
    end: i64,
) -> (bool, u64) {
    let mode_ok = match mode {
        AllocMode::Estimate | AllocMode::Explore => true,
        AllocMode::Only => has_samples,
        AllocMode::Policy => false,
    };
    let time_ok = start >= -MAX_SAFE_I64 && end <= MAX_SAFE_I64 && start <= end;
    if succeeded && mode_ok && time_ok {
        (true, (end - start) as u64)
    } else {
        (false, 0)
    }
}

// Strict causal backtest cut: only observations completed strictly before job start enter history.
pub fn backtest_ingest(done_at: i64, job_start: i64) -> bool {
    done_at < job_start
}
