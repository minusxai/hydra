import Scheduler
open Aeneas Aeneas.Std Result
open scheduler.worker

namespace Proofs.Worker

theorem hub_identity_requires_running_and_peer_match (r n p s : Bool) :
    verify_hub_identity r n p s = ok true ↔ r ∧ n ∧ p ∧ s := by
  simp only [verify_hub_identity]; split_ifs <;> simp_all

-- No engine failure or clock change stops the worker from looking again.
theorem platform_probed_within_30s (now last : Std.U64) (failing : Bool)
    (h : now < last ∨ now.val > last.val + 30000) :
    platform_probe_due now last failing ⦃ fun due => due = true ⦄ := by
  unfold platform_probe_due
  by_cases back : now < last
  · cases failing <;> simp [back]
  · have late : now.val > last.val + 30000 := h.resolve_left back
    cases failing <;> simp only [back, ↓reduceIte, Bool.false_eq_true, bind_ok] <;>
      step as ⟨i, _, _⟩ <;> simp <;> scalar_tac

theorem host_requires_host_kind (host mac : Bool) :
    dispatch_target host mac = ok DispatchTarget.Host ↔ host := by
  cases host <;> cases mac <;> simp [dispatch_target]

theorem guest_requires_non_host_macos (host mac : Bool) :
    dispatch_target host mac = ok DispatchTarget.Guest ↔ ¬host ∧ mac := by
  cases host <;> cases mac <;> simp [dispatch_target]

theorem only_host_reconciles_terminal_runs (host : Bool) :
    should_reconcile host true = ok true ↔ host := by
  cases host <;> simp [should_reconcile]

theorem reconcile_failure_requires_three_strikes_and_stop (f : Std.U32) (stopped : Bool) :
    reconcile_failure_step f stopped ⦃ fun res =>
      (f.val < 2 → res.2 = false) ∧
      (stopped = false → res.2 = false) ⦄ := by
  unfold reconcile_failure_step
  by_cases h1 : f < 1000000#u32
  · simp only [h1, ↓reduceIte]
    step as ⟨nxt, hnxt⟩
    by_cases h2 : nxt ≥ 3#u32 <;> cases stopped <;>
      simp [h2, WP.spec_ok]
    scalar_tac
  · simp only [h1, ↓reduceIte, bind_ok]
    cases stopped <;> simp [WP.spec_ok]
    scalar_tac

theorem busy_listener_observation_is_sticky (r : ListenerObsInput) :
    observe_listener_state { r with was_busy := true } = ok 2#u32 := by
  simp [observe_listener_state]

theorem listener_marker_io_error_fails_closed (r : ListenerObsInput) :
    observe_listener_state { r with was_busy := false, marker_io_err := true } = ok 0#u32 := by
  simp [observe_listener_state]

