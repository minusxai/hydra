import Scheduler
open Aeneas Aeneas.Std Result
open scheduler.services

namespace Proofs.Services

theorem cache_scope_isolates_manual_pr_main_and_arch (a b : CacheScope) :
    cache_scope_equal { a with manual := true } { b with manual := false, arch := a.arch } = ok false ∧
    cache_scope_equal { a with manual := false, is_pr := true }
      { a with manual := false, is_pr := false } = ok false ∧
    (a.arch ≠ b.arch → cache_scope_equal a b = ok false) := by
  refine ⟨?_, ?_, ?_⟩
  · simp [cache_scope_equal]
  · simp [cache_scope_equal]
  · intro h; simp [cache_scope_equal, h]

theorem cache_scope_readable_iff_own_or_main (job entry : CacheScope) :
    cache_scope_readable job entry = ok true ↔
      cache_scope_equal job entry = ok true ∨
      (job.manual = false ∧ entry.manual = false ∧ job.is_pr = true ∧ entry.is_pr = false ∧
        job.source_id = entry.source_id ∧ job.arch = entry.arch) := by
  rcases job with ⟨jm, js, jp, jn, ja⟩
  rcases entry with ⟨em, es, ep, en, ea⟩
  cases jm <;> cases em <;> cases jp <;> cases ep <;>
    simp [cache_scope_readable, cache_scope_equal]
  split_ifs <;> simp_all
  constructor <;> intro <;> scalar_tac

theorem main_never_reads_pr_snapshot (job entry : CacheScope)
    (hj : job.manual = false) (main : job.is_pr = false) (pr : entry.is_pr = true) :
    cache_scope_readable job entry = ok false := by
  simp only [cache_scope_readable, cache_scope_equal]; split_ifs <;> simp_all

theorem pr_never_reads_another_pr_snapshot (job entry : CacheScope)
    (hj : job.manual = false) (hp : job.is_pr = true) (he : entry.is_pr = true)
    (h : job.pr_number ≠ entry.pr_number) :
    cache_scope_readable job entry = ok false := by
  simp only [cache_scope_readable, cache_scope_equal]; split_ifs <;> simp_all

theorem restore_isolates_manual_repository_and_arch (job entry : CacheScope) :
    (job.manual ≠ entry.manual → cache_scope_readable job entry = ok false) ∧
    (job.manual = false → job.source_id ≠ entry.source_id →
      cache_scope_readable job entry = ok false) ∧
    (job.arch ≠ entry.arch → cache_scope_readable job entry = ok false) := by
  refine ⟨?_, ?_, ?_⟩ <;> intros <;>
    simp only [cache_scope_readable, cache_scope_equal] <;> split_ifs <;> simp_all

theorem borrowed_main_scope_is_never_a_save_target (job entry : CacheScope)
    (hj : job.manual = false) (hp : job.is_pr = true) (main : entry.is_pr = false) :
    cache_scope_equal job entry = ok false := by
  simp only [cache_scope_equal]; split_ifs <;> simp_all

theorem cache_restore_order (prefix_ : Bool) :
    cache_restore_rank true true true prefix_ = ok 4#u32 ∧
    cache_restore_rank false true true prefix_ = ok 3#u32 ∧
    cache_restore_rank true true false true = ok 2#u32 ∧
    cache_restore_rank false true false true = ok 1#u32 := by
  simp [cache_restore_rank]

theorem cache_restore_requires_readable_match (own exact_ prefix_ : Bool) :
    cache_restore_rank own false exact_ prefix_ = ok 0#u32 ∧
    cache_restore_rank own true false false = ok 0#u32 := by
  simp [cache_restore_rank]

