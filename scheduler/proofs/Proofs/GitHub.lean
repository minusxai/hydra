import Scheduler
open Aeneas Aeneas.Std Result
open scheduler.github

namespace Proofs.GitHub

-- A closed pull request is never forgotten while its run may still go on.
theorem closed_event_retries (admitted prOrPush hasPublisher : Bool) (tries : Std.U32) :
    repo_error_action admitted tries prOrPush true hasPublisher = ok RepoErrAction.Retry := by
  simp only [repo_error_action]; split_ifs <;> simp_all

theorem repo_match_requires_private (nameEq idEq : Bool) :
    repo_match false nameEq idEq = ok false := by
  simp [repo_match]

theorem non_write_collaborators_rejected (ne eq : Bool) :
    actor_authorized ne eq CollaboratorRole.None = ok false ∧
    actor_authorized ne eq CollaboratorRole.Read = ok false ∧
    actor_authorized ne eq CollaboratorRole.Triage = ok false := by
  refine ⟨?_, ?_, ?_⟩ <;> (simp only [actor_authorized]; split_ifs <;> simp_all)

theorem main_push_requires_before_match (r : ProvenanceCheck) :
    provenance_valid { r with is_main_push := true, before_eq := false } = ok false := by
  cases r.kind <;> (simp only [provenance_valid]; split_ifs <;> simp_all)

theorem webhook_sig_requires_64_hex_and_secret (hp sn mv : Bool) (hl : Std.U32) :
    webhook_sig_valid hp sn hl mv = ok true ↔ hp ∧ sn ∧ hl = 64#u32 ∧ mv := by
  simp only [webhook_sig_valid]; split_ifs <;> simp_all

theorem webhook_needs_signature_and_private_match (r : WebhookInput) :
    webhook_admit r = ok true ↔
      r.known_repo ∧ r.signed ∧ r.is_private ∧ r.name_eq ∧ r.id_eq ∧ r.has_work := by
  rcases r with ⟨known, signed, priv, sameName, sameId, work⟩
  cases known <;> cases signed <;> cases priv <;> cases sameName <;> cases sameId <;>
    simp [webhook_admit, repo_match]

theorem task_admit_bounded_and_deduped (cnt : Std.U32) (dup : Bool) :
    task_admit cnt dup = ok true ↔ cnt < 32#u32 ∧ ¬dup := by
  simp only [task_admit]; split_ifs <;> simp_all

theorem hosted_pr_fallback_requires_head_eq_base (r : HostedRunCheck) :
    hosted_run_valid { r with is_pr_fallback := true, head_eq_base := false } = ok false := by
  simp only [hosted_run_valid]; split_ifs <;> simp_all

theorem hosted_preflight_cancel_dominates (ch ro wo : Bool) :
    hosted_preflight true ch ro wo = ok HostedPreflight.Cancel := by
  simp [hosted_preflight]

