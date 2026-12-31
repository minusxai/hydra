import Scheduler
open Aeneas Aeneas.Std Result
open scheduler.network

namespace Proofs.Network

theorem peer_trust_rejects_tagged_zero_owner_and_stopped (r : PeerTrustInput) :
    peer_trusted { r with backend_running := false } = ok false ∧
    peer_trusted { r with is_tagged := true } = ok false ∧
    peer_trusted { r with expected_owner := 0#u64 } = ok false := by
  refine ⟨?_, ?_, ?_⟩ <;> (simp only [peer_trusted]; split_ifs <;> simp_all)

theorem tailnet_member_rejects_sharee_and_tagged (r : TailnetMemberInput) :
    tailnet_member_trusted { r with sharee := true } = ok false ∧
    tailnet_member_trusted { r with tagged := true } = ok false := by
  constructor <;> (simp only [tailnet_member_trusted]; split_ifs <;> simp_all)

theorem sensitive_http_header_strictly_single_valued (v : Bool) :
    http_header_admit v true true = ok false := by
  simp only [http_header_admit]; split_ifs <;> simp_all

theorem hub_access_stale_snapshot_denies_all (r : HubAccessInput) (h : r.age_ms > 30000#u64) :
    hub_access_allowed r = ok false := by
  unfold hub_access_allowed
  have hle : ¬(r.age_ms ≤ 30000#u64) := by scalar_tac
  cases r.has_origin <;> cases r.is_restricted <;> cases r.is_report <;> cases r.is_post <;> simp [hle]

theorem restricted_device_only_post_report_no_origin (r : HubAccessInput) :
    hub_access_allowed { r with has_origin := true, is_restricted := true } = ok false ∧
    hub_access_allowed { r with is_restricted := true, is_report := false } = ok false ∧
    hub_access_allowed { r with is_restricted := true, is_post := false } = ok false := by
  refine ⟨?_, ?_, ?_⟩ <;> (simp only [hub_access_allowed]; split_ifs <;> simp_all)

theorem hub_api_routes_require_x_hydra (r : HubRouteInput) :
    hub_route_admit { r with route := HubRoute.Events, x_hydra := false } = ok RouteDecision.Deny403 ∧
    hub_route_admit { r with route := HubRoute.Pair, x_hydra := false } = ok RouteDecision.Deny403 ∧
    hub_route_admit { r with route := HubRoute.Api, x_hydra := false } = ok RouteDecision.Deny403 := by
  simp [hub_route_admit]

theorem hub_control_routes_enforce_locality_and_origin (r : HubRouteInput) :
    hub_route_admit { r with route := HubRoute.Events, x_hydra := true, has_origin := true } = ok RouteDecision.Deny403 ∧
    hub_route_admit { r with route := HubRoute.Events, x_hydra := true, has_origin := false, is_local_ip := false } = ok RouteDecision.Deny403 ∧
    hub_route_admit { r with route := HubRoute.Pair, x_hydra := true, has_origin := false } = ok RouteDecision.Deny403 := by
  simp [hub_route_admit]

theorem relay_forbids_missing_headers_or_wrong_path (po he hs hd : Bool) :
    relay_admit false po he hs hd = ok RelayDecision.NotFound ∧
    relay_admit true true false hs hd = ok RelayDecision.Deny ∧
    relay_admit true true he false hd = ok RelayDecision.Deny ∧
    relay_admit true true he hs false = ok RelayDecision.Deny := by
  refine ⟨?_, ?_, ?_, ?_⟩ <;> (simp only [relay_admit]; split_ifs <;> simp_all)

theorem dashboard_blocks_private_routes_even_for_owner (r : DashboardAccessInput) :
    dashboard_access { r with is_private_route := true } = ok false := by
  simp only [dashboard_access]; split_ifs <;> simp_all

theorem dashboard_pair_is_owner_only_and_stale_cache_denies_members (r : DashboardAccessInput) :
    dashboard_access { r with is_owner := false, is_pair := true } = ok false ∧
    (r.cache_age_ms ≥ 15000#u64 → dashboard_access { r with is_owner := false } = ok false) := by
  refine ⟨?_, ?_⟩
  · unfold dashboard_access; cases r.is_root <;> cases r.clean_api_path <;> cases r.login_nonempty <;> simp
  · intro h; unfold dashboard_access
    have hlt : ¬(r.cache_age_ms < 15000#u64) := by scalar_tac
    cases r.is_root <;> cases r.clean_api_path <;> cases r.login_nonempty <;> cases r.is_pair <;> simp [hlt]

theorem dev_proxy_owner_only_and_no_authority (r : DevProxyInput) :
    dev_proxy_admit { r with is_owner := false } = ok false ∧
    dev_proxy_admit { r with has_authority := true } = ok false := by
  constructor <;> (simp only [dev_proxy_admit]; split_ifs <;> simp_all)

theorem setup_runner_requires_private_and_admin (r s : Bool) :
    setup_runner_admit r s false true = ok false ∧
    setup_runner_admit r s true false = ok false := by
  constructor <;> (simp only [setup_runner_admit]; split_ifs <;> simp_all)

theorem setup_webhook_requires_prior_watch (r s : Bool) :
    setup_webhook_admit r s false = ok false := by
  simp only [setup_webhook_admit]; split_ifs <;> simp_all

theorem watch_receive_auth_failure_never_refreshes (r : WatchReceiveInput) :
    watch_receive_decide { r with sig_ok := false } = ok WatchReceive.Deny403 ∧
    watch_receive_decide { r with repo_ok := false } ≠ ok WatchReceive.RefreshAndRecord ∧
    watch_receive_decide ⟨true, true, true, true, true, true⟩ = ok WatchReceive.Dup202 := by
  refine ⟨?_, ?_, ?_⟩
  · simp [watch_receive_decide]
  · simp only [watch_receive_decide]; split_ifs <;> simp_all
  · simp [watch_receive_decide]

theorem fifo_evict_preserves_capacity_bound (len cap : Std.U32) (h : len ≤ cap) :
    fifo_evict_after_push len cap ⦃ fun res => res.1.val ≤ cap.val ⦄ := by
  unfold fifo_evict_after_push
  split_ifs
  · simp [WP.spec_ok]
  · simp [WP.spec_ok]
  · step*

theorem watch_http_rejects_duplicate_headers (r : WatchHttpInput) :
    (r.delivery_cnt ≠ 1#u32 → watch_http_admit { r with is_post := true, is_events := true } = ok WatchHttp.Deny403) ∧
    watch_http_admit { r with is_post := false } = ok WatchHttp.NotFound404 := by
  refine ⟨?_, ?_⟩
  · intro h; simp [watch_http_admit, h]
  · simp [watch_http_admit]

theorem heartbeat_stale_never_succeeds_and_bounds_at_20 (att : Std.U32) (seen base : Std.U64) (onl err : Bool) :
    (seen ≤ base → heartbeat_step att seen base onl err ≠ ok HbStep.Ok) ∧
    (att ≥ 19#u32 → seen ≤ base → heartbeat_step att seen base onl err = ok HbStep.ErrTimeout) := by
  refine ⟨?_, ?_⟩
  · intro h; unfold heartbeat_step
    have hgt : ¬(seen > base) := by scalar_tac
    simp only [hgt, ↓reduceIte]; split_ifs <;> simp_all
  · intro ha h; unfold heartbeat_step
    have hgt : ¬(seen > base) := by scalar_tac
    simp [hgt, ha]

theorem client_idle_protects_busy_and_live_fresh (isNew onl : Bool) :
    client_idle_ok true isNew onl = ok false ∧
    client_idle_ok false true true = ok false := by
  simp [client_idle_ok]

theorem client_budget_bounded_by_engine (cpu ram cores bytes : Std.U64) :
    client_budget_fits cpu ram cores bytes ⦃ fun ok_ =>
      ok_ = true → cpu.val ≤ cores.val ∧ ram.val ≤ bytes.val / 1073741824 ⦄ := by
  unfold client_budget_fits
  step*

theorem client_rollback_preserves_upgrade_and_cleans_fresh :
    client_rollback true false = ok RollbackPlan.RestorePrevious ∧
    client_rollback false true = ok RollbackPlan.CleanFresh := by
  simp [client_rollback]

theorem docker_host_rejects_remote_tcp :
    docker_host_policy true false = ok HostPolicy.RejectRemote := by
  simp [docker_host_policy]

theorem foreign_os_service_never_modified_or_removed :
    may_change_service true false = ok false := by
  simp [may_change_service]

end Proofs.Network
