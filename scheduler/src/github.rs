// Verified GitHub webhook admission, provenance authorization, repository,
// schedule and hosted admission and retry rules.

pub enum CollaboratorRole {
    None,
    Read,
    Triage,
    Write,
    Maintain,
    Admin,
}

pub enum ActivityKind {
    Push,
    ForcePush,
    BranchCreation,
    PrMerge,
    Other,
}

pub enum HostedPreflight {
    Send,
    Cancel,
    InterruptUnsupported,
    InterruptRepo,
    InterruptWorkflow,
}

pub enum ReconcileOutcome {
    Wait,
    Bind,
    InterruptTimeout,
    InterruptAmbiguous,
}

pub enum GhConclusion {
    Success,
    Failure,
    Cancelled,
    Other,
}

pub enum HostedErrAction {
    RetryPreflight,
    InterruptPreflight,
    InterruptExpired,
    KeepConfirming,
}

pub enum PrSubmitMode {
    LocalWorkflow,
    HostedPrFallback,
}

pub enum RefAdmitAction {
    FinishStale,
    CancelDeleteClosed,
    DedupeSameRev,
    Defer,
    SupersedeAndAdmit,
    AdmitFresh,
}

pub enum RepoErrAction {
    Retry,
    FinishSilent,
    PublishError,
}

pub enum GateState {
    Pending,
    Pass,
    Fail,
}

pub enum HeldRelease {
    None,
    WaitGate,
    StopFailedGate,
    Release,
}

pub fn repo_match(is_private: bool, name_eq: bool, id_eq: bool) -> bool {
    is_private && name_eq && id_eq
}

pub fn actor_authorized(login_nonempty: bool, login_eq: bool, role: CollaboratorRole) -> bool {
    if !login_nonempty || !login_eq {
        return false;
    }
    match role {
        CollaboratorRole::Write | CollaboratorRole::Maintain | CollaboratorRole::Admin => true,
        CollaboratorRole::None | CollaboratorRole::Read | CollaboratorRole::Triage => false,
    }
}

pub struct ProvenanceCheck {
    pub ref_eq: bool,
    pub after_eq: bool,
    pub kind: ActivityKind,
    pub is_main_push: bool,
    pub before_eq: bool,
}

pub struct WebhookInput {
    pub known_repo: bool,
    pub signed: bool,
    pub is_private: bool,
    pub name_eq: bool,
    pub id_eq: bool,
    pub has_work: bool,
}

pub struct HostedRunCheck {
    pub id_valid: bool,
    pub run_matches_or_null: bool,
    pub title_ok: bool,
    pub main_branch: bool,
    pub is_dispatch: bool,
    pub attempt_one: bool,
    pub path_ok: bool,
    pub is_pr_fallback: bool,
    pub head_eq_base: bool,
    pub private_repo: bool,
    pub repo_id_eq: bool,
    pub repo_name_eq: bool,
}

pub struct RepoConfigCheck {
    pub has_id: bool,
    pub has_repo: bool,
    pub has_secret: bool,
    pub has_workflow: bool,
    pub has_schedule: bool,
    pub has_lanes: bool,
    pub has_manual: bool,
    pub has_hook: bool,
    pub has_pr_fallback: bool,
    pub has_req_main: bool,
    pub has_reporter: bool,
    pub has_push_policy: bool,
    pub push_policy_ok: bool,
}

pub struct WorkflowFileCheck {
    pub cfg_path_ok: bool,
    pub row_path_eq: bool,
    pub rev_ok: bool,
    pub sha_ok: bool,
    pub is_file: bool,
    pub resp_path_eq: bool,
    pub is_b64: bool,
    pub size: u32,
    pub decoded_len: u32,
}

pub struct RepoAdmitRefInput {
    pub is_stale: bool,
    pub is_closed: bool,
    pub has_prev: bool,
    pub same_id: bool,
    pub same_sha: bool,
    pub same_base: bool,
    pub prev_active: bool,
    pub cancel_in_progress: bool,
    pub cooldown_active: bool,
}

