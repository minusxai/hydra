import Scheduler
open Aeneas Aeneas.Std Result
open scheduler.persistence

namespace Proofs.Persistence

theorem hydrated_job_requires_ended_and_matching_id (f e m : Bool) :
    valid_hydrated_job f e m = ok true ↔ f ∧ e ∧ m := by
  simp only [valid_hydrated_job]; split_ifs <;> simp_all

theorem cursor_in_safe_range (isNull : Bool) (v : Std.I64) :
    validate_cursor isNull v ⦃ fun res =>
      res.1 = true → 1 ≤ res.2.val ∧ res.2.val ≤ MAX_SAFE_INT.val ⦄ := by
  unfold validate_cursor
  split_ifs
  · simp [WP.spec_ok, MAX_SAFE_INT]
  · step*
    simp_all only [MAX_SAFE_INT, MAX_SAFE_I64]
    scalar_tac
  · simp [WP.spec_ok]
  · simp [WP.spec_ok]

theorem sum_cache_bytes_overflow_safe (acc : Std.U64) (entry : Std.I64) :
    sum_cache_bytes acc entry ⦃ fun res =>
      res.1 = true → res.2.val ≤ MAX_SAFE_INT.val ∧ entry.val ≥ 0 ⦄ := by
  unfold sum_cache_bytes
  by_cases h1 : entry < 0#i64
  · simp [h1, WP.spec_ok]
  · by_cases h2 : entry > MAX_SAFE_I64
    · simp [h1, h2, WP.spec_ok]
    · simp only [h1, h2, ↓reduceIte]
      step*

theorem duplicate_transition_not_appended :
    append_transition true true = ok false ∧
    append_transition false true = ok true := by
  simp [append_transition]

