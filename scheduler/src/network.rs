// Verified networking, access control, enrollment setup, watch
// webhook deduplication and client installation/rollback decisions.

pub enum HubRoute {
    Root,
    ClientBin,
    Events,
    Pair,
    Api,
    Unknown,
}

pub enum RouteDecision {
    Allow,
    Deny403,
    NotFound404,
}

pub enum RelayDecision {
    NotFound,
    Deny,
    Forward,
}

pub enum JoinDocker {
    Native,
    WslFallback,
    Fail,
}

pub enum WatchReceive {
    Deny403,
    BadJson400,
    Dup202,
    RefreshAndRecord,
}

pub enum WatchHttp {
    NotFound404,
    Deny403,
    Proceed,
}

pub enum HbStep {
    Ok,
    ErrRuntime,
    ErrTimeout,
    Wait,
}

pub enum RollbackPlan {
    RestorePrevious,
    CleanFresh,
    StopOnly,
}

pub enum HostPolicy {
    UseContext,
    UseLocalHost,
    RejectRemote,
}

pub struct PeerTrustInput {
    pub backend_running: bool,
    pub address_ok: bool,
    pub known: bool,
    pub expected_owner: u64,
    pub peer_uid: u64,
    pub is_tagged: bool,
}

pub struct TailnetMemberInput {
    pub running: bool,
    pub has_suffix: bool,
    pub sharee: bool,
    pub tagged: bool,
    pub dns_ok: bool,
    pub has_uid: bool,
    pub has_login: bool,
}

pub struct HubAccessInput {
    pub age_ms: u64,
    pub peer_known: bool,
    pub host_ok: bool,
    pub has_origin: bool,
    pub origin_matches: bool,
    pub is_restricted: bool,
    pub is_report: bool,
    pub is_post: bool,
}

pub struct HubRouteInput {
    pub route: HubRoute,
    pub is_get: bool,
    pub is_post: bool,
    pub x_hydra: bool,
    pub has_origin: bool,
    pub is_local_ip: bool,
    pub pair_cfg: bool,
}

pub struct DashboardAccessInput {
    pub login_nonempty: bool,
    pub is_owner: bool,
    pub cache_age_ms: u64,
    pub in_members: bool,
    pub host_named: bool,
    pub origin_ok: bool,
    pub is_root: bool,
    pub clean_api_path: bool,
    pub is_pair: bool,
    pub is_private_route: bool,
}

pub struct DevProxyInput {
    pub single_host: bool,
    pub single_login: bool,
    pub login_nonempty: bool,
    pub is_owner: bool,
    pub host_named: bool,
    pub has_origin: bool,
    pub single_origin_ok: bool,
    pub has_authority: bool,
}

pub struct WatchReceiveInput {
    pub sig_ok: bool,
    pub delivery_nonempty: bool,
    pub event_ok: bool,
    pub json_ok: bool,
    pub repo_ok: bool,
    pub seen: bool,
}

pub struct WatchHttpInput {
    pub is_post: bool,
    pub is_events: bool,
    pub delivery_cnt: u32,
    pub event_cnt: u32,
    pub sig_cnt: u32,
    pub all_ascii: bool,
}

// Enrolment, the client's choice of hub and hub access all rest on this test.
pub fn peer_trusted(r: PeerTrustInput) -> bool {
    r.backend_running
        && r.address_ok
        && r.known
        && r.expected_owner > 0
        && r.peer_uid == r.expected_owner
        && !r.is_tagged
}

pub fn tailnet_member_trusted(r: TailnetMemberInput) -> bool {
    r.running && r.has_suffix && !r.sharee && !r.tagged && r.dns_ok && r.has_uid && r.has_login
}

pub fn http_header_admit(valid_ascii: bool, already_seen: bool, is_sensitive: bool) -> bool {
    valid_ascii && (!is_sensitive || !already_seen)
}

pub fn hub_access_allowed(r: HubAccessInput) -> bool {
    let origin_ok = !r.has_origin || r.origin_matches;
    let role_ok = !r.is_restricted || (r.is_report && r.is_post && !r.has_origin);
    r.age_ms <= 30_000 && r.peer_known && r.host_ok && origin_ok && role_ok
}

pub fn hub_route_admit(r: HubRouteInput) -> RouteDecision {
    match r.route {
        HubRoute::Root | HubRoute::ClientBin => {
            if r.is_get {
                RouteDecision::Allow
            } else {
                RouteDecision::NotFound404
            }
        }
        HubRoute::Events => {
            if !r.x_hydra || !r.is_post || r.has_origin || !r.is_local_ip {
                RouteDecision::Deny403
            } else {
                RouteDecision::Allow
            }
        }
        HubRoute::Pair => {
            if !r.x_hydra || !r.is_post || !r.pair_cfg || !r.has_origin {
                RouteDecision::Deny403
            } else {
                RouteDecision::Allow
            }
        }
        HubRoute::Api => {
            if r.x_hydra {
                RouteDecision::Allow
            } else {
                RouteDecision::Deny403
            }
        }
        HubRoute::Unknown => RouteDecision::NotFound404,
    }
}

