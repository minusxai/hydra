import Scheduler
open Aeneas Aeneas.Std Result
open scheduler.distributed

namespace Proofs.Distributed

theorem node_online_iff (seen : Bool) (age : Std.U32) (err : Bool) :
    node_online seen age err = ok true ↔ seen ∧ age < 30000#u32 ∧ ¬err := by
  simp only [node_online]; split_ifs <;> simp_all

theorem node_error_forces_offline (seen : Bool) (age : Std.U32) :
    node_online seen age true = ok false := by
  simp only [node_online]; split_ifs <;> simp_all

theorem reserved_gpu_blocks_live_allocation (req metric : Std.U32) (hasMetric : Bool) :
    effective_gpu_available true true req hasMetric metric = ok 0#u32 := by
  simp only [effective_gpu_available]; split_ifs <;> simp_all

theorem cache_discount_bounded (warmth : Std.U32) :
    cache_discount warmth ⦃ fun d => d.val ≤ 25 ⦄ := by
  unfold cache_discount
  split_ifs
  · simp [WP.spec_ok]
  · step*

theorem pressure_pct_bounded (used cpu : Std.U32) :
    pressure_pct used cpu ⦃ fun p => p.val ≤ 100 ⦄ := by
  unfold pressure_pct
  split_ifs
  · simp [WP.spec_ok]
  · step*

theorem version_enough_reflexive (maj min pat : Std.U32) :
    version_enough ⟨true, true, maj, min, pat, maj, min, pat⟩ = ok true := by
  simp [version_enough]

theorem version_enough_requires_actual_when_min (r : VersionCheck) :
    version_enough { r with has_min := true, has_actual := false } = ok false := by
  simp [version_enough]

theorem volume_delete_protects_service_and_jobs (existsVolume hasSvc hasOpen : Bool) :
    can_remove_volume existsVolume hasSvc hasOpen = ok true ↔
      existsVolume ∧ ¬hasSvc ∧ ¬hasOpen := by
  simp only [can_remove_volume]; split_ifs <;> simp_all

theorem only_deleting_volume_removes (s : VolumeStatus) (rem err rdy : Bool) :
    volume_step s rem err rdy = ok VolumeTransition.Remove ↔
      s = VolumeStatus.Deleting ∧ rem = true := by
  cases s
  · simp only [volume_step]; split_ifs <;> simp_all
  · simp only [volume_step]; split_ifs <;> simp_all
  · simp only [volume_step]; split_ifs <;> simp_all
  · simp only [volume_step]; split_ifs <;> simp_all

/-- A volume is ready again as soon as its device says so. -/
theorem volume_recovers :
    volume_step VolumeStatus.Error false false true = ok VolumeTransition.KeepReady := by
  simp [volume_step]

theorem volume_slot_exclusive (rdy : Bool) (active : Std.U32) :
    volume_slot_free rdy active = ok true ↔ rdy ∧ active = 0#u32 := by
  simp only [volume_slot_free]; split_ifs <;> simp_all

theorem protected_job_never_cancelled (r : CancelJobInput) :
    cancel_job_decision { r with «protected» := true } = ok CancelDecision.Reject := by
  simp [cancel_job_decision]

theorem runner_busy_is_absorbing (rep : RunnerState) :
    next_runner_state RunnerState.Busy rep = ok RunnerState.Busy := by
  simp [next_runner_state]

theorem busy_runner_never_retires (done isRun rep : Bool) :
    should_retire_runner done isRun rep RunnerState.Busy = ok false := by
  simp only [should_retire_runner]; split_ifs <;> simp_all