theorem sample_block_caps_at_120_and_drops_duplicates (bl : Std.U32) :
    sample_block_action true true bl true true = ok BlockAction.Skip ∧
    (bl ≥ 120#u32 → sample_block_action false true bl false false = ok BlockAction.NewBlock) := by
  refine ⟨?_, ?_⟩
  · simp [sample_block_action]
  · intro h; unfold sample_block_action
    have hlt : ¬(bl < 120#u32) := by scalar_tac
    simp [hlt]

theorem cleanup_receipt_write_once_device_scoped_and_capped (r : CleanupReceiptInput) :
    (r.idx ≥ 256#u32 → admit_cleanup_receipt r = ok false) ∧
    admit_cleanup_receipt { r with same_dev := false } = ok false ∧
    admit_cleanup_receipt { r with already_set := true } = ok false := by
  refine ⟨?_, ?_, ?_⟩
  · intro h; unfold admit_cleanup_receipt
    have hlt : ¬(r.idx < 256#u32) := by scalar_tac
    simp [hlt]
  · simp only [admit_cleanup_receipt]; split_ifs <;> simp_all
  · simp only [admit_cleanup_receipt]; split_ifs <;> simp_all

theorem list_page_caps_at_40_and_cursor_iff_more (fetched : Std.U32) :
    list_page_has_more fetched ⦃ fun res =>
      res.1.val ≤ 40 ∧ (res.2 = true ↔ fetched.val > 40) ⦄ := by
  unfold list_page_has_more
  split_ifs <;> simp [WP.spec_ok] <;> scalar_tac

theorem observation_excludes_hosted_and_non_infra_failures (r : ObservationInput) :
    observation_eligible { r with is_hosted := true } ⦃ fun b => b = false ⦄ ∧
    observation_eligible { r with interrupted := false, succeeded := false } ⦃ fun b => b = false ⦄ := by
  have hmin : MAX_SAFE_I64.val ≠ IScalar.min .I64 := by simp [MAX_SAFE_I64]; scalar_tac
  constructor
  · unfold observation_eligible
    cases r.interrupted <;> cases r.succeeded <;>
      simp only [Bool.false_eq_true, ↓reduceIte, bind_ok] <;>
      (step as ⟨neg, _⟩;
       by_cases h1 : r.start ≥ neg <;> by_cases h2 : r.end ≤ MAX_SAFE_I64 <;>
       cases r.excluded_kind <;> simp [h1, h2, WP.spec_ok])
  · unfold observation_eligible
    simp only [Bool.false_eq_true, ↓reduceIte, bind_ok]
    step as ⟨neg, _⟩
    by_cases h1 : r.start ≥ neg <;> by_cases h2 : r.end ≤ MAX_SAFE_I64 <;>
    cases r.excluded_kind <;> cases r.is_hosted <;> simp [h1, h2, WP.spec_ok]

theorem clamp_obs_wait_bounded_by_duration (st en off : Std.I64) (ho : Bool)
    (h1 : st.val ≥ -MAX_SAFE_I64.val) (h2 : en.val ≤ MAX_SAFE_I64.val) :
    clamp_obs_wait st en ho off ⦃ fun w => w.val ≤ (en.val - st.val).toNat ⦄ := by
  unfold clamp_obs_wait
  cases ho
  · simp [WP.spec_ok]
  · by_cases he : en ≤ st
    · simp [he, WP.spec_ok]
    · by_cases hlo : off ≤ st
      · simp [he, hlo, WP.spec_ok]
      · by_cases hhi : off ≥ en
        · simp only [he, hlo, hhi, ↓reduceIte]
          have hsub : en.val - st.val ≤ Std.I64.max ∧ Std.I64.min ≤ en.val - st.val := by
            simp only [MAX_SAFE_I64] at h1 h2; scalar_tac
          step*
        · simp only [he, hlo, hhi, ↓reduceIte]
          have hsub : off.val - st.val ≤ Std.I64.max ∧ Std.I64.min ≤ off.val - st.val := by
            simp only [MAX_SAFE_I64] at h1 h2; scalar_tac
          step*; scalar_tac

private theorem update_exact (a b : Std.U32) :
    scheduler.update a b ⦃ fun r => r.val = (3 * a.val + b.val + 2) / 4 ⦄ := by
  unfold scheduler.update
  step*

private theorem update_in_range (a b : Std.U32) :
    scheduler.update a b ⦃ fun r => min a.val b.val ≤ r.val ∧ r.val ≤ max a.val b.val ⦄ := by
  step with update_exact
  omega

theorem update_profile_failure_preserves_rt_and_wait (r : ProfileUpdateInput)
    (hsam : r.samples ≤ MAX_SAFE_INT) :
    update_profile { r with failed := true } ⦃ fun row =>
      row.runtime = r.rt ∧ row.wait = r.w ∧ row.failures.val ≤ 100 ∧ row.samples.val ≥ r.samples.val ⦄ := by
  unfold update_profile
  by_cases hs : r.samples < MAX_SAFE_INT
  · simp only [hs, ↓reduceIte]
    step as ⟨ns, hns⟩
    by_cases hf : r.fail ≤ 100#u32 <;> simp only [hf, ↓reduceIte, bind_ok] <;>
      (step with update_in_range; simp; scalar_tac)
  · simp only [hs, ↓reduceIte, bind_ok]
    by_cases hf : r.fail ≤ 100#u32 <;> simp only [hf, ↓reduceIte, bind_ok] <;>
      (step with update_in_range; simp; scalar_tac)

theorem update_profile_success_bounds_all_fields (r : ProfileUpdateInput) :
    update_profile { r with failed := false } ⦃ fun row =>
      1 ≤ row.runtime.val ∧ row.runtime.val ≤ MAX_DURATION_MS.val ∧
      row.wait.val ≤ MAX_DURATION_MS.val ∧ row.failures.val ≤ 100 ⦄ := by
  have hsub : ∀ ns : Std.U64, ∀ cf : Std.U32, cf.val ≤ 100 →
      (do
        let raw_rt ← if r.dur > r.wait then r.dur - r.wait else ok 1#u64
        let clipped_rt ←
          if raw_rt < 1#u64 then ok 1#u32
          else do
            let i ← lift (UScalar.cast UScalarTy.U64 MAX_DURATION_MS)
            if raw_rt > i then ok MAX_DURATION_MS else ok (UScalar.cast UScalarTy.U32 raw_rt)
        let i ← lift (UScalar.cast UScalarTy.U64 MAX_DURATION_MS)
        let clipped_w ← if r.wait > i then ok MAX_DURATION_MS else ok (UScalar.cast UScalarTy.U32 r.wait)
        let next_rt ←
          if r.has_rt = true then do
            let base ←
              if r.rt ≥ 1#u32 then if r.rt ≤ MAX_DURATION_MS then ok r.rt else ok clipped_rt
              else ok clipped_rt
            scheduler.update base clipped_rt
          else ok clipped_rt
        let next_w ←
          if r.has_w = true then do
            let base ← if r.w ≤ MAX_DURATION_MS then ok r.w else ok clipped_w
            scheduler.update base clipped_w
          else ok clipped_w
        let next_fail ← scheduler.update cf 0#u32
        ok ({ runtime := next_rt, wait := next_w, failures := next_fail, samples := ns } : ProfileRow)) ⦃ fun row =>
          1 ≤ row.runtime.val ∧ row.runtime.val ≤ MAX_DURATION_MS.val ∧
          row.wait.val ≤ MAX_DURATION_MS.val ∧ row.failures.val ≤ 100 ⦄ := by
    intro ns cf hcf
    have hraw : (if r.dur > r.wait then r.dur - r.wait else ok 1#u64) ⦃ fun res => res.val ≥ 1 ⦄ := by
      split_ifs
      · step*
      · simp [WP.spec_ok]
    step with hraw as ⟨raw_rt, hraw_ge⟩
    have hcrt : (if raw_rt < 1#u64 then ok 1#u32
        else do
          let i ← lift (UScalar.cast UScalarTy.U64 MAX_DURATION_MS)
          if raw_rt > i then ok MAX_DURATION_MS else ok (UScalar.cast UScalarTy.U32 raw_rt))
        ⦃ fun c => 1 ≤ c.val ∧ c.val ≤ MAX_DURATION_MS.val ⦄ := by
      split_ifs
      · simp [WP.spec_ok, MAX_DURATION_MS]
      · step* <;> simp_all only [MAX_DURATION_MS] <;> scalar_tac
    step with hcrt as ⟨crt, hcrt_lo, hcrt_hi⟩
    step*
    have hcw : (if r.wait > i then ok MAX_DURATION_MS else ok (UScalar.cast UScalarTy.U32 r.wait))
        ⦃ fun c => c.val ≤ MAX_DURATION_MS.val ⦄ := by
      split_ifs
      · simp [WP.spec_ok]
      · simp [WP.spec_ok, MAX_DURATION_MS] at *; scalar_tac
    step with hcw as ⟨cw, hcw_hi⟩
    have hnrt : (if r.has_rt = true then do
        let base ← if r.rt ≥ 1#u32 then if r.rt ≤ MAX_DURATION_MS then ok r.rt else ok crt else ok crt
        scheduler.update base crt
        else ok crt) ⦃ fun res => 1 ≤ res.val ∧ res.val ≤ MAX_DURATION_MS.val ⦄ := by
      cases r.has_rt
      · simp [WP.spec_ok, hcrt_lo, hcrt_hi]
      · simp only [↓reduceIte]
        by_cases h1 : r.rt ≥ 1#u32
        · by_cases h2 : r.rt ≤ MAX_DURATION_MS <;> simp only [h1, h2, ↓reduceIte, bind_ok] <;>
            (step with update_in_range; scalar_tac)
        · simp only [h1, ↓reduceIte, bind_ok]; step with update_in_range; scalar_tac
    step with hnrt as ⟨nrt, hnrt_lo, hnrt_hi⟩
    have hnw : (if r.has_w = true then do
        let base ← if r.w ≤ MAX_DURATION_MS then ok r.w else ok cw
        scheduler.update base cw
        else ok cw) ⦃ fun res => res.val ≤ MAX_DURATION_MS.val ⦄ := by
      cases r.has_w
      · simp [WP.spec_ok, hcw_hi]
      · simp only [↓reduceIte]
        by_cases h2 : r.w ≤ MAX_DURATION_MS <;> simp only [h2, ↓reduceIte, bind_ok] <;>
          (step with update_in_range; scalar_tac)
    step with hnw as ⟨nw, hnw_hi⟩
    step with update_in_range as ⟨nf, _, hnf_hi⟩
    simp [hnrt_lo, hnrt_hi, hnw_hi]; omega
  unfold update_profile
  by_cases hs : r.samples < MAX_SAFE_INT
  · simp only [hs, ↓reduceIte]
    step as ⟨ns, _⟩
    by_cases hf : r.fail ≤ 100#u32 <;> simp only [hf, ↓reduceIte, bind_ok, Bool.false_eq_true]
    · exact hsub ns r.fail (by scalar_tac)
    · exact hsub ns 100#u32 (by scalar_tac)
  · simp only [hs, ↓reduceIte, bind_ok]
    by_cases hf : r.fail ≤ 100#u32 <;> simp only [hf, ↓reduceIte, bind_ok, Bool.false_eq_true]
    · exact hsub MAX_SAFE_INT r.fail (by scalar_tac)
    · exact hsub MAX_SAFE_INT 100#u32 (by scalar_tac)

theorem ledger_skips_duplicates (hp : Bool) (pa oa : Std.I64) :
    ledger_mode false hp pa oa = ok LedgerMode.Skip := by
  simp [ledger_mode]

theorem accept_replay_requires_exact_successor (rep pri : Std.U64) :
    accept_replay rep pri ⦃ fun ok_ => ok_ = true → rep.val = pri.val + 1 ⦄ := by
  unfold accept_replay
  split_ifs
  · step*
  · simp [WP.spec_ok]

theorem observation_recorded_at_most_once (ended alloc : Bool) :
    record_obs ended alloc true = ok false := by
  simp only [record_obs]; split_ifs <;> simp_all

end Proofs.Persistence
