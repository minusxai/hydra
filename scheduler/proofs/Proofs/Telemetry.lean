import Scheduler
open Aeneas Aeneas.Std Result
open scheduler.telemetry scheduler.persistence

namespace Proofs.Telemetry

theorem execution_ms_write_once_and_nonneg (st en : Std.I64) :
    compute_execution_ms st en true = ok (false, 0#u64) ∧
    (en < st → compute_execution_ms st en false = ok (false, 0#u64)) := by
  refine ⟨?_, ?_⟩
  · simp [compute_execution_ms]
  · intro h; unfold compute_execution_ms; split_ifs <;> simp_all

theorem sample_row_zero_limit_rejected_and_peaks_monotone (r : SampleRowInput) :
    sample_row_update { r with limit := 0#u64 } = ok ⟨false, r.samples, r.peak_mem, r.peak_cpu_bps⟩ ∧
    sample_row_update r ⦃ fun res =>
      r.peak_mem.val ≤ res.peak_mem.val ∧ r.peak_cpu_bps.val ≤ res.peak_cpu_bps.val ∧
      (res.accepted = true →
        r.used.val ≤ res.peak_mem.val ∧ (r.cpu_ok = true → r.cpu_bps.val ≤ res.peak_cpu_bps.val)) ⦄ := by
  constructor
  · simp [sample_row_update]
  · unfold sample_row_update
    by_cases h0 : r.limit = 0#u64
    · simp [h0, WP.spec_ok]
    · simp only [h0, ↓reduceIte]
      have hbody : ∀ ns : Std.U64,
          (do
            let next_mem ← if r.used > r.peak_mem then ok r.used else ok r.peak_mem
            if r.cpu_ok = true then
              if r.cpu_bps > r.peak_cpu_bps then
                ok ({ accepted := true, samples := ns, peak_mem := next_mem, peak_cpu_bps := r.cpu_bps } : SampleUpdate)
              else
                ok ({ accepted := true, samples := ns, peak_mem := next_mem, peak_cpu_bps := r.peak_cpu_bps } : SampleUpdate)
            else
              ok ({ accepted := true, samples := ns, peak_mem := next_mem, peak_cpu_bps := r.peak_cpu_bps } : SampleUpdate))
          ⦃ fun res =>
            r.peak_mem.val ≤ res.peak_mem.val ∧ r.peak_cpu_bps.val ≤ res.peak_cpu_bps.val ∧
            (res.accepted = true →
              r.used.val ≤ res.peak_mem.val ∧ (r.cpu_ok = true → r.cpu_bps.val ≤ res.peak_cpu_bps.val)) ⦄ := by
        intro ns
        by_cases hm : r.used > r.peak_mem <;> cases r.cpu_ok <;> simp only [hm, Bool.false_eq_true, ↓reduceIte, bind_ok]
        · simp [WP.spec_ok]; scalar_tac
        · by_cases hc : r.cpu_bps > r.peak_cpu_bps <;> simp [hc, WP.spec_ok] <;> scalar_tac
        · simp [WP.spec_ok]; scalar_tac
        · by_cases hc : r.cpu_bps > r.peak_cpu_bps <;> simp [hc, WP.spec_ok] <;> scalar_tac
      by_cases hs : r.samples < MAX_SAFE_INT
      · simp only [hs, ↓reduceIte]; step as ⟨ns, _⟩; exact hbody ns
      · simp only [hs, ↓reduceIte, bind_ok]; exact hbody MAX_SAFE_INT

theorem poll_schedule_advances_or_waits (now due okIv errIv : Std.U64) (ok_ : Bool) :
    poll_schedule now due okIv errIv ok_ ⦃ fun res =>
      (res.1 = false → now.val < due.val ∧ res.2 = due) ∧
      (res.1 = true → now.val ≥ due.val ∧ res.2.val ≤ MAX_SAFE_INT.val) ⦄ := by
  unfold poll_schedule
  by_cases hlt : now < due
  · simp only [hlt, ↓reduceIte, WP.spec_ok]; scalar_tac
  · simp only [hlt, ↓reduceIte]
    have hstep : ∀ s : Std.U64,
        (if now ≤ MAX_SAFE_INT then do
            let i ← MAX_SAFE_INT - now
            if s ≤ i then do
              let next ← now + s
              ok (true, next)
            else ok (true, MAX_SAFE_INT)
          else ok (true, MAX_SAFE_INT))
        ⦃ fun res =>
          (res.1 = false → now.val < due.val ∧ res.2 = due) ∧
          (res.1 = true → now.val ≥ due.val ∧ res.2.val ≤ MAX_SAFE_INT.val) ⦄ := by
      intro s
      by_cases hn : now ≤ MAX_SAFE_INT
      · simp only [hn, ↓reduceIte]
        step as ⟨rem, hrem⟩
        by_cases hs : s ≤ rem
        · simp only [hs, ↓reduceIte]; step*
        · simp only [hs, ↓reduceIte, WP.spec_ok]; constructor <;> intro <;> simp_all
      · simp only [hn, ↓reduceIte, WP.spec_ok]; constructor <;> intro <;> simp_all
    cases ok_ <;> simp only [Bool.false_eq_true, ↓reduceIte, bind_ok]
    · exact hstep errIv
    · exact hstep okIv

theorem first_tick_cpu_suppressed_and_clamped (raw : Std.U32) :
    host_cpu_report false raw = ok (0#u32, false) ∧
    host_cpu_report true raw ⦃ fun res => res.1.val ≤ 100 ∧ res.2 = true ⦄ := by
  constructor
  · simp [host_cpu_report]
  · unfold host_cpu_report
    split_ifs <;> simp [WP.spec_ok] <;> scalar_tac

theorem mem_used_never_exceeds_total (tot free : Std.U64) :
    mem_used tot free ⦃ fun u => u.val ≤ tot.val ⦄ := by
  unfold mem_used scheduler.remaining_u64
  split_ifs
  · step*
  · simp [WP.spec_ok]

theorem placement_classification_total_and_exact :
    classify_placement true true = ok Placement.Mixed ∧
    classify_placement true false = ok Placement.Delegated ∧
    classify_placement false true = ok Placement.Hosted ∧
    classify_placement false false = ok Placement.Unknown := by
  simp [classify_placement]

theorem duration_secs_zero_when_nonpositive (cr en : Std.I64) (h : en ≤ cr) :
    duration_secs cr en = ok 0#u64 := by
  simp [duration_secs, h]

theorem eval_excludes_hosted_and_excluded_kinds (hd isCi : Bool) :
    eval_bucket hd true false isCi = ok EvalBucket.Skip ∧
    eval_bucket hd false true isCi = ok EvalBucket.Skip := by
  constructor <;> (simp only [eval_bucket]; split_ifs <;> simp_all)

theorem forecast_excludes_cold_start_ordinals (suc hs : Bool) (st en : Std.I64) :
    forecast_eligible suc AllocMode.Policy hs st en ⦃ fun res => res = (false, 0#u64) ⦄ ∧
    forecast_eligible suc AllocMode.Only false st en ⦃ fun res => res = (false, 0#u64) ⦄ := by
  have hmin : MAX_SAFE_I64.val ≠ IScalar.min .I64 := by simp [MAX_SAFE_I64]; scalar_tac
  constructor
  · unfold forecast_eligible
    simp only [bind_ok]
    step as ⟨neg, _⟩
    by_cases h1 : st ≥ neg <;> by_cases h2 : en ≤ MAX_SAFE_I64 <;>
      cases suc <;> simp [h1, h2, WP.spec_ok]
  · unfold forecast_eligible
    simp only [bind_ok]
    step as ⟨neg, _⟩
    by_cases h1 : st ≥ neg <;> by_cases h2 : en ≤ MAX_SAFE_I64 <;>
      cases suc <;> simp [h1, h2, WP.spec_ok]

theorem backtest_cut_strictly_causal (doneAt jobStart : Std.I64) :
    backtest_ingest doneAt jobStart = ok true ↔ doneAt < jobStart := by
  simp [backtest_ingest]

end Proofs.Telemetry
