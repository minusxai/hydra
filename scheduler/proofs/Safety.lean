import Scheduler
import Proofs.Distributed
import Proofs.Services
import Proofs.Worker
import Proofs.GitHub
import Proofs.Network
import Proofs.Persistence
import Proofs.Telemetry
open Aeneas Aeneas.Std Result
open scheduler

namespace Safety

theorem admitted_iff (c : AdmitCheck) :
    admit c = ok true ↔
    c.ready ∧ c.compatible ∧ (c.required = 0#u32 ∨ c.required = c.arch) ∧
    c.gpu ≤ c.available ∧ c.cpu ≤ c.usable ∧ c.service ≤ c.permanent ∧
    c.ram ≤ c.memory ∧ c.disk ≤ c.storage := by
  simp only [admit]
  split_ifs <;> simp_all

theorem winner_is_admissible (r : ReplaceCheck) (h : replace r = ok true) :
    r.candidate.ready ∧ r.candidate.compatible ∧
    (r.candidate.required = 0#u32 ∨ r.candidate.required = r.candidate.arch) ∧
    r.candidate.gpu ≤ r.candidate.available ∧ r.candidate.cpu ≤ r.candidate.usable ∧
    r.candidate.service ≤ r.candidate.permanent ∧ r.candidate.ram ≤ r.candidate.memory ∧
    r.candidate.disk ≤ r.candidate.storage := by
  apply (admitted_iff r.candidate).mp
  unfold replace at h
  cases e : admit r.candidate with
  | ret b => cases b <;> simp_all
  | _ => simp_all

theorem exploit_iff_lower_cost (r : ReplaceCheck) (valid : admit r.candidate = ok true) :
    replace { r with occupied := true, explore := false } = ok true ↔ r.cost < r.best := by
  simp [replace, valid]

theorem explore_iff_lower_rank (r : ReplaceCheck) (valid : admit r.candidate = ok true) :
    replace { r with occupied := true, explore := true } = ok true ↔ r.rank < r.best_rank := by
  simp [replace, valid]

theorem smoothing_exact (prior sample : Std.U32) :
    scheduler.update prior sample ⦃ fun result =>
      result.val = (3 * prior.val + sample.val + 2) / 4 ⦄ := by
  unfold scheduler.update
  step*

theorem smoothing_in_range (prior sample : Std.U32) :
    scheduler.update prior sample ⦃ fun result =>
      min prior.val sample.val ≤ result.val ∧ result.val ≤ max prior.val sample.val ⦄ := by
  step with smoothing_exact
  omega

-- Discounts never erase queue time. For valid inputs even the maximum
-- runtime, wait and combined penalties fit in a 32-bit millisecond cost.
theorem estimate_bounded (base waiting failures busy discount : Std.U32)
    (hb : base ≤ 86400000#u32) (hw : waiting ≤ 86400000#u32)
    (hf : failures ≤ 100#u32) (hp : busy ≤ 100#u32) (hd : discount ≤ 100#u32) :
    estimate base waiting failures busy discount ⦃ fun cost =>
      waiting.val ≤ cost.val ∧ cost.val ≤ 345600000 ∧
      cost.val = base.val + waiting.val + base.val * (failures.val + busy.val) / 100 -
        base.val * discount.val / 100 ⦄ := by
  have penaltyBound : base.val * (failures.val + busy.val) ≤ base.val * 200 :=
    Nat.mul_le_mul_left _ (by scalar_tac)
  have discountBound : base.val * discount.val ≤ base.val * 100 :=
    Nat.mul_le_mul_left _ (by scalar_tac)
  unfold estimate
  split_ifs <;> try scalar_tac
  step*; simp_all only [U32.cast_U64_val_eq]; scalar_tac

theorem estimate_rejects_invalid_inputs (base waiting failures busy discount : Std.U32)
    (bad : base > 86400000#u32 ∨ waiting > 86400000#u32 ∨ failures > 100#u32 ∨
      busy > 100#u32 ∨ discount > 100#u32) :
    estimate base waiting failures busy discount = ok 4294967295#u32 := by
  unfold estimate
  split_ifs <;> first | rfl | tauto

theorem exploration_bound (cost fastest : Std.U32) :
    near cost fastest ⦃ fun b => b = true ↔ cost.val * 4 ≤ fastest.val * 5 ⦄ := by
  unfold near
  step*

theorem cold_start_never_explores (alternatives : Bool) (draw : Std.U32) :
    scheduler.explore false alternatives draw = ok false := by
  simp [scheduler.explore]

theorem borrower_cannot_exceed_budget (request remaining : Std.U32) :
    throttle request remaining ⦃ fun cap => cap ≤ request ∧ cap ≤ remaining ⦄ := by
  unfold throttle
  split_ifs <;> simp [WP.spec_ok] <;> scalar_tac

/-- A job that starts before an older one still leaves the older one its room. -/
theorem older_job_keeps_its_room (free ahead job waiting : Std.U32) :
    leaves_room free ahead job waiting ⦃ fun ok =>
      ok = true ↔ job.val + waiting.val ≤ free.val + ahead.val ⦄ := by
  unfold leaves_room
  step*

-- Rust consumes predicates computed from one scheduler snapshot. These
-- properties range over every possible combination, including stale inputs.
theorem dispatch_iff_dependencies_clear (failed allDone blocked : Bool) :
    dag_step failed allDone blocked = ok 1#u32 ↔ ¬failed ∧ allDone ∧ ¬blocked := by
  simp only [dag_step]
  split_ifs <;> simp_all

theorem skip_iff_parent_failed (failed allDone blocked : Bool) :
    dag_step failed allDone blocked = ok 2#u32 ↔ failed := by
  simp only [dag_step]
  split_ifs <;> simp_all

theorem workflow_success_requires_all_finished (finished failed cancelled cancelling started : Bool) :
    workflow_state finished failed cancelled cancelling started = ok 3#u32 ↔
      finished ∧ ¬failed ∧ ¬cancelled := by
  simp only [workflow_state]
  split_ifs <;> simp_all

theorem immediate_cancellation_iff (queued workflow delivered : Bool) :
    cancel_now queued workflow delivered = ok true ↔ queued ∨ (workflow ∧ ¬delivered) := by
  simp only [cancel_now]
  split_ifs <;> simp_all

theorem lost_contact_requeue_iff (r : RequeueLostInput) :
    requeue_lost r = ok true ↔
      r.running ∧ ¬r.hosted ∧ ¬r.delivered ∧ ¬r.available := by
  simp only [requeue_lost]
  split_ifs <;> simp_all

theorem preflight_retry_iff (r : PreflightRetryInput) :
    retry_preflight r = ok true ↔
      r.running ∧ r.delivered ∧ ¬r.prepared ∧ r.declined ∧ ¬r.has_error ∧
      ¬r.has_exit ∧ ¬r.repository ∧ ¬r.service_error := by
  simp only [retry_preflight]
  split_ifs <;> simp_all

theorem successful_exit_iff (serviceErr late cancelling err nonzero : Bool) :
    completion serviceErr late cancelling err nonzero = ok 3#u32 ↔
      ¬serviceErr ∧ ¬late ∧ ¬cancelling ∧ ¬err ∧ ¬nonzero := by
  simp only [completion]
  split_ifs <;> simp_all

-- A lost service comes first. Otherwise running too long is a failure, even
-- though stopping the job looks like a cancellation.
theorem late_job_fails (serviceErr cancelling err nonzero : Bool) :
    completion serviceErr true cancelling err nonzero =
      ok (if serviceErr then 6#u32 else 4#u32) := by
  cases serviceErr <;> simp [completion]

theorem finished_job_never_times_out (elapsed : Std.U64) (requested : Std.U32) :
    timed_out false elapsed requested = ok false := by
  simp [timed_out]

-- Whatever the workflow asks for, a running job ends within a day and is
-- never stopped in its first minute.
theorem timeout_bounded (requested : Std.U32) (elapsed : Std.U64) :
    timed_out true elapsed requested ⦃ fun late =>
      (elapsed.val ≥ 86400000 → late = true) ∧ (elapsed.val < 60000 → late = false) ⦄ := by
  have hm : timeout_minutes requested ⦃ fun m => 1 ≤ m.val ∧ m.val ≤ 1440 ⦄ := by
    unfold timeout_minutes
    split_ifs <;> simp [WP.spec_ok]; scalar_tac
  unfold timed_out
  simp only [↓reduceIte]
  step with hm as ⟨m, hlo, hhi⟩
  step*
  have h : i1.val = m.val := by
    rw [i1_post, UScalar.cast_val_eq]
    exact Nat.mod_eq_of_lt (by simp; scalar_tac)
  constructor <;> intro _ <;> simp; all_goals scalar_tac

theorem expiry_iff (active : Bool) (age : Std.U32) :
    expired active age = ok true ↔ active ∧ age ≥ 90000#u32 := by
  simp only [expired]
  split_ifs <;> simp_all

theorem lease_release_iff_no_consumers (count : Std.U32) :
    release_lease count = ok true ↔ count = 0#u32 := by
  simp [release_lease]

theorem lease_refuses_changed_identity (r : LeaseInvalidInput) :
    lease_invalid { r with changed := true } = ok true := by
  simp only [lease_invalid]
  split_ifs <;> simp_all

theorem lost_ready_service_interrupts (r : LeaseInvalidInput) :
    lease_invalid { r with present := false, ready := true } = ok true := by
  simp [lease_invalid]

theorem lost_service_waits_for_delivered_consumer :
    service_loss true = ok 2#u32 ∧ service_loss false = ok 6#u32 := by
  simp [service_loss]

theorem repository_slot_iff (free enough conflict : Bool) (lanes : Std.U32) :
    repo_slot free enough conflict lanes = ok true ↔
      free ∧ enough ∧ ¬conflict ∧ lanes < 2#u32 := by
  simp only [repo_slot]
  split_ifs <;> simp_all

theorem create_or_start_requires_unmarked (state : Std.U32) (cancel marked cpuFree retire : Bool) :
    (worker_action state cancel marked cpuFree retire = ok 1#u32 ∨
      worker_action state cancel marked cpuFree retire = ok 2#u32) ↔
        state ≤ 1#u32 ∧ ¬cancel ∧ ¬marked := by
  simp only [worker_action]
  split_ifs <;> simp_all

theorem native_launch_iff (reported cancel marked : Bool) :
    worker_result reported cancel marked = ok 1#u32 ↔ ¬reported ∧ ¬cancel ∧ ¬marked := by
  simp only [worker_result]
  split_ifs <;> simp_all

theorem reservation_blocks_iff (r : ReservationBlockInput) :
    blocks_reservation r = ok true ↔
      r.active ∧ ¬(r.runner ∧ r.idle ∧ r.allow_idle ∧ ¬r.cancelling) := by
  simp only [blocks_reservation]
  split_ifs <;> simp_all

theorem host_available_iff (online compute gpuFree room conflict : Bool) :
    host_available online compute gpuFree room conflict = ok true ↔
      online ∧ compute ∧ gpuFree ∧ room ∧ ¬conflict := by
  simp only [host_available]
  split_ifs <;> simp_all

theorem listener_idle_iff (claimed listening present : Bool) :
    worker_listener claimed listening present = ok 1#u32 ↔
      ¬claimed ∧ listening ∧ present := by
  simp only [worker_listener]
  split_ifs <;> simp_all

theorem claimed_listener_always_busy (listening present : Bool) :
    worker_listener true listening present = ok 2#u32 := by
  simp [worker_listener]

theorem remaining_exact (capacity reserved : Std.U32) :
    remaining capacity reserved ⦃ fun free => free.val = capacity.val - reserved.val ⦄ := by
  unfold remaining
  split_ifs <;> step*

theorem remaining_u64_exact (total used : Std.U64) :
    remaining_u64 total used ⦃ fun free => free.val = total.val - used.val ⦄ := by
  unfold remaining_u64
  split_ifs <;> step*

-- A volume can be provisioned independently of all CPU and RAM reservations.
theorem volume_admit_iff (r : VolumeAdmitInput) :
    volume_admit r = ok true ↔
      r.online ∧ r.compute ∧ ¬r.exclusive ∧
      r.disk > 0#u32 ∧ r.disk ≤ r.available_disk := by
  simp only [volume_admit]
  split_ifs <;> simp_all

theorem persistent_service_admit_iff (r : PersistentServiceInput) :
    persistent_service_admit r = ok true ↔
      r.online ∧ r.compute ∧ ¬r.exclusive ∧ r.volume_ready ∧
      r.cpu > 0#u32 ∧ r.cpu ≤ r.available_cpu ∧
      r.ram > 0#u32 ∧ r.ram ≤ r.available_ram := by
  simp only [persistent_service_admit]
  split_ifs <;> simp_all

-- Availability may be rounded down or saturated at zero after a budget cut.
-- Even so, admission leaves room for existing allocations in each dimension.
theorem persistent_service_fits_node (r : PersistentServiceInput)
    (cores usedCores memory usedMemory : Nat)
    (cpu : r.available_cpu.val ≤ cores - usedCores)
    (ram : r.available_ram.val ≤ memory - usedMemory)
    (grant : persistent_service_admit r = ok true) :
    usedCores + r.cpu.val ≤ cores ∧ usedMemory + r.ram.val ≤ memory := by
  obtain ⟨_, _, _, _, hcpu, hcores, hram, hmem⟩ := (persistent_service_admit_iff r).mp grant
  constructor <;> scalar_tac

theorem volume_fits_disk (r : VolumeAdmitInput) (capacity reserved : Nat)
    (space : r.available_disk.val ≤ capacity - reserved)
    (grant : volume_admit r = ok true) :
    reserved + r.disk.val ≤ capacity := by
  obtain ⟨_, _, _, hpos, hfit⟩ := (volume_admit_iff r).mp grant
  scalar_tac

-- Apply to each budget independently. Even if a configuration change left
-- reservations over budget, no positive additional request can be admitted.
theorem no_overcommit (capacity reserved request : Std.U32) :
    remaining capacity reserved ⦃ fun free =>
      request > 0#u32 → request ≤ free → reserved.val + request.val ≤ capacity.val ⦄ := by
  unfold remaining
  split_ifs <;> step*

theorem release_is_monotone (capacity before after : Std.U32) (h : after ≤ before) :
    remaining capacity after ⦃ fun free =>
      capacity.val - before.val ≤ free.val ∧ free.val ≤ capacity.val ⦄ := by
  unfold remaining
  split_ifs <;> step*; scalar_tac

theorem dispatch_iff_unclaimed (ended claimed cancelling : Bool) :
    hosted_dispatch ended claimed cancelling = ok HostedDispatch.Send ↔
      ¬ended ∧ ¬claimed ∧ ¬cancelling := by
  simp only [hosted_dispatch]
  split_ifs <;> simp_all

-- Once the nonce has been persisted, a second contender or a restarted
-- dispatcher must reconcile the existing claim, including on cancellation.
theorem persisted_claim_blocks_redispatch (ended cancelling : Bool) :
    hosted_dispatch ended true cancelling = ok HostedDispatch.Ignore := by
  cases ended <;> rfl

theorem retire_listener_iff (sameRegistration offlineTwice present claimed : Bool) :
    retire_listener sameRegistration offlineTwice present claimed = ok true ↔
      sameRegistration ∧ offlineTwice ∧ present ∧ ¬claimed := by
  simp only [retire_listener]
  split_ifs <;> simp_all

theorem busy_listener_never_retires (sameRegistration offlineTwice present : Bool) :
    retire_listener sameRegistration offlineTwice present true = ok false := by
  cases sameRegistration <;> cases offlineTwice <;> cases present <;> rfl

end Safety