theorem registration_busy_dominates_offline (r : RegistrationInput) (hid : r.id ≠ 0#u64) :
    classify_registration { r with len := 1#u32, total := 1#u32, name_ok := true, has_busy := true, busy := true } =
      ok RegKind.Busy := by
  simp [classify_registration, hid]

theorem registration_rejects_ambiguous_or_zero_id (r : RegistrationInput) :
    classify_registration { r with id := 0#u64 } = ok RegKind.None ∧
    (r.len ≠ 1#u32 → classify_registration r = ok RegKind.None) := by
  refine ⟨?_, ?_⟩
  · simp only [classify_registration]; split_ifs <;> simp_all
  · intro h; simp only [classify_registration]; split_ifs <;> simp_all

theorem health_gate_rate_limits_under_20s (el : Std.U64) (h : el < 20000#u64) (hasOff : Bool) :
    listener_health_gate false el hasOff ≠ ok HealthGate.Probe := by
  unfold listener_health_gate
  cases hasOff <;> simp [h]

theorem offline_streak_breaks_after_40s (id : Std.U64) (el : Std.U64) (h : el > 40000#u64) :
    listener_offline_streak id id el RegKind.Offline = ok false := by
  unfold listener_offline_streak
  have hle : ¬(el ≤ 40000#u64) := by scalar_tac
  simp [hle]

theorem container_cpu_at_least_one_centi (lim : Std.U32) :
    container_cpu_centis lim ⦃ fun c => c.val ≥ 1 ⦄ := by
  unfold container_cpu_centis
  split_ifs <;> simp [WP.spec_ok]; scalar_tac

theorem update_limit_exactly_when_running_and_changed (ph c n : Std.U32) :
    should_update_limit ph c n = ok true ↔ ph = 2#u32 ∧ c ≠ n := by
  simp only [should_update_limit]; split_ifs <;> simp_all

theorem host_lease_single_workflow_exclusivity (alive : Bool) :
    lease_acquire_check true false alive = ok LeaseAcquire.BusyForeign ∧
    lease_acquire_check true true true = ok LeaseAcquire.Reuse := by
  simp [lease_acquire_check]

theorem capacity_cmd_retries_only_on_exit_2 (code : Std.I32) :
    capacity_cmd_step false code = ok CapWait.RetryBusy ↔ code = 2#i32 := by
  simp only [capacity_cmd_step]; split_ifs <;> simp_all

theorem lease_release_no_underflow (u : Std.U32) :
    lease_release_count u ⦃ fun res =>
      res.1.val ≤ u.val ∧ (res.2 = true ↔ res.1 = 0#u32) ⦄ := by
  unfold lease_release_count
  split_ifs
  · simp [WP.spec_ok]
  · step*

theorem repo_isolation_forbids_root_and_shared_users (r : RepoIsolationInput) :
    repo_isolation_ok { r with not_root := false } = ok false ∧
    repo_isolation_ok { r with push_neq_pr := false } = ok false := by
  constructor <;> (simp only [repo_isolation_ok]; split_ifs <;> simp_all)

theorem repo_wait_times_out_at_1860s (el : Std.U32) (h : el ≥ 1860#u32) :
    repo_wait_step false false el = ok RepoStep.Timeout := by
  simp [repo_wait_step, h]

theorem tart_recovery_precedes_terminal_reports (cancel marked : Bool) :
    tart_reconcile false cancel marked false = ok TartAction.WaitRecovery := by
  simp [tart_reconcile]

theorem tart_recovery_precedes_spawn :
    tart_reconcile false false false false = ok TartAction.WaitRecovery ∧
    tart_reconcile false false true true = ok TartAction.InterruptMarked ∧
    tart_reconcile false true false true = ok TartAction.CancelImmediate := by
  simp [tart_reconcile]

theorem tart_base_and_foreign_vms_never_deleted (owned isBase : Bool) :
    tart_recover_vm owned true = ok false ∧
    tart_recover_vm false isBase = ok false := by
  constructor <;> (simp only [tart_recover_vm]; split_ifs <;> simp_all)

theorem tart_admit_ram_never_overflows_mib (cpu ram : Std.U64) (se xo : Bool)
    (h : tart_admit cpu ram se xo = ok true) :
    ram.val ≥ 4 ∧ ram.val * 1024 ≤ Std.U64.max := by
  unfold tart_admit at h
  split_ifs at h <;> simp_all
  scalar_tac

theorem gpu_budget_free_le_total (isMetal : Bool) (tot free os : Std.U64) :
    gpu_budget_gib isMetal tot free os ⦃ fun res => res.2.val ≤ res.1.val ⦄ := by
  have hdiv : ∀ a b : Std.U64, a.val ≤ b.val →
      (do let i ← b / 1024#u64; let i1 ← a / 1024#u64; ok (i, i1)) ⦃ fun res => res.2.val ≤ res.1.val ⦄ := by
    intro a b hab
    step*
  unfold gpu_budget_gib
  by_cases h1 : free ≤ tot
  · simp only [h1, ↓reduceIte, bind_ok]
    cases isMetal
    · simp only [Bool.false_eq_true, ↓reduceIte, bind_ok]; exact hdiv free tot (by scalar_tac)
    · by_cases h2 : os < free <;> simp only [h2, ↓reduceIte, bind_ok]
      · exact hdiv os tot (by scalar_tac)
      · exact hdiv free tot (by scalar_tac)
  · simp only [h1, ↓reduceIte, bind_ok]
    cases isMetal
    · simp only [Bool.false_eq_true, ↓reduceIte, bind_ok]; exact hdiv tot tot (by scalar_tac)
    · by_cases h2 : os < tot <;> simp only [h2, ↓reduceIte, bind_ok]
      · exact hdiv os tot (by scalar_tac)
      · exact hdiv tot tot (by scalar_tac)

theorem model_root_forbids_writable_overlap (a d : Bool) :
    model_root_ok a d true = ok false := by
  simp only [model_root_ok]; split_ifs <;> simp_all

theorem llama_fit_respects_device_cap (used budget dev : Std.U64) :
    llama_fit_ok used budget dev ⦃ fun ok_ =>
      ok_ = true → used.val > 0 ∧ used.val ≤ dev.val ⦄ := by
  have hcap : ∀ cap : Std.U64, cap.val ≤ dev.val →
      (if used > 0#u64 then ok (decide (used ≤ cap)) else ok false) ⦃ fun ok_ =>
        ok_ = true → used.val > 0 ∧ used.val ≤ dev.val ⦄ := by
    intro cap hle
    by_cases h3 : used > 0#u64 <;> simp [h3, WP.spec_ok]; scalar_tac
  unfold llama_fit_ok
  by_cases h1 : budget ≤ 18014398509481983#u64
  · simp only [h1, ↓reduceIte]
    step as ⟨bm, hbm⟩
    by_cases h2 : bm ≤ dev <;> simp only [h2, ↓reduceIte, bind_ok]
    · exact hcap bm (by scalar_tac)
    · exact hcap dev (by scalar_tac)
  · simp only [h1, ↓reduceIte, bind_ok]
    exact hcap dev (by scalar_tac)

theorem job_pids_ok_iff (linux : Bool) (pids : Std.U32) :
    job_pids_ok linux pids = ok true ↔ linux ∧ 1#u32 ≤ pids ∧ pids ≤ 2048#u32 := by
  simp only [job_pids_ok]; split_ifs <;> simp_all

theorem container_pids_default_and_ceiling (requested : Std.U32) :
    container_pids 0#u32 = ok 128#u32 ∧
    container_pids requested ⦃ fun n => 1 ≤ n.val ∧ n.val ≤ 2048 ⦄ ∧
    (job_pids_ok true requested = ok true → container_pids requested = ok requested) := by
  refine ⟨by simp [container_pids], ?_, ?_⟩
  · unfold container_pids; split_ifs <;> simp [WP.spec_ok]
    scalar_tac
  · rw [job_pids_ok_iff]; rintro ⟨_, h1, h2⟩
    have h0 : requested ≠ 0#u32 := by scalar_tac
    have h3 : ¬ requested > 2048#u32 := by scalar_tac
    simp [container_pids, h0, h3]

theorem llama_handshake_rejects_bad_token_or_mode (m : Std.U8) (tok : Bool) :
    llama_handshake false m = ok Handshake.Reject ∧
    (m > 1#u8 → llama_handshake tok m = ok Handshake.Reject) := by
  refine ⟨?_, ?_⟩
  · simp [llama_handshake]
  · intro h; unfold llama_handshake
    have h0 : m ≠ 0#u8 := by scalar_tac
    have h1 : m ≠ 1#u8 := by scalar_tac
    cases tok <;> simp [h0, h1]

theorem relay_cap_and_localhost_rejection (act : Std.U32) (n a : Bool) :
    (relay_can_accept act = ok true ↔ act < 64#u32) ∧
    attach_admit n a true = ok false := by
  refine ⟨?_, ?_⟩
  · simp [relay_can_accept]
  · simp only [attach_admit]; split_ifs <;> simp_all

theorem elf_relay_size_and_machine_sound (r : ElfRelayInput) :
    valid_elf_relay r = ok true →
      r.size.val ≥ 1 ∧ r.size.val ≤ 100663296 ∧
      r.machine = (if r.arch_is_arm64 then 183#u16 else 62#u16) := by
  unfold valid_elf_relay
  cases r.arch_is_arm64 <;> simp <;> split_ifs <;> simp_all

end Proofs.Worker