theorem hosted_reconcile_ambiguous_never_binds (cnt : Std.U32) (age : Std.U64) (h : cnt ≥ 2#u32) :
    hosted_reconcile cnt age = ok ReconcileOutcome.InterruptAmbiguous := by
  unfold hosted_reconcile
  have h0 : cnt ≠ 0#u32 := by scalar_tac
  have h1 : cnt ≠ 1#u32 := by scalar_tac
  simp [h0, h1]

theorem hosted_cancelling_always_ends_cancelled (c : GhConclusion) :
    hosted_completion true c = ok 5#u32 := by
  simp [hosted_completion]

theorem hosted_cancel_sent_at_most_once (comp canc : Bool) :
    hosted_should_cancel comp canc true = ok false := by
  simp only [hosted_should_cancel]; split_ifs <;> simp_all

-- Only a job that was never sent goes back to asking GitHub.
theorem hosted_retry_never_follows_a_dispatch (nonce : Bool) (age : Std.U64) :
    hosted_error_action nonce age = ok HostedErrAction.RetryPreflight ↔
      nonce = false ∧ age ≤ 300000#u64 := by
  simp only [hosted_error_action]
  split_ifs <;> simp_all

theorem hosted_persisted_nonce_survives_under_26h (age : Std.U64) (h : age ≤ 93600000#u64) :
    hosted_error_action true age = ok HostedErrAction.KeepConfirming := by
  unfold hosted_error_action
  have hlt : ¬(age > 93600000#u64) := by scalar_tac
  simp [hlt]

theorem repo_config_requires_secret_when_webhook_enabled (r : RepoConfigCheck) :
    (r.has_workflow = true ∨ r.has_lanes = true ∨ r.has_manual = true ∨ r.has_hook = true) →
      repo_config_valid { r with has_secret := false } = ok false := by
  intro h; unfold repo_config_valid
  rcases h with h1 | h2 | h3 | h4
  · cases r.has_schedule <;> cases r.has_lanes <;> cases r.has_manual <;> cases r.has_hook <;>
      cases r.has_id <;> cases r.has_repo <;> simp [h1]
  · cases r.has_schedule <;> cases r.has_workflow <;> cases r.has_manual <;> cases r.has_hook <;>
      cases r.has_id <;> cases r.has_repo <;> simp [h2]
  · cases r.has_schedule <;> cases r.has_workflow <;> cases r.has_lanes <;> cases r.has_hook <;>
      cases r.has_id <;> cases r.has_repo <;> simp [h3]
  · cases r.has_schedule <;> cases r.has_workflow <;> cases r.has_lanes <;> cases r.has_manual <;>
      cases r.has_id <;> cases r.has_repo <;> simp [h4]

theorem incomplete_diff_always_includes_lane (ev rv m : Bool) :
    include_lane false ev rv m = ok true ∧
    include_lane true false rv m = ok true ∧
    include_lane true true false m = ok true := by
  simp [include_lane]

theorem merge_commit_requires_two_matching_parents (se p0 p1 : Bool) (pc : Std.U32) :
    merge_commit_valid se pc p0 p1 = ok true ↔ se ∧ pc = 2#u32 ∧ p0 ∧ p1 := by
  simp only [merge_commit_valid]; split_ifs <;> simp_all

theorem workflow_file_bounds (r : WorkflowFileCheck) :
    workflow_file_valid r = ok true →
      1#u32 ≤ r.size ∧ r.size ≤ 65536#u32 ∧ r.decoded_len = r.size := by
  simp only [workflow_file_valid]; split_ifs <;> simp_all

theorem local_fit_stays_local (hf ip tm ac : Bool) :
    pr_submit_mode hf ip tm ac true = ok PrSubmitMode.LocalWorkflow := by
  simp only [pr_submit_mode]; split_ifs <;> simp_all

theorem repo_same_rev_dedupes_without_superseding :
    repo_admit_ref ⟨false, false, true, false, true, true, true, true, false⟩ = ok RefAdmitAction.DedupeSameRev ∧
    repo_admit_ref ⟨false, false, true, false, false, true, true, true, false⟩ = ok RefAdmitAction.SupersedeAndAdmit := by
  simp [repo_admit_ref]

theorem push_policy_cooldown_requires_no_cancel_and_bound (s : Std.U32) :
    (s > 0#u32 → push_policy_valid true s = ok false) ∧
    (s > 86400#u32 → push_policy_valid false s = ok false) := by
  refine ⟨?_, ?_⟩
  · intro hgt; unfold push_policy_valid
    have hne : s ≠ 0#u32 := by scalar_tac
    split_ifs <;> simp_all
  · intro hgt; unfold push_policy_valid
    have hle : ¬(s ≤ 86400#u32) := by scalar_tac
    simp [hle]

theorem push_no_cancel_defers_active_and_cooldown (r : RepoAdmitRefInput) :
    (r.is_stale = false → r.is_closed = false → r.has_prev = true → r.same_id = false →
      (r.same_sha = false ∨ r.same_base = false) →
      repo_admit_ref { r with prev_active := true, cancel_in_progress := false } = ok RefAdmitAction.Defer) ∧
    (r.is_stale = false → r.is_closed = false → r.has_prev = true → r.same_id = false →
      (r.same_sha = false ∨ r.same_base = false) →
      repo_admit_ref { r with cooldown_active := true, cancel_in_progress := false } = ok RefAdmitAction.Defer) := by
  refine ⟨?_, ?_⟩ <;> (intro hs hc hp hi hdiff; rcases hdiff with h | h <;> (unfold repo_admit_ref; simp [hs, hc, hp, hi, h]))

theorem push_no_cancel_never_supersedes (r : RepoAdmitRefInput) :
    repo_admit_ref { r with cancel_in_progress := false } ≠ ok RefAdmitAction.SupersedeAndAdmit := by
  unfold repo_admit_ref
  cases r.is_stale <;> cases r.is_closed <;> cases r.has_prev <;> cases r.same_id <;>
    cases r.same_sha <;> cases r.same_base <;> cases r.prev_active <;> cases r.cooldown_active <;> simp

theorem push_cooldown_zero_on_cancel_or_elapsed (mc pa : Bool) (e c n : Std.U64) :
    push_cooldown_remaining_ms true mc pa e c n = ok 0#u64 ∧
    push_cooldown_remaining_ms false true pa e c n = ok 0#u64 ∧
    (n ≥ e → n.val - e.val ≥ c.val →
      push_cooldown_remaining_ms false false false e c n ⦃ fun rem => rem = 0#u64 ⦄) := by
  refine ⟨?_, ?_, ?_⟩
  · simp [push_cooldown_remaining_ms]
  · simp [push_cooldown_remaining_ms]
  · intro hge hel
    unfold push_cooldown_remaining_ms
    simp only [Bool.false_eq_true, ↓reduceIte]
    split_ifs with hc he hle
    · simp [WP.spec_ok]
    · simp [WP.spec_ok]
    · have : c = 0#u64 := by scalar_tac
      contradiction
    · step as ⟨elapsed, hel_eq⟩
      unfold scheduler.remaining_u64
      split_ifs <;> step*

theorem push_pre_plan_defer_requires_push_and_no_cancel (hp si sr pa ca : Bool) :
    push_should_defer_before_plan false hp si sr false pa ca = ok false ∧
    push_should_defer_before_plan true hp si sr true pa ca = ok false ∧
    push_should_defer_before_plan true hp si true false pa ca = ok false := by
  simp [push_should_defer_before_plan]

theorem webhook_delivery_never_retries_redelivery_or_2xx (r : RetryDeliveryInput) :
    retry_webhook_delivery { r with is_redelivery := true, status_code := 500#u32 } = ok false ∧
    retry_webhook_delivery { r with is_redelivery := false, status_null := false, status_code := 200#u32 } = ok false := by
  constructor <;> (unfold retry_webhook_delivery; split_ifs <;> simp_all)

theorem repo_backoff_exact_and_bounded (isSched : Bool) (tries : Std.U32) :
    repo_backoff_ms isSched tries ⦃ fun ms =>
      ms.val = (if isSched then 30000 else min (tries.val * 2000) 30000) ∧
      ms.val ≤ 30000 ⦄ := by
  unfold repo_backoff_ms
  split_ifs <;> step*

theorem schedule_enqueue_rejects_duplicate_and_invalid_min (r : ScheduleEnqueueInput) :
    schedule_enqueue { r with exists_today_or_open := true } = ok false ∧
    (r.scheduled_min ≥ 1440#u32 → schedule_enqueue { r with exists_today_or_open := false } = ok false) := by
  refine ⟨?_, ?_⟩
  · simp [schedule_enqueue]
  · intro hge; unfold schedule_enqueue
    have hlt : ¬(r.scheduled_min < 1440#u32) := by scalar_tac
    simp [hlt]

theorem held_secret_releases_only_on_pass (anyHeld : Bool) (g : GateState) :
    held_secret_release anyHeld g = ok HeldRelease.Release ↔ anyHeld ∧ g = GateState.Pass := by
  cases g <;> (simp only [held_secret_release]; split_ifs <;> simp_all)

theorem manual_trust_requires_both_actors_and_tip (a t tip : Bool) :
    manual_trusted a t tip = ok true ↔ a ∧ t ∧ tip := by
  simp only [manual_trusted]; split_ifs <;> simp_all

theorem hosted_forbids_secrets (r : HostedEligibility) :
    can_host_github { r with has_secrets := true } = ok false := by
  unfold can_host_github
  by_cases h1 : r.max_cpu ≤ 2#u32 <;> by_cases h2 : r.max_ram ≤ 5#u32 <;>
    simp [h1, h2]

theorem hosted_forbids_local_only_and_non_linux (r : HostedEligibility) :
    can_host_github { r with local_only := true } = ok false ∧
    can_host_github { r with is_linux := false } = ok false := by
  constructor <;>
    (unfold can_host_github
     by_cases h1 : r.max_cpu ≤ 2#u32 <;> by_cases h2 : r.max_ram ≤ 5#u32 <;> simp [h1, h2])

theorem hosted_forbids_volumes_services_gpu_and_overbudget (r : HostedEligibility) :
    can_host_github { r with needs_gpu_or_xcode := true } = ok false ∧
    can_host_github { r with has_volumes_or_services := true } = ok false ∧
    can_host_github { r with cpu := 3#u32 } = ok false ∧
    can_host_github { r with ram := 6#u32 } = ok false := by
  refine ⟨?_, ?_, ?_, ?_⟩
  · unfold can_host_github
    by_cases h1 : r.max_cpu ≤ 2#u32 <;> by_cases h2 : r.max_ram ≤ 5#u32 <;> simp [h1, h2]
  · unfold can_host_github
    by_cases h1 : r.max_cpu ≤ 2#u32 <;> by_cases h2 : r.max_ram ≤ 5#u32 <;> simp [h1, h2]
  · unfold can_host_github
    by_cases h1 : r.max_cpu ≤ 2#u32 <;> by_cases h2 : r.max_ram ≤ 5#u32
    · simp [h1, h2]; intros; scalar_tac
    · simp [h1, h2]; intros; scalar_tac
    · simp [h1, h2]
    · simp [h1, h2]
  · unfold can_host_github
    by_cases h1 : r.max_cpu ≤ 2#u32 <;> by_cases h2 : r.max_ram ≤ 5#u32
    · simp [h1, h2]; intros; scalar_tac
    · simp [h1, h2]
    · simp [h1, h2]; intros; scalar_tac
    · simp [h1, h2]

end Proofs.GitHub