pub struct RetryDeliveryInput {
    pub is_redelivery: bool,
    pub id_valid: bool,
    pub status_null: bool,
    pub status_code: u32,
    pub age_ms: u64,
    pub has_redelivery: bool,
    pub already_retried: bool,
}

pub struct ScheduleEnqueueInput {
    pub exists_today_or_open: bool,
    pub repo_ok: bool,
    pub main_ok: bool,
    pub scheduled_min: u32,
    pub same_day: bool,
    pub hour: u32,
    pub minute: u32,
}

pub struct ScheduleGateInput {
    pub has_req_wf: bool,
    pub repo_ok: bool,
    pub run_found: bool,
    pub run_id_ok: bool,
    pub completed: bool,
    pub success: bool,
}

pub fn provenance_valid(r: ProvenanceCheck) -> bool {
    let kind_ok = match r.kind {
        ActivityKind::Push
        | ActivityKind::ForcePush
        | ActivityKind::BranchCreation
        | ActivityKind::PrMerge => true,
        ActivityKind::Other => false,
    };
    r.ref_eq && r.after_eq && kind_ok && (!r.is_main_push || r.before_eq)
}

pub fn webhook_sig_valid(
    has_prefix: bool,
    secret_nonempty: bool,
    hex_len: u32,
    mac_valid: bool,
) -> bool {
    has_prefix && secret_nonempty && hex_len == 64 && mac_valid
}

pub fn webhook_admit(r: WebhookInput) -> bool {
    r.known_repo && r.signed && repo_match(r.is_private, r.name_eq, r.id_eq) && r.has_work
}

pub fn task_admit(active_count: u32, already_active: bool) -> bool {
    active_count < 32 && !already_active
}

pub fn hosted_run_valid(r: HostedRunCheck) -> bool {
    r.id_valid
        && r.run_matches_or_null
        && r.title_ok
        && r.main_branch
        && r.is_dispatch
        && r.attempt_one
        && r.path_ok
        && (!r.is_pr_fallback || r.head_eq_base)
        && r.private_repo
        && r.repo_id_eq
        && r.repo_name_eq
}

pub fn hosted_preflight(
    cancelling: bool,
    can_host: bool,
    repo_ok: bool,
    workflow_ok: bool,
) -> HostedPreflight {
    if cancelling {
        HostedPreflight::Cancel
    } else if !can_host {
        HostedPreflight::InterruptUnsupported
    } else if !repo_ok {
        HostedPreflight::InterruptRepo
    } else if !workflow_ok {
        HostedPreflight::InterruptWorkflow
    } else {
        HostedPreflight::Send
    }
}

pub fn hosted_reconcile(match_count: u32, age_ms: u64) -> ReconcileOutcome {
    if match_count == 0 {
        if age_ms > 300_000 {
            ReconcileOutcome::InterruptTimeout
        } else {
            ReconcileOutcome::Wait
        }
    } else if match_count == 1 {
        ReconcileOutcome::Bind
    } else {
        ReconcileOutcome::InterruptAmbiguous
    }
}

pub fn hosted_completion(cancelling: bool, conclusion: GhConclusion) -> u32 {
    if cancelling {
        5
    } else {
        match conclusion {
            GhConclusion::Cancelled => 5,
            GhConclusion::Success => 3,
            GhConclusion::Failure => 4,
            GhConclusion::Other => 6,
        }
    }
}

pub fn hosted_should_cancel(
    completed: bool,
    job_cancelling: bool,
    already_cancelled: bool,
) -> bool {
    !completed && job_cancelling && !already_cancelled
}

// Without a nonce nothing was sent, so asking GitHub again is safe. `age_ms`
// counts from placement before the nonce and from the dispatch after it.
pub fn hosted_error_action(has_nonce: bool, age_ms: u64) -> HostedErrAction {
    if !has_nonce {
        if age_ms <= 300_000 {
            HostedErrAction::RetryPreflight
        } else {
            HostedErrAction::InterruptPreflight
        }
    } else if age_ms > 93_600_000 {
        HostedErrAction::InterruptExpired
    } else {
        HostedErrAction::KeepConfirming
    }
}