theorem cache_warmth_agrees_with_restore (own readable exact_ prefix_ : Bool) :
    ∃ rank warmth, cache_restore_rank own readable exact_ prefix_ = ok rank ∧
      cache_warmth_entry readable exact_ prefix_ = ok warmth ∧
      (warmth = 10#u32 ↔ rank.val ≥ 3) ∧ (warmth = 0#u32 ↔ rank = 0#u32) := by
  cases own <;> cases readable <;> cases exact_ <;> cases prefix_ <;>
    simp [cache_restore_rank, cache_warmth_entry]

theorem cache_warmth_exact_beats_partial :
    cache_warmth_entry true true true = ok 10#u32 ∧
    cache_warmth_entry true false true = ok 1#u32 ∧
    cache_warmth_entry false true true = ok 0#u32 := by
  simp [cache_warmth_entry]

theorem manage_cache_rejects_busy_pending_and_over_budget (r : ManageCacheInput) :
    manage_cache_admit { r with pending_cmd := true } = ok false ∧
    manage_cache_admit { r with op := CacheOpKind.DeleteEntry, entry_busy := true } = ok false ∧
    (r.budget_bytes > MAX_CACHE_BUDGET →
      manage_cache_admit { r with op := CacheOpKind.Budget } = ok false) := by
  refine ⟨?_, ?_, ?_⟩
  · simp [manage_cache_admit]
  · unfold manage_cache_admit; split_ifs <;> simp_all
  · intro h; unfold manage_cache_admit
    have hle : ¬(r.budget_bytes ≤ MAX_CACHE_BUDGET) := by scalar_tac
    split_ifs <;> simp_all

theorem cache_can_admit_extra_sound (pinned extra budget : Std.U64) :
    cache_can_admit_extra pinned extra budget ⦃ fun ok_ =>
      ok_ = true → extra.val > 0 → pinned.val + extra.val ≤ budget.val ⦄ := by
  unfold cache_can_admit_extra
  split_ifs
  · simp [WP.spec_ok]; intro h; scalar_tac
  · simp [WP.spec_ok]
  · step*

theorem cache_needs_eviction_iff_over_budget_or_count (used extra budget : Std.U64) (count : Std.U32) :
    cache_needs_eviction used extra budget count ⦃ fun need =>
      need = false ↔
        used.val + extra.val ≤ budget.val ∧
        (extra.val > 0 → count.val < 256) ∧
        count.val ≤ 256 ⦄ := by
  unfold cache_needs_eviction
  step*

theorem pinned_cache_entry_never_evicted (cand : CacheEvictCand) (best : CacheEvictBest)
    (h : cand.users > 0#u32) :
    cache_evict_eligible cand.users = ok false ∧
    cache_evict_better cand best = ok false := by
  have hne : cand.users ≠ 0#u32 := by scalar_tac
  constructor
  · simp [cache_evict_eligible, hne]
  · simp [cache_evict_better, cache_evict_eligible, hne]

theorem superseded_cache_entry_evicted_first (lu1 lu2 cr1 cr2 : Std.I64) :
    cache_evict_better ⟨0#u32, true, lu1, cr1⟩ ⟨true, false, lu2, cr2⟩ = ok true ∧
    cache_evict_better ⟨0#u32, false, lu1, cr1⟩ ⟨true, true, lu2, cr2⟩ = ok false := by
  simp [cache_evict_better, cache_evict_eligible]

theorem cache_evict_prefers_older_lru (sup : Bool) (lu1 lu2 cr1 cr2 : Std.I64) (h : lu1 < lu2) :
    cache_evict_better ⟨0#u32, sup, lu1, cr1⟩ ⟨true, sup, lu2, cr2⟩ = ok true := by
  unfold cache_evict_better cache_evict_eligible
  have hne : lu1 ≠ lu2 := by scalar_tac
  simp [hne, h]

theorem cache_cmd_replay_and_pin_safety (isSingle matches_ : Bool) :
    cache_cmd_entry_action true isSingle matches_ false = ok CacheCmdAction.Keep ∧
    cache_cmd_entry_action false true true true = ok CacheCmdAction.KeepWithError ∧
    cache_cmd_entry_action false false true true = ok CacheCmdAction.Keep := by
  simp [cache_cmd_entry_action]

theorem cache_save_rejects_failed_or_exact_hit (r : SaveCacheInput) :
    can_save_cache { r with exit_zero := false } = ok false ∧
    can_save_cache { r with was_exact_hit := true } = ok false ∧
    can_save_cache { r with budget := 0#u64 } = ok false := by
  refine ⟨?_, ?_, ?_⟩ <;> (simp only [can_save_cache]; split_ifs <;> simp_all)

theorem cache_spec_hashfiles_requires_checkout (r : CacheSpecInput) :
    cache_spec_admit { r with uses_hash_files := true, checkout := false } = ok false := by
  simp only [cache_spec_admit]; split_ifs <;> simp_all

theorem cached_job_never_emits_exit_before_save_finishes :
    finish_step PrepState.Ready true false = ok FinishAction.StartSave ∧
    finish_step PrepState.Saving true false = ok FinishAction.WaitSave ∧
    finish_step PrepState.Saving true true = ok FinishAction.EmitExit := by
  simp [finish_step]

theorem secret_job_never_joins_service_bridge (grantNet hasSvcs : Bool) :
    select_network true grantNet hasSvcs ≠ ok NetMode.JobPrivate := by
  cases grantNet <;> simp [select_network]

theorem native_service_never_uses_workflow_home (reuse : Bool) :
    service_network_mode true reuse = ok ServiceNetMode.NativeRelay := by
  simp [service_network_mode]

theorem preflight_unpinned_never_incompatible (sup img pull mm : Bool) :
    preflight_verdict false sup img pull mm ≠ ok PreflightVerdict.Incompatible := by
  cases pull <;> simp [preflight_verdict]

theorem unhealthy_or_stopped_service_fails (h : Bool) :
    container_readiness false h false = ok ServiceReadiness.Failed ∧
    container_readiness true h true = ok ServiceReadiness.Failed := by
  cases h <;> simp [container_readiness]

theorem sweep_disconnects_only_wanted_on_unwanted_net (nw cw : Bool) :
    sweep_net_disconnect nw cw = ok true ↔ ¬nw ∧ cw := by
  simp only [sweep_net_disconnect]; split_ifs <;> simp_all

theorem mount_rejects_system_overlap_and_ungranted_rw (r : MountInput) :
    mount_admit { r with is_mac := false, linux_safe_target := false } = ok false ∧
    mount_admit { r with overlaps_prior := true } = ok false ∧
    mount_admit { r with is_ro := false, in_writable := false } = ok false := by
  refine ⟨?_, ?_, ?_⟩ <;> (simp only [mount_admit]; split_ifs <;> simp_all)

theorem custom_image_requires_checkout_and_local (hasImg validImg : Bool) :
    use_repo_image false true hasImg validImg = ok false ∧
    use_repo_image true false hasImg validImg = ok false := by
  constructor <;> (simp only [use_repo_image]; split_ifs <;> simp_all)

theorem secret_job_forbids_pr_non_linux_and_non_local (r : SecretJobInput) :
    (r.pr_number ≠ 0#u64 → secret_job_admit r = ok false) ∧
    secret_job_admit { r with is_linux := false } = ok false ∧
    secret_job_admit { r with local_only := false } = ok false ∧
    secret_job_admit { r with has_volume := true } = ok false ∧
    secret_job_admit { r with has_merge := true } = ok false := by
  refine ⟨?_, ?_, ?_, ?_, ?_⟩
  · intro h; simp [secret_job_admit, h]
  · simp [secret_job_admit]
  · simp [secret_job_admit]
  · simp [secret_job_admit]
  · simp [secret_job_admit]

theorem secret_file_len_bounded (isFile : Bool) (len : Std.U64) :
    valid_secret_file_len isFile len = ok true ↔ isFile ∧ 1#u64 ≤ len ∧ len ≤ 65536#u64 := by
  simp only [valid_secret_file_len]; split_ifs <;> simp_all

end Proofs.Services