pub fn relay_admit(
    path_eq: bool,
    is_post: bool,
    has_event: bool,
    has_sig: bool,
    has_delivery: bool,
) -> RelayDecision {
    if !path_eq || !is_post {
        RelayDecision::NotFound
    } else if !has_event || !has_sig || !has_delivery {
        RelayDecision::Deny
    } else {
        RelayDecision::Forward
    }
}

pub fn dashboard_access(r: DashboardAccessInput) -> bool {
    let user_ok = r.is_owner || (!r.is_pair && r.cache_age_ms < 15_000 && r.in_members);
    let path_ok = (r.is_root || r.clean_api_path) && !r.is_private_route;
    r.login_nonempty && user_ok && r.host_named && r.origin_ok && path_ok
}

pub fn dev_proxy_admit(r: DevProxyInput) -> bool {
    let origin_ok = !r.has_origin || r.single_origin_ok;
    r.single_host
        && r.single_login
        && r.login_nonempty
        && r.is_owner
        && r.host_named
        && origin_ok
        && !r.has_authority
}

pub fn setup_runner_admit(
    running: bool,
    syntax_ok: bool,
    private_repo: bool,
    admin_perm: bool,
) -> bool {
    running && syntax_ok && private_repo && admin_perm
}

pub fn setup_webhook_admit(running: bool, syntax_ok: bool, watched_eq: bool) -> bool {
    running && syntax_ok && watched_eq
}

pub fn setup_join_docker(native_ok: bool, is_windows: bool) -> JoinDocker {
    if native_ok {
        JoinDocker::Native
    } else if is_windows {
        JoinDocker::WslFallback
    } else {
        JoinDocker::Fail
    }
}

pub fn watch_receive_decide(r: WatchReceiveInput) -> WatchReceive {
    if !r.sig_ok || !r.delivery_nonempty || !r.event_ok {
        WatchReceive::Deny403
    } else if !r.json_ok {
        WatchReceive::BadJson400
    } else if !r.repo_ok {
        WatchReceive::Deny403
    } else if r.seen {
        WatchReceive::Dup202
    } else {
        WatchReceive::RefreshAndRecord
    }
}

pub fn fifo_evict_after_push(len_before: u32, cap: u32) -> (u32, bool) {
    if cap == 0 {
        (0, true)
    } else if len_before >= cap {
        (cap, true)
    } else {
        (len_before + 1, false)
    }
}

pub fn watch_http_admit(r: WatchHttpInput) -> WatchHttp {
    if !r.is_post || !r.is_events {
        WatchHttp::NotFound404
    } else if r.delivery_cnt == 1 && r.event_cnt == 1 && r.sig_cnt == 1 && r.all_ascii {
        WatchHttp::Proceed
    } else {
        WatchHttp::Deny403
    }
}

pub fn heartbeat_step(
    attempt: u32,
    seen: u64,
    baseline: u64,
    online: bool,
    has_err: bool,
) -> HbStep {
    if seen > baseline {
        if online {
            return HbStep::Ok;
        }
        if has_err {
            return HbStep::ErrRuntime;
        }
    }
    if attempt >= 19 {
        HbStep::ErrTimeout
    } else {
        HbStep::Wait
    }
}

pub fn client_idle_ok(busy: bool, is_new: bool, online: bool) -> bool {
    !busy && !(is_new && online)
}

pub fn client_budget_fits(dev_cpu: u64, dev_ram: u64, cores: u64, bytes: u64) -> bool {
    let mem_gib = bytes / 1_073_741_824;
    dev_cpu <= cores && dev_ram <= mem_gib
}

pub fn client_rollback(upgrade: bool, is_new: bool) -> RollbackPlan {
    if upgrade {
        RollbackPlan::RestorePrevious
    } else if is_new {
        RollbackPlan::CleanFresh
    } else {
        RollbackPlan::StopOnly
    }
}

pub fn docker_host_policy(has_host: bool, local_sock: bool) -> HostPolicy {
    if !has_host {
        HostPolicy::UseContext
    } else if local_sock {
        HostPolicy::UseLocalHost
    } else {
        HostPolicy::RejectRemote
    }
}

// Foreign OS login services lacking Hydra's ownership marker are never modified or removed.
pub fn may_change_service(exists: bool, owned_marker: bool) -> bool {
    !exists || owned_marker
}