pub fn push_policy_valid(cancel_in_progress: bool, cooldown_s: u32) -> bool {
    cooldown_s <= 86_400 && (!cancel_in_progress || cooldown_s == 0)
}

pub fn push_cooldown_remaining_ms(
    cancel_in_progress: bool,
    manual_cancelled: bool,
    prev_active: bool,
    ended_ms: u64,
    cooldown_ms: u64,
    now_ms: u64,
) -> u64 {
    if cancel_in_progress || manual_cancelled || prev_active || cooldown_ms == 0 || ended_ms == 0 {
        0
    } else if now_ms <= ended_ms {
        cooldown_ms
    } else {
        let elapsed = now_ms - ended_ms;
        crate::remaining_u64(cooldown_ms, elapsed)
    }
}

pub fn push_should_defer_before_plan(
    is_push: bool,
    has_prev: bool,
    same_id: bool,
    same_rev: bool,
    cancel_in_progress: bool,
    prev_active: bool,
    cooldown_active: bool,
) -> bool {
    is_push
        && has_prev
        && !same_id
        && !same_rev
        && !cancel_in_progress
        && (prev_active || cooldown_active)
}

pub fn repo_config_valid(r: RepoConfigCheck) -> bool {
    let schedule_only =
        r.has_schedule && !r.has_workflow && !r.has_lanes && !r.has_manual && !r.has_hook;
    let secret_ok = r.has_secret || schedule_only;
    let any_mode = r.has_workflow || r.has_schedule || r.has_lanes;
    r.has_id
        && r.has_repo
        && secret_ok
        && any_mode
        && (!r.has_pr_fallback || r.has_workflow)
        && (!r.has_req_main || r.has_schedule)
        && (!r.has_manual || r.has_reporter)
        && (!r.has_push_policy || (r.has_lanes && r.push_policy_ok))
}

// Fail-open lane selection: incomplete diff, malformed entry or invalid regex never skips a lane.
pub fn include_lane(
    diff_complete: bool,
    entries_valid: bool,
    regex_valid: bool,
    matched: bool,
) -> bool {
    !diff_complete || !entries_valid || !regex_valid || matched
}

pub fn merge_commit_valid(sha_eq: bool, parent_count: u32, p0_base: bool, p1_head: bool) -> bool {
    sha_eq && parent_count == 2 && p0_base && p1_head
}

pub fn workflow_file_valid(r: WorkflowFileCheck) -> bool {
    r.cfg_path_ok
        && r.row_path_eq
        && r.rev_ok
        && r.sha_ok
        && r.is_file
        && r.resp_path_eq
        && r.is_b64
        && r.size >= 1
        && r.size <= 65_536
        && r.decoded_len == r.size
}

pub fn pr_submit_mode(
    has_fallback: bool,
    is_pr: bool,
    targets_main: bool,
    all_compatible: bool,
    fits_locally: bool,
) -> PrSubmitMode {
    if has_fallback && is_pr && targets_main && all_compatible && !fits_locally {
        PrSubmitMode::HostedPrFallback
    } else {
        PrSubmitMode::LocalWorkflow
    }
}

pub fn repo_admit_ref(r: RepoAdmitRefInput) -> RefAdmitAction {
    if r.is_stale {
        RefAdmitAction::FinishStale
    } else if r.is_closed {
        RefAdmitAction::CancelDeleteClosed
    } else if !r.has_prev || r.same_id {
        RefAdmitAction::AdmitFresh
    } else if r.same_sha && r.same_base {
        RefAdmitAction::DedupeSameRev
    } else if !r.cancel_in_progress && (r.prev_active || r.cooldown_active) {
        RefAdmitAction::Defer
    } else if r.prev_active {
        RefAdmitAction::SupersedeAndAdmit
    } else {
        RefAdmitAction::AdmitFresh
    }
}