theorem runner_replenish_backoff_after_failure (age : Std.U32) (h : age ≤ 60000#u32) :
    replenish_runner ⟨true, false, true, true, false, false, age⟩ = ok false := by
  unfold replenish_runner
  have hlt : ¬(age > 60000#u32) := by scalar_tac
  simp [hlt]

theorem restricted_endpoint_must_match_peer (peerPresent : Bool) :
    endpoint_host_authorized true true peerPresent false = ok false := by
  simp only [endpoint_host_authorized]; split_ifs <;> simp_all

theorem volume_rw_requires_writable_grant (inVol : Bool) :
    volume_permitted inVol false false = ok false := by
  simp only [volume_permitted]; split_ifs <;> simp_all

theorem stopping_or_cross_workflow_lease_not_reused (r : ReuseLeaseInput) :
    can_reuse_lease { r with stopping := true } = ok false ∧
    can_reuse_lease { r with same_workflow := false, stopping := false } = ok false := by
  constructor <;> (simp only [can_reuse_lease]; split_ifs <;> simp_all)

theorem offered_lease_retained_until_worker_teardown :
    retain_lease_on_release true true = ok true ∧
    retain_lease_on_release true false = ok false ∧
    retain_lease_on_report true true = ok true ∧
    retain_lease_on_report true false = ok false := by
  simp [retain_lease_on_release, retain_lease_on_report]

theorem service_endpoint_rejects_loopback_and_zero_port (o0 o1 : Std.U8) (p : Std.U32) (tok : Bool) :
    valid_service_endpoint true 127#u8 o1 p tok = ok false ∧
    valid_service_endpoint true o0 o1 0#u32 tok = ok false := by
  constructor <;> (simp only [valid_service_endpoint, is_tailnet_cgnat]; split_ifs <;> simp_all)

theorem undelivered_job_waits_for_leased_endpoints :
    deliver_job_with_leases true false false = ok false ∧
    deliver_job_with_leases true true false = ok true := by
  simp [deliver_job_with_leases]

theorem hosted_slot_respects_limit (wf canHost : Bool) (act lim : Std.U32) :
    hosted_slot_available wf canHost act lim = ok true ↔ wf ∧ canHost ∧ act < lim := by
  simp only [hosted_slot_available]; split_ifs <;> simp_all

theorem unrejected_job_never_interrupted (r : UnplacedInput) :
    unplaced_action { r with has_rejections := false } ≠ ok UnplacedAction.Interrupt := by
  simp only [unplaced_action]; split_ifs <;> simp_all

theorem matrix_product_bounded (rows axis : Std.U32) :
    matrix_product_step rows axis ⦃ fun next => next.val ≤ 64 ⦄ := by
  unfold matrix_product_step
  split_ifs
  · simp [WP.spec_ok]
  · simp [WP.spec_ok]
  · simp [WP.spec_ok]
  · step*

theorem matrix_rejects_fail_fast (axes rows : Std.U32) :
    matrix_admit_limits true axes rows = ok false := by
  simp [matrix_admit_limits]

theorem cron_minute_valid_lt_1440 (m h : Std.U32) (hm : m < 60#u32) (hh : h < 24#u32) :
    cron_utc_minute m h ⦃ fun res => res.val < 1440 ⦄ := by
  unfold cron_utc_minute
  split_ifs
  · step*
  · scalar_tac

theorem manual_trigger_rejects_filtered_dispatch (r : TriggerAdmitInput) :
    trigger_admit { r with event := EventKind.Manual, has_on := true, has_filters := true } =
      ok false := by
  simp only [trigger_admit]; split_ifs <;> simp_all

theorem compile_budget_meets_os_floor (isMac : Bool) (c r : Std.U32) :
    compile_budget_floor isMac c r ⦃ fun res =>
      (if isMac then 2 else 1) ≤ res.1.val ∧ (if isMac then 4 else 1) ≤ res.2.val ⦄ := by
  unfold compile_budget_floor
  cases isMac <;> simp only [Bool.false_eq_true, ↓reduceIte, bind_ok] <;>
    split_ifs <;> simp [WP.spec_ok] <;> scalar_tac

theorem cache_key_expanded_bounded (outLen tokLen : Std.U32) :
    cache_key_len_ok outLen true tokLen ⦃ fun b =>
      b = true → tokLen.val ≤ outLen.val ∧ outLen.val - tokLen.val + 64 ≤ 512 ⦄ := by
  unfold cache_key_len_ok
  simp only [↓reduceIte]
  split_ifs
  · simp [WP.spec_ok]
  · step*

theorem llama_param_rejects_zero (p : LlamaParam) :
    llama_param_valid p 0#u32 = ok false := by
  cases p <;> simp [llama_param_valid]

theorem yaml_budget_never_exceeds_remaining (rem cost : Std.U64) :
    yaml_budget_charge rem cost ⦃ fun res =>
      (res.1 = true → cost.val ≤ rem.val ∧ res.2.val + cost.val = rem.val) ∧
      (res.1 = false → res.2.val = 0) ⦄ := by
  unfold yaml_budget_charge
  split_ifs
  · step*
  · simp [WP.spec_ok]

theorem stale_observation_ignored (cur ack : Std.U64) (live done : Bool)
    (h : cur ≠ ack) :
    observe_execution cur ack live done = ok Observation.Ignore := by
  cases live <;> simp [observe_execution, h]

theorem finished_execution_absorbs_reports (cur ack : Std.U64) (done : Bool) :
    observe_execution cur ack false done = ok Observation.Ignore := by
  simp [observe_execution]

/-- After accepting a progress report even a delayed exit with its old
    revision can no longer finish the execution. -/
theorem progress_prevents_replay (cur : Std.U64) (done : Bool) :
    observe_execution cur cur true false ⦃ fun action =>
      match action with
      | Observation.Advance next =>
          next.val = cur.val + 1 ∧
          observe_execution next cur true done = ok Observation.Ignore
      | Observation.Ignore => cur = 18446744073709551615#u64
      | Observation.Finish => False ⦄ := by
  generalize hx : observe_execution cur cur true false = action
  -- Reason only about the first transition.
  unfold observe_execution at hx
  simp at hx
  subst action
  split
  · simp_all [WP.spec_ok]
  · step*
    · refine ⟨i_post, stale_observation_ignored _ _ _ _ ?_⟩
      scalar_tac

/-!
### Inductive execution-observation sequence invariants

These theorems extend the single-step `observe_execution` results above to
arbitrary finite mixed sequences of progress and terminal reports delivered to
one execution, invoking the extracted `observe_execution` at every step with
the exact state update from `native/src/execution.rs::Execution::observe`.

Verification boundary:
- Ticket identity matching (`ack["id"] == self.ticket.id`) and JSON `u64`
  revision decoding are checked outside the kernel in `Execution::observe`
  before `observe_execution` is called.
- Storage durability (SQLite checkpoints/rollback), network transport,
  authentication, and cross-execution placement lifecycles are not proved here.
-/

/-- Per-execution state consumed and updated by `observe_execution`
    (`active = !finished`). -/
structure ExecutionState where
  revision : Std.U64
  active : Bool

/-- One report routed to this execution after ticket-ID matching. -/
structure ExecutionReport where
  acknowledged : Std.U64
  finished : Bool

/-- Pure state update matching `Execution::observe` in `native/src/execution.rs`. -/
def apply_observation (s : ExecutionState) (obs : Observation) : ExecutionState :=
  match obs with
  | Observation.Ignore => s
  | Observation.Advance next => { s with revision := next }
  | Observation.Finish => { s with active := false }

/-- Replay a finite mixed sequence of reports against one execution using the
    extracted `observe_execution`, returning the resulting state and the exact
    per-report `Observation` outcomes in order. -/
def run_observations (s : ExecutionState) :
    List ExecutionReport → Result (ExecutionState × List Observation)
  | [] => ok (s, [])
  | r :: rs => do
      let obs ← observe_execution s.revision r.acknowledged s.active r.finished
      let (final, rest) ← run_observations (apply_observation s obs) rs
      ok (final, obs :: rest)

def count_advances : List Observation → Nat
  | [] => 0
  | Observation.Advance _ :: rest => count_advances rest + 1
  | _ :: rest => count_advances rest

def count_finishes : List Observation → Nat
  | [] => 0
  | Observation.Finish :: rest => count_finishes rest + 1
  | _ :: rest => count_finishes rest

/-- Once `Observation.Finish` occurs, every later outcome in the trace is
    `Observation.Ignore`. -/
def ignored_after_finish : List Observation → Prop
  | [] => True
  | Observation.Finish :: rest => ∀ o ∈ rest, o = Observation.Ignore
  | _ :: rest => ignored_after_finish rest

/-- Accepted progress revisions strictly increase across the trace. -/
def advances_strictly_increasing : List Observation → Prop
  | [] => True
  | Observation.Advance next :: rest =>
      (∀ n, Observation.Advance n ∈ rest → next.val < n.val) ∧
      advances_strictly_increasing rest
  | _ :: rest => advances_strictly_increasing rest

private theorem count_advances_replicate_ignore (n : Nat) :
    count_advances (List.replicate n Observation.Ignore) = 0 := by
  induction n with
  | zero => rfl
  | succ n ih => simp [List.replicate_succ, count_advances, ih]

private theorem count_finishes_replicate_ignore (n : Nat) :
    count_finishes (List.replicate n Observation.Ignore) = 0 := by
  induction n with
  | zero => rfl
  | succ n ih => simp [List.replicate_succ, count_finishes, ih]

private theorem ignored_after_finish_replicate_ignore (n : Nat) :
    ignored_after_finish (List.replicate n Observation.Ignore) := by
  induction n with
  | zero => trivial
  | succ n ih => simp [List.replicate_succ, ignored_after_finish, ih]

private theorem advances_strictly_increasing_replicate_ignore (n : Nat) :
    advances_strictly_increasing (List.replicate n Observation.Ignore) := by
  induction n with
  | zero => trivial
  | succ n ih => simp [List.replicate_succ, advances_strictly_increasing, ih]

theorem run_observations_append (s : ExecutionState) (rs₁ rs₂ : List ExecutionReport) :
    run_observations s (rs₁ ++ rs₂) = (do
      let (mid, out₁) ← run_observations s rs₁
      let (final, out₂) ← run_observations mid rs₂
      ok (final, out₁ ++ out₂)) := by
  induction rs₁ generalizing s with
  | nil =>
      simp only [List.nil_append, run_observations, bind_ok]
      have hfn : (fun x : ExecutionState × List Observation => ok (x.1, x.2)) = ok := by
        funext ⟨_, _⟩; rfl
      change run_observations s rs₂ = Std.bind (run_observations s rs₂) (fun x => ok (x.1, x.2))
      rw [hfn, Std.bind_pure]
  | cons r rs ih =>
      simp only [List.cons_append, run_observations, ih, Std.bind_assoc]
      apply congrArg (Std.bind _)
      funext obs
      apply congrArg (Std.bind _)
      funext ⟨mid, out₁⟩
      change Std.bind (Std.bind (run_observations mid rs₂)
          (fun p => ok (p.1, out₁ ++ p.2)))
          (fun p => ok (p.1, obs :: p.2)) =
        Std.bind (ok (mid, obs :: out₁))
          (fun p => Std.bind (run_observations p.1 rs₂)
            (fun q => ok (q.1, p.2 ++ q.2)))
      rw [Std.bind_assoc, bind_ok]
      apply congrArg (Std.bind _)
      funext ⟨final, out₂⟩
      simp only [bind_ok, List.cons_append]

/-- A closed execution stays closed across any finite sequence of reports,
    preserving its revision and ignoring every report. -/
theorem closed_execution_stays_closed (rev : Std.U64) (reports : List ExecutionReport) :
    run_observations ⟨rev, false⟩ reports =
      ok (⟨rev, false⟩, List.replicate reports.length Observation.Ignore) := by
  induction reports with
  | nil => rfl
  | cons r rs ih =>
      simp [run_observations, finished_execution_absorbs_reports, apply_observation, ih,
        List.replicate_succ]

/-- A finite sequence containing no report matching the current revision leaves
    the execution unchanged and ignores every report. -/
theorem stale_sequence_preserves_execution (s : ExecutionState)
    (reports : List ExecutionReport)
    (hstale : ∀ r ∈ reports, r.acknowledged ≠ s.revision) :
    run_observations s reports =
      ok (s, List.replicate reports.length Observation.Ignore) := by
  induction reports with
  | nil => rfl
  | cons r rs ih =>
      have hr : s.revision ≠ r.acknowledged := Ne.symm (hstale r (by simp))
      have hrs : ∀ r' ∈ rs, r'.acknowledged ≠ s.revision :=
        fun r' hr' => hstale r' (by simp [hr'])
      simp [run_observations,
        stale_observation_ignored s.revision r.acknowledged s.active r.finished hr,
        apply_observation, ih hrs, List.replicate_succ]

/-- Inductive multi-step safety for `observe_execution`: across any finite
    mixed sequence of reports to one execution,
    - execution never fails/overflows and returns one decision per report,
    - revisions never regress and advance by `+1` per accepted progress report,
    - at most one terminal report is accepted (`Finish` occurs iff an active
      execution closes),
    - closed stays closed and every report after `Finish` is ignored,
    - stale reports acknowledging an older revision (`< s.revision`) never
      advance or finish, and accepted progress targets strictly increase. -/
theorem execution_sequence_safety (s : ExecutionState) (reports : List ExecutionReport) :
    run_observations s reports ⦃ fun res =>
      let final := res.1
      let outcomes := res.2
      outcomes.length = reports.length ∧
      final.revision.val = s.revision.val + count_advances outcomes ∧
      s.revision.val ≤ final.revision.val ∧
      count_finishes outcomes ≤ 1 ∧
      count_finishes outcomes = (if s.active && !final.active then 1 else 0) ∧
      (s.active = false → final = s ∧ ∀ o ∈ outcomes, o = Observation.Ignore) ∧
      ignored_after_finish outcomes ∧
      (∀ p ∈ reports.zip outcomes,
        p.1.acknowledged.val < s.revision.val → p.2 = Observation.Ignore) ∧
      (∀ next, Observation.Advance next ∈ outcomes → s.revision.val < next.val) ∧
      advances_strictly_increasing outcomes ⦄ := by
  induction reports generalizing s with
  | nil =>
      simp [run_observations, WP.spec_ok, count_advances, count_finishes,
        ignored_after_finish, advances_strictly_increasing]
  | cons r rs ih =>
      rcases s with ⟨rev, active⟩
      cases active with
      | false =>
          rw [closed_execution_stays_closed rev (r :: rs)]
          simp only [WP.spec_ok, List.length_replicate, count_advances_replicate_ignore,
            count_finishes_replicate_ignore, ignored_after_finish_replicate_ignore,
            advances_strictly_increasing_replicate_ignore, Nat.add_zero, Nat.le_refl,
            Nat.zero_le, Bool.false_and, Bool.false_eq_true, ↓reduceIte, true_and, and_true,
            true_implies]
          refine ⟨fun o ho => (List.mem_replicate.mp ho).2, ?_, ?_⟩
          · intro p hp _
            exact (List.mem_replicate.mp (List.of_mem_zip hp).2).2
          · intro next hmem
            cases (List.mem_replicate.mp hmem).2
      | true =>
          rcases r with ⟨ack, fin⟩
          unfold run_observations
          by_cases hrev : ack = rev
          · subst ack
            cases fin with
            | true =>
                have hobs : observe_execution rev rev true true ⦃ fun obs =>
                    obs = Observation.Finish ⦄ := by
                  simp [observe_execution, WP.spec_ok]
                step with hobs as ⟨obs, hobsEq⟩
                subst hobsEq
                simp only [apply_observation]
                have hcl : run_observations ⟨rev, false⟩ rs ⦃ fun res =>
                    res = (⟨rev, false⟩, List.replicate rs.length Observation.Ignore) ⦄ := by
                  rw [closed_execution_stays_closed]; simp [WP.spec_ok]
                step with hcl as ⟨final, rest, hfin, hrest⟩
                subst hfin hrest
                simp only [List.length_cons, List.length_replicate, count_advances,
                  count_advances_replicate_ignore, count_finishes,
                  count_finishes_replicate_ignore, ignored_after_finish,
                  advances_strictly_increasing, advances_strictly_increasing_replicate_ignore,
                  Nat.add_zero, Nat.le_refl, Bool.not_false, Bool.and_self, ↓reduceIte,
                  Bool.true_eq_false, false_implies, true_and, and_true]
                refine ⟨fun o ho => (List.mem_replicate.mp ho).2, ?_, ?_⟩
                · intro p hp hlt
                  rcases List.mem_cons.mp hp with rfl | hp'
                  · exact False.elim (Nat.lt_irrefl _ hlt)
                  · exact (List.mem_replicate.mp (List.of_mem_zip hp').2).2
                · intro next hmem
                  rcases List.mem_cons.mp hmem with h | h
                  · cases h
                  · cases (List.mem_replicate.mp h).2
            | false =>
                step with progress_prevents_replay rev false as ⟨obs, hobs⟩
                cases obs with
                | Ignore =>
                    simp only [apply_observation]
                    step with ih ⟨rev, true⟩ as ⟨final, rest, hlen, hrevEq, hle, hfinLe, hfinEq,
                      _, hign, hstale, hgt, hinc⟩
                    simp only [List.length_cons, count_advances, count_finishes,
                      ignored_after_finish, advances_strictly_increasing, Bool.true_eq_false,
                      false_implies, true_and]
                    refine ⟨congrArg Nat.succ hlen, hrevEq, hle, hfinLe, hfinEq, hign, ?_, ?_, hinc⟩
                    · intro p hp hlt
                      rcases List.mem_cons.mp hp with rfl | hp'
                      · rfl
                      · exact hstale p hp' hlt
                    · intro next hmem
                      rcases List.mem_cons.mp hmem with h | h
                      · cases h
                      · exact hgt next h
                | Advance next =>
                    have hnext : next.val = rev.val + 1 := hobs.1
                    simp only [apply_observation]
                    step with ih ⟨next, true⟩ as ⟨final, rest, hlen, hrevEq, hle, hfinLe, hfinEq,
                      _, hign, hstale, hgt, hinc⟩
                    simp only [List.length_cons, count_advances, count_finishes,
                      ignored_after_finish, advances_strictly_increasing, Bool.true_eq_false,
                      false_implies, true_and]
                    refine ⟨congrArg Nat.succ hlen, ?_, ?_, hfinLe, hfinEq, hign, ?_, ?_, ?_, hinc⟩
                    · omega
                    · omega
                    · intro p hp hlt
                      rcases List.mem_cons.mp hp with rfl | hp'
                      · exact False.elim (Nat.lt_irrefl _ hlt)
                      · exact hstale p hp' (by omega)
                    · intro n hmem
                      rcases List.mem_cons.mp hmem with h | h
                      · cases h; omega
                      · have := hgt n h; omega
                    · exact hgt
                | Finish =>
                    exact False.elim hobs
          · have hobs : observe_execution rev ack true fin = ok Observation.Ignore :=
              stale_observation_ignored rev ack true fin (Ne.symm hrev)
            simp only [hobs, bind_ok, apply_observation]
            step with ih ⟨rev, true⟩ as ⟨final, rest, hlen, hrevEq, hle, hfinLe, hfinEq,
              _, hign, hstale, hgt, hinc⟩
            simp only [List.length_cons, count_advances, count_finishes,
              ignored_after_finish, advances_strictly_increasing, Bool.true_eq_false,
              false_implies, true_and]
            refine ⟨congrArg Nat.succ hlen, hrevEq, hle, hfinLe, hfinEq, hign, ?_, ?_, hinc⟩
            · intro p hp hlt
              rcases List.mem_cons.mp hp with rfl | hp'
              · rfl
              · exact hstale p hp' hlt
            · intro next hmem
              rcases List.mem_cons.mp hmem with h | h
              · cases h
              · exact hgt next h

/-- Generalizing `progress_prevents_replay` to arbitrary finite sequences:
    after an active execution accepts a progress report at `cur` (when below
    `u64::MAX`), no subsequent report in any mixed sequence acknowledging `cur`
    or any older revision can advance or finish it, revisions stay `≥ cur + 1`,
    and at most one later terminal report is accepted. -/
theorem progress_then_sequence_rejects_stale_replay (cur : Std.U64)
    (hmax : cur ≠ 18446744073709551615#u64) (rs : List ExecutionReport) :
    run_observations ⟨cur, true⟩ (⟨cur, false⟩ :: rs) ⦃ fun res =>
      ∃ next tail,
        res.2 = Observation.Advance next :: tail ∧
        next.val = cur.val + 1 ∧
        next.val ≤ res.1.revision.val ∧
        count_finishes tail ≤ 1 ∧
        ignored_after_finish tail ∧
        ∀ p ∈ rs.zip tail, p.1.acknowledged.val ≤ cur.val → p.2 = Observation.Ignore ⦄ := by
  unfold run_observations
  step with progress_prevents_replay cur false as ⟨obs, hobs⟩
  cases obs with
  | Ignore => exact False.elim (hmax hobs)
  | Finish => exact False.elim hobs
  | Advance next =>
      have hnext : next.val = cur.val + 1 := hobs.1
      simp only [apply_observation]
      step with execution_sequence_safety ⟨next, true⟩ rs as ⟨final, tail, _, _, hle, hfinLe, _,
        _, hign, hstale, _, _⟩
      refine ⟨next, tail, rfl, hnext, hle, hfinLe, hign, ?_⟩
      intro p hp hleCur
      exact hstale p hp (by omega)

/-!
### Inductive volume-reconciliation sequence invariants

These theorems lift `only_deleting_volume_removes` to arbitrary finite
sequences of worker reconciliation reports using the extracted `volume_step`
and the update from `native/src/fleet/state.rs::Volume::reconcile` and
`native/src/fleet/report.rs::reconcile_reported_volumes`.

Verification boundary:
- Operator/hub deletion requests setting `VolumeStatus.Deleting` (gated
  elsewhere by `can_remove_volume`), volume-ID/device routing, error strings,
  and persistence/network layers are outside this reconciliation sequence.
-/

/-- One worker report delivered to a volume during reconciliation. -/
structure VolumeReport where
  removed : Bool
  has_error : Bool
  ready : Bool

/-- Pure state update matching `Volume::reconcile` + `reconcile_reported_volumes`.
    `none` denotes a volume already removed from the fleet. -/
def apply_volume_transition : VolumeTransition → Option VolumeStatus
  | VolumeTransition.KeepCreating => some VolumeStatus.Creating
  | VolumeTransition.KeepReady => some VolumeStatus.Ready
  | VolumeTransition.KeepDeleting => some VolumeStatus.Deleting
  | VolumeTransition.KeepError => some VolumeStatus.Error
  | VolumeTransition.Remove => none

/-- Replay a finite sequence of worker reports against one volume using the
    extracted `volume_step`. Once removed (`none`), no further transitions run. -/
def run_volume_reconcile (state : Option VolumeStatus) :
    List VolumeReport → Result (Option VolumeStatus × List VolumeTransition)
  | [] => ok (state, [])
  | r :: rs =>
      match state with
      | none => ok (none, [])
      | some s => do
          let tr ← volume_step s r.removed r.has_error r.ready
          let (final, rest) ← run_volume_reconcile (apply_volume_transition tr) rs
          ok (final, tr :: rest)

def count_volume_removes : List VolumeTransition → Nat
  | [] => 0
  | VolumeTransition.Remove :: rest => count_volume_removes rest + 1
  | _ :: rest => count_volume_removes rest

/-- Inductive multi-step safety for `volume_step`: across any finite sequence
    of worker reconciliation reports,
    - removal occurs at most once and a removed volume stays removed,
    - a non-`Deleting` volume never enters `Deleting` or gets removed,
    - once a volume leaves `Creating`, worker reports never return it to `Creating`. -/
theorem volume_reconcile_sequence_safety (state : Option VolumeStatus)
    (reports : List VolumeReport) :
    run_volume_reconcile state reports ⦃ fun res =>
      let final := res.1
      let trs := res.2
      (state = none → final = none ∧ trs = []) ∧
      count_volume_removes trs ≤ 1 ∧
      count_volume_removes trs = (if state.isSome && final.isNone then 1 else 0) ∧
      (state ≠ some VolumeStatus.Deleting →
        final ≠ some VolumeStatus.Deleting ∧
        (state.isSome → final.isSome) ∧
        VolumeTransition.Remove ∉ trs) ∧
      (state ≠ some VolumeStatus.Creating → final ≠ some VolumeStatus.Creating) ⦄ := by
  induction reports generalizing state with
  | nil =>
      cases state <;>
        simp [run_volume_reconcile, WP.spec_ok, count_volume_removes]
  | cons r rs ih =>
      cases state with
      | none =>
          simp [run_volume_reconcile, WP.spec_ok, count_volume_removes]
      | some s =>
          unfold run_volume_reconcile
          have hstep : ∃ tr, volume_step s r.removed r.has_error r.ready = ok tr ∧
              (tr = VolumeTransition.KeepDeleting → s = VolumeStatus.Deleting) ∧
              (tr = VolumeTransition.KeepCreating → s = VolumeStatus.Creating) := by
            cases s with
            | Creating =>
                unfold volume_step
                split_ifs <;> refine ⟨_, rfl, by simp, by simp⟩
            | Ready =>
                unfold volume_step
                split_ifs <;> refine ⟨_, rfl, by simp, by simp⟩
            | Deleting =>
                unfold volume_step
                split_ifs <;> refine ⟨_, rfl, by simp, by simp⟩
            | Error =>
                unfold volume_step
                split_ifs <;> refine ⟨_, rfl, by simp, by simp⟩
          rcases hstep with ⟨tr, htr, hkeepDel, hkeepCre⟩
          simp only [htr, bind_ok]
          cases tr with
          | Remove =>
              have hsDel : s = VolumeStatus.Deleting :=
                ((only_deleting_volume_removes s r.removed r.has_error r.ready).mp htr).1
              simp only [apply_volume_transition]
              step with ih none as ⟨final, rest, hfin, htrs, _, _, _, _⟩
              simp [hfin, htrs, count_volume_removes, hsDel]
          | KeepCreating =>
              have hsCre : s = VolumeStatus.Creating := hkeepCre rfl
              simp only [apply_volume_transition]
              step with ih (some VolumeStatus.Creating) as ⟨final, rest, _, hcntLe, hcntEq, hnoDel, _⟩
              rcases hnoDel (by simp) with ⟨hfinDel, hfinSome, hnoRem⟩
              simp only [count_volume_removes, Option.isSome_some, Bool.true_and] at *
              refine ⟨by simp, hcntLe, hcntEq, ?_, ?_⟩
              · intro _
                refine ⟨hfinDel, fun _ => hfinSome trivial, ?_⟩
                intro hmem
                rcases List.mem_cons.mp hmem with h | h
                · cases h
                · exact hnoRem h
              · intro hne
                exact False.elim (hne (congrArg some hsCre))
          | KeepReady =>
              simp only [apply_volume_transition]
              step with ih (some VolumeStatus.Ready) as ⟨final, rest, _, hcntLe, hcntEq, hnoDel, hnoCre⟩
              rcases hnoDel (by simp) with ⟨hfinDel, hfinSome, hnoRem⟩
              simp only [count_volume_removes, Option.isSome_some, Bool.true_and] at *
              refine ⟨by simp, hcntLe, hcntEq, ?_, fun _ => hnoCre (by simp)⟩
              intro _
              refine ⟨hfinDel, fun _ => hfinSome trivial, ?_⟩
              intro hmem
              rcases List.mem_cons.mp hmem with h | h
              · cases h
              · exact hnoRem h
          | KeepDeleting =>
              have hsDel : s = VolumeStatus.Deleting := hkeepDel rfl
              simp only [apply_volume_transition]
              step with ih (some VolumeStatus.Deleting) as ⟨final, rest, _, hcntLe, hcntEq, _, hnoCre⟩
              simp only [count_volume_removes, Option.isSome_some, Bool.true_and] at *
              refine ⟨by simp, hcntLe, hcntEq, ?_, fun _ => hnoCre (by simp)⟩
              intro hne
              exact False.elim (hne (congrArg some hsDel))
          | KeepError =>
              simp only [apply_volume_transition]
              step with ih (some VolumeStatus.Error) as ⟨final, rest, _, hcntLe, hcntEq, hnoDel, hnoCre⟩
              rcases hnoDel (by simp) with ⟨hfinDel, hfinSome, hnoRem⟩
              simp only [count_volume_removes, Option.isSome_some, Bool.true_and] at *
              refine ⟨by simp, hcntLe, hcntEq, ?_, fun _ => hnoCre (by simp)⟩
              intro _
              refine ⟨hfinDel, fun _ => hfinSome trivial, ?_⟩
              intro hmem
              rcases List.mem_cons.mp hmem with h | h
              · cases h
              · exact hnoRem h

/-!
### Interleaved two-ticket routing and cross-restart recovery invariants

Extends `execution_sequence_safety` and `run_observations_append` to two
tracked delivery tickets (concurrent jobs, an active job and a `pendingStop`,
or a requeued attempt and its replacement) plus mismatched (`foreign`) ticket
IDs rejected by `Execution::observe` (`native/src/execution.rs:80`) before
calling `observe_execution`. Durable checkpoints (`Fleet::durable_data`,
`Job::restore`, `pendingStops`) preserve `(revision, active)` and drop volatile
`running`; ID generation, JSON decoding, and SQLite durability stay outside.
-/

inductive TicketTarget where
  | left | right | foreign
  deriving DecidableEq

structure RoutedExecutionReport where
  target : TicketTarget
  report : ExecutionReport

def run_paired_observations (s₁ s₂ : ExecutionState) :
    List RoutedExecutionReport → Result (ExecutionState × ExecutionState × List Observation)
  | [] => ok (s₁, s₂, [])
  | r :: rs => match r.target with
      | .left => do
          let obs ← observe_execution s₁.revision r.report.acknowledged s₁.active r.report.finished
          let (f₁, f₂, rest) ← run_paired_observations (apply_observation s₁ obs) s₂ rs
          ok (f₁, f₂, obs :: rest)
      | .right => do
          let obs ← observe_execution s₂.revision r.report.acknowledged s₂.active r.report.finished
          let (f₁, f₂, rest) ← run_paired_observations s₁ (apply_observation s₂ obs) rs
          ok (f₁, f₂, obs :: rest)
      | .foreign => do
          let (f₁, f₂, rest) ← run_paired_observations s₁ s₂ rs
          ok (f₁, f₂, Observation.Ignore :: rest)

def reports_for (t : TicketTarget) : List RoutedExecutionReport → List ExecutionReport
  | [] => []
  | r :: rs => if r.target = t then r.report :: reports_for t rs else reports_for t rs

def outcomes_for (t : TicketTarget) :
    List RoutedExecutionReport → List Observation → List Observation
  | [], _ | _, [] => []
  | r :: rs, o :: os => if r.target = t then o :: outcomes_for t rs os else outcomes_for t rs os

private theorem outcomes_for_append (t : TicketTarget)
    (rs₁ rs₂ : List RoutedExecutionReport) (os₁ os₂ : List Observation)
    (hlen : os₁.length = rs₁.length) :
    outcomes_for t (rs₁ ++ rs₂) (os₁ ++ os₂) =
      outcomes_for t rs₁ os₁ ++ outcomes_for t rs₂ os₂ := by
  induction rs₁ generalizing os₁ with
  | nil => cases os₁ with | nil => rfl | cons _ _ => simp at hlen
  | cons _ _ ih =>
      cases os₁ with
      | nil => simp at hlen
      | cons _ os =>
          simp only [List.cons_append, outcomes_for, ih os (by simpa using hlen)]
          split_ifs <;> rfl

private theorem wp_of_eq {α : Type} {x : Result α} {a : α} {P : α → Prop}
    (hx : x = ok a) (hwp : x ⦃ P ⦄) : P a := by
  rw [hx] at hwp; simpa [WP.spec_ok] using hwp

private theorem wp_self {α : Type} {x : Result α} {P : α → Prop}
    (h : x ⦃ P ⦄) : x ⦃ fun a => x = ok a ∧ P a ⦄ := by
  cases hx : x with
  | ret a => simp [WP.spec_ok, wp_of_eq hx h]
  | vis e k => rw [hx] at h; exact False.elim ((WP.spec_vis e k).mp h)
  | div => rw [hx] at h; exact False.elim (WP.spec_div.mp h)

private theorem observe_execution_self (cur ack : Std.U64) (live done : Bool) :
    observe_execution cur ack live done ⦃ fun obs =>
      observe_execution cur ack live done = ok obs ⦄ := by
  cases live with
  | false => simp [finished_execution_absorbs_reports, WP.spec_ok]
  | true =>
      by_cases h : cur = ack
      · subst h; cases done with
        | true => simp [observe_execution, WP.spec_ok]
        | false => step with wp_self (progress_prevents_replay cur false) as ⟨_, hobs, _⟩; exact hobs
      · simp [stale_observation_ignored _ _ _ _ h, WP.spec_ok]

/-- Compositional split of `run_paired_observations` across a save/restore boundary. -/
theorem run_paired_observations_append (s₁ s₂ : ExecutionState)
    (rs₁ rs₂ : List RoutedExecutionReport) :
    run_paired_observations s₁ s₂ (rs₁ ++ rs₂) = (do
      let (m₁, m₂, out₁) ← run_paired_observations s₁ s₂ rs₁
      let (f₁, f₂, out₂) ← run_paired_observations m₁ m₂ rs₂
      ok (f₁, f₂, out₁ ++ out₂)) := by
  have hpush (obs : Observation) (m₁ m₂ : ExecutionState) (out₁ : List Observation) :
      Std.bind (Std.bind (run_paired_observations m₁ m₂ rs₂)
          (fun p => ok (p.1, p.2.1, out₁ ++ p.2.2))) (fun p => ok (p.1, p.2.1, obs :: p.2.2)) =
        Std.bind (ok (m₁, m₂, obs :: out₁)) (fun p => Std.bind
          (run_paired_observations p.1 p.2.1 rs₂) (fun q => ok (q.1, q.2.1, p.2.2 ++ q.2.2))) := by
    rw [Std.bind_assoc, bind_ok]
    apply congrArg (Std.bind _); funext ⟨_, _, _⟩; simp only [bind_ok, List.cons_append]
  induction rs₁ generalizing s₁ s₂ with
  | nil =>
      simp only [List.nil_append, run_paired_observations, bind_ok]
      have hfn : (fun x : ExecutionState × ExecutionState × List Observation =>
          ok (x.1, x.2.1, x.2.2)) = ok := by funext ⟨_, _, _⟩; rfl
      change run_paired_observations s₁ s₂ rs₂ =
        Std.bind (run_paired_observations s₁ s₂ rs₂) (fun x => ok (x.1, x.2.1, x.2.2))
      rw [hfn, Std.bind_pure]
  | cons r rs ih =>
      rcases r with ⟨tgt, rep⟩
      cases tgt <;> simp only [List.cons_append, run_paired_observations, ih, Std.bind_assoc]
      · exact congrArg (Std.bind _) (funext fun obs =>
          congrArg (Std.bind _) (funext fun ⟨m₁, m₂, out₁⟩ => hpush obs m₁ m₂ out₁))
      · exact congrArg (Std.bind _) (funext fun obs =>
          congrArg (Std.bind _) (funext fun ⟨m₁, m₂, out₁⟩ => hpush obs m₁ m₂ out₁))
      · exact congrArg (Std.bind _) (funext fun ⟨m₁, m₂, out₁⟩ => hpush .Ignore m₁ m₂ out₁)

/-- Projection equivalence: an interleaved sequence across two tickets plus
    `foreign` ticket IDs matches running `run_observations` separately on each
    ticket's projected subsequence, ignoring every `foreign` report. -/
theorem paired_observations_projection (s₁ s₂ : ExecutionState)
    (rs : List RoutedExecutionReport) :
    run_paired_observations s₁ s₂ rs ⦃ fun res =>
      let f₁ := res.1; let f₂ := res.2.1; let outs := res.2.2
      outs.length = rs.length ∧
      (∀ p ∈ rs.zip outs, p.1.target = .foreign → p.2 = Observation.Ignore) ∧
      run_observations s₁ (reports_for .left rs) = ok (f₁, outcomes_for .left rs outs) ∧
      run_observations s₂ (reports_for .right rs) = ok (f₂, outcomes_for .right rs outs) ⦄ := by
  induction rs generalizing s₁ s₂ with
  | nil => simp [run_paired_observations, run_observations, reports_for, outcomes_for, WP.spec_ok]
  | cons r rs ih =>
      rcases r with ⟨tgt, rep⟩; unfold run_paired_observations
      cases tgt with
      | left =>
          step with observe_execution_self s₁.revision rep.acknowledged s₁.active rep.finished as ⟨obs, hobs⟩
          step with ih (apply_observation s₁ obs) s₂ as ⟨_, _, _, hlen, hfor, hL, hR⟩
          refine ⟨by simp [hlen], fun p hp hft => ?_,
            by simp [reports_for, outcomes_for, run_observations, hobs, hL],
            by simpa [reports_for, outcomes_for] using hR⟩
          rcases List.mem_cons.mp hp with rfl | hp' <;> first | cases hft | exact hfor p hp' hft
      | right =>
          step with observe_execution_self s₂.revision rep.acknowledged s₂.active rep.finished as ⟨obs, hobs⟩
          step with ih s₁ (apply_observation s₂ obs) as ⟨_, _, _, hlen, hfor, hL, hR⟩
          refine ⟨by simp [hlen], fun p hp hft => ?_,
            by simpa [reports_for, outcomes_for] using hL,
            by simp [reports_for, outcomes_for, run_observations, hobs, hR]⟩
          rcases List.mem_cons.mp hp with rfl | hp' <;> first | cases hft | exact hfor p hp' hft
      | foreign =>
          step with ih s₁ s₂ as ⟨_, _, _, hlen, hfor, hL, hR⟩
          refine ⟨by simp [hlen], fun p hp hft => ?_,
            by simpa [reports_for, outcomes_for] using hL,
            by simpa [reports_for, outcomes_for] using hR⟩
          rcases List.mem_cons.mp hp with rfl | hp' <;> first | rfl | exact hfor p hp' hft

/-- Per-ticket cross-restart safety predicate transferred from
    `execution_sequence_safety` across a checkpoint `m` (`s → m → f`). -/
def ticket_cross_restart_ok (s m f : ExecutionState)
    (rs₂ : List ExecutionReport) (outAll out₂ : List Observation) : Prop :=
  f.revision.val = s.revision.val + count_advances outAll ∧
  s.revision.val ≤ m.revision.val ∧ m.revision.val ≤ f.revision.val ∧
  count_finishes outAll ≤ 1 ∧ ignored_after_finish outAll ∧
  advances_strictly_increasing outAll ∧
  (∀ p ∈ rs₂.zip out₂, p.1.acknowledged.val < m.revision.val → p.2 = Observation.Ignore) ∧
  (m.active = false → f = m ∧ ∀ o ∈ out₂, o = Observation.Ignore)

private theorem ticket_cross_restart_from_eq {s m f : ExecutionState}
    {rs₁ rs₂ : List ExecutionReport} {out₁ out₂ : List Observation}
    (h₁ : run_observations s rs₁ = ok (m, out₁))
    (h₂ : run_observations m rs₂ = ok (f, out₂)) :
    ticket_cross_restart_ok s m f rs₂ (out₁ ++ out₂) out₂ := by
  have hall : run_observations s (rs₁ ++ rs₂) = ok (f, out₁ ++ out₂) := by
    simp [run_observations_append, h₁, h₂]
  have s₁ := wp_of_eq h₁ (execution_sequence_safety s rs₁)
  have s₂ := wp_of_eq h₂ (execution_sequence_safety m rs₂)
  have sA := wp_of_eq hall (execution_sequence_safety s (rs₁ ++ rs₂))
  exact ⟨sA.2.1, s₁.2.2.1, s₂.2.2.1, sA.2.2.2.1, sA.2.2.2.2.2.2.1,
    sA.2.2.2.2.2.2.2.2.2, s₂.2.2.2.2.2.2.2.1, s₂.2.2.2.2.2.1⟩

/-- Cross-restart recovery and two-ticket interleaving safety: saving `(m₁, m₂)`
    after `rs₁` and resuming on `rs₂` matches uninterrupted `rs₁ ++ rs₂`,
    transfers at-most-once finish, revision monotonicity, strict advance, and
    post-restart stale/closed rejection to each ticket independently, and
    ignores all `foreign`-ticket reports. -/
theorem paired_cross_restart_recovery_safety (s₁ s₂ : ExecutionState)
    (rs₁ rs₂ : List RoutedExecutionReport) :
    run_paired_observations s₁ s₂ rs₁ ⦃ fun mid =>
      let (m₁, m₂, out₁) := mid
      run_paired_observations m₁ m₂ rs₂ ⦃ fun post =>
        let (f₁, f₂, out₂) := post
        let allOut := out₁ ++ out₂
        run_paired_observations s₁ s₂ (rs₁ ++ rs₂) = ok (f₁, f₂, allOut) ∧
        ticket_cross_restart_ok s₁ m₁ f₁ (reports_for .left rs₂)
          (outcomes_for .left (rs₁ ++ rs₂) allOut) (outcomes_for .left rs₂ out₂) ∧
        ticket_cross_restart_ok s₂ m₂ f₂ (reports_for .right rs₂)
          (outcomes_for .right (rs₁ ++ rs₂) allOut) (outcomes_for .right rs₂ out₂) ∧
        (∀ p ∈ (rs₁ ++ rs₂).zip allOut, p.1.target = .foreign → p.2 = Observation.Ignore) ⦄ ⦄ := by
  step with wp_self (paired_observations_projection s₁ s₂ rs₁) as ⟨mid, hmid, hlen₁, _, hL₁, hR₁⟩
  rcases mid with ⟨m₁, m₂, out₁⟩
  step with wp_self (paired_observations_projection m₁ m₂ rs₂) as ⟨post, hpost, _, _, hL₂, hR₂⟩
  rcases post with ⟨f₁, f₂, out₂⟩; simp only at hlen₁ hL₁ hR₁ hL₂ hR₂
  have hfull : run_paired_observations s₁ s₂ (rs₁ ++ rs₂) = ok (f₁, f₂, out₁ ++ out₂) := by
    simp [run_paired_observations_append, hmid, hpost]
  refine ⟨hfull, ?_, ?_, (wp_of_eq hfull (paired_observations_projection s₁ s₂ (rs₁ ++ rs₂))).2.1⟩
  · rw [outcomes_for_append .left rs₁ rs₂ out₁ out₂ hlen₁]
    exact ticket_cross_restart_from_eq hL₁ hL₂
  · rw [outcomes_for_append .right rs₁ rs₂ out₁ out₂ hlen₁]
    exact ticket_cross_restart_from_eq hR₁ hR₂

/-- Any post-restart interleaved burst containing only `foreign`, stale, or
    out-of-order reports (none matching the target ticket's checkpoint revision)
    leaves both tickets unchanged and ignores every report. -/
theorem paired_stale_or_foreign_replay_ignored (m₁ m₂ : ExecutionState)
    (rs : List RoutedExecutionReport)
    (hstaleL : ∀ r ∈ reports_for .left rs, r.acknowledged ≠ m₁.revision)
    (hstaleR : ∀ r ∈ reports_for .right rs, r.acknowledged ≠ m₂.revision) :
    run_paired_observations m₁ m₂ rs =
      ok (m₁, m₂, List.replicate rs.length Observation.Ignore) := by
  induction rs with
  | nil => rfl
  | cons r rs ih =>
      rcases r with ⟨tgt, rep⟩
      have hL' : ∀ r' ∈ reports_for .left rs, r'.acknowledged ≠ m₁.revision :=
        fun r' hr' => hstaleL r' (by cases tgt <;> simp [reports_for, hr'])
      have hR' : ∀ r' ∈ reports_for .right rs, r'.acknowledged ≠ m₂.revision :=
        fun r' hr' => hstaleR r' (by cases tgt <;> simp [reports_for, hr'])
      cases tgt with
      | left =>
          simp [run_paired_observations, apply_observation, ih hL' hR', List.replicate_succ,
            stale_observation_ignored _ _ _ _ (Ne.symm (hstaleL rep (by simp [reports_for])))]
      | right =>
          simp [run_paired_observations, apply_observation, ih hL' hR', List.replicate_succ,
            stale_observation_ignored _ _ _ _ (Ne.symm (hstaleR rep (by simp [reports_for])))]
      | foreign => simp [run_paired_observations, ih hL' hR', List.replicate_succ]

end Proofs.Distributed