pub fn retry_webhook_delivery(r: RetryDeliveryInput) -> bool {
    let failed_status =
        r.status_code == 0 || r.status_code >= 500 || (r.status_null && r.age_ms > 30_000);
    !r.is_redelivery && r.id_valid && failed_status && !r.has_redelivery && !r.already_retried
}

pub fn repo_backoff_ms(is_schedule: bool, tries: u32) -> u32 {
    if is_schedule || tries >= 15 {
        30_000
    } else {
        tries * 2_000
    }
}

// A closed pull request is retried until its run is cancelled. Giving up
// quietly is right only while the revision's publisher still has to report.
pub fn repo_error_action(
    admitted: bool,
    tries: u32,
    is_pr_or_push: bool,
    closed: bool,
    has_publisher: bool,
) -> RepoErrAction {
    if admitted || tries < 5 || !is_pr_or_push || closed {
        RepoErrAction::Retry
    } else if has_publisher {
        RepoErrAction::FinishSilent
    } else {
        RepoErrAction::PublishError
    }
}

pub fn schedule_enqueue(r: ScheduleEnqueueInput) -> bool {
    !r.exists_today_or_open
        && r.repo_ok
        && r.main_ok
        && r.scheduled_min < 1440
        && r.same_day
        && r.hour < 24
        && r.minute < 60
        && r.hour * 60 + r.minute >= r.scheduled_min
}

pub fn schedule_gate(r: ScheduleGateInput) -> GateState {
    if !r.has_req_wf {
        if r.repo_ok {
            GateState::Pass
        } else {
            GateState::Fail
        }
    } else if !r.run_found {
        GateState::Pending
    } else if !r.run_id_ok {
        GateState::Fail
    } else if !r.completed {
        GateState::Pending
    } else if r.success {
        GateState::Pass
    } else {
        GateState::Fail
    }
}

pub fn held_secret_release(any_ready_held: bool, gate: GateState) -> HeldRelease {
    if !any_ready_held {
        HeldRelease::None
    } else {
        match gate {
            GateState::Pass => HeldRelease::Release,
            GateState::Fail => HeldRelease::StopFailedGate,
            GateState::Pending => HeldRelease::WaitGate,
        }
    }
}

pub fn manual_trusted(actor_ok: bool, triggering_ok: bool, is_main_tip: bool) -> bool {
    actor_ok && triggering_ok && is_main_tip
}

pub struct HostedEligibility {
    pub enabled: bool,
    pub has_secrets: bool,
    pub local_only: bool,
    pub disallowed_kind: bool,
    pub target_ok: bool,
    pub checkout_ok: bool,
    pub is_linux: bool,
    pub is_x64: bool,
    pub needs_gpu_or_xcode: bool,
    pub has_volumes_or_services: bool,
    pub cpu: u32,
    pub max_cpu: u32,
    pub ram: u32,
    pub max_ram: u32,
    pub disk: u32,
}

// Security boundary: secrets, localOnly, volumes, non-Linux, non-x64, GPU,
// volumes, services, or over-budget jobs can never spill to GitHub-hosted runners.
pub fn can_host_github(r: HostedEligibility) -> bool {
    let cpu_cap = if r.max_cpu <= 2 { r.max_cpu } else { 2 };
    let ram_cap = if r.max_ram <= 5 { r.max_ram } else { 5 };
    r.enabled
        && !r.has_secrets
        && !r.local_only
        && !r.disallowed_kind
        && r.target_ok
        && r.checkout_ok
        && r.is_linux
        && r.is_x64
        && !r.needs_gpu_or_xcode
        && !r.has_volumes_or_services
        && r.cpu >= 1
        && r.cpu <= cpu_cap
        && r.ram >= 1
        && r.ram <= ram_cap
        && r.disk <= 1
}
