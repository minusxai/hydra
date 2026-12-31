// Exercise the verified decision kernels across distributed execution, cache/service
// isolation, worker/accelerator lifecycles, GitHub CI, network ACL, persistence and telemetry.
use scheduler::{distributed, github, network, persistence, services, telemetry, worker};

fn valid_hosted() -> github::HostedEligibility {
    github::HostedEligibility {
        enabled: true,
        has_secrets: false,
        local_only: false,
        disallowed_kind: false,
        target_ok: true,
        checkout_ok: true,
        is_linux: true,
        is_x64: true,
        needs_gpu_or_xcode: false,
        has_volumes_or_services: false,
        cpu: 2,
        max_cpu: 2,
        ram: 5,
        max_ram: 5,
        disk: 1,
    }
}

fn valid_secret_job() -> services::SecretJobInput {
    services::SecretJobInput {
        has_repo_grant: true,
        has_job_grant: true,
        checkout: true,
        local_only: true,
        is_linux: true,
        has_volume: false,
        pr_number: 0,
        has_merge: false,
        allowed_event: true,
        no_caches: true,
        no_volumes: true,
        no_services: true,
        key_count: 1,
        all_keys_granted: true,
    }
}

#[test]
fn distributed_and_hosted_security_boundaries() {
    assert!(!github::can_host_github(github::HostedEligibility {
        has_secrets: true,
        ..valid_hosted()
    }));
    assert!(!github::can_host_github(github::HostedEligibility {
        local_only: true,
        ..valid_hosted()
    }));
    assert!(github::can_host_github(valid_hosted()));
    assert!(!github::can_host_github(github::HostedEligibility {
        cpu: 3,
        max_cpu: 4,
        ..valid_hosted()
    }));
    assert!(distributed::version_enough(distributed::VersionCheck {
        has_min: true,
        has_actual: true,
        act_maj: 16,
        act_min: 1000,
        act_pat: 0,
        req_maj: 16,
        req_min: 2,
        req_pat: 0,
    }));
    assert!(!distributed::version_enough(distributed::VersionCheck {
        has_min: true,
        has_actual: true,
        act_maj: 15,
        act_min: 9999,
        act_pat: 0,
        req_maj: 16,
        req_min: 0,
        req_pat: 0,
    }));
    assert!(!distributed::cache_key_len_ok(u32::MAX, true, 0));
    assert!(distributed::cache_key_len_ok(448, true, 0));
    assert!(!distributed::cache_key_len_ok(449, true, 0));
}

#[test]
fn pull_request_borrows_only_its_own_main_scope() {
    let scope = |manual, source_id, pr_number, arch| services::CacheScope {
        manual,
        source_id,
        is_pr: pr_number > 0,
        pr_number,
        arch,
    };
    let pr = || scope(false, 7, 1, 1);
    let main = || scope(false, 7, 0, 1);
    assert!(services::cache_scope_readable(pr(), pr()));
    assert!(services::cache_scope_readable(pr(), main()));
    assert!(!services::cache_scope_equal(pr(), main()));
    assert!(!services::cache_scope_readable(main(), pr()));
    for entry in [
        scope(false, 7, 2, 1),
        scope(false, 8, 0, 1),
        scope(false, 7, 0, 2),
        scope(true, 7, 0, 1),
    ] {
        assert!(!services::cache_scope_readable(pr(), entry));
    }
    assert!(!services::cache_scope_readable(
        scope(true, 7, 0, 1),
        main()
    ));
    let rank = services::cache_restore_rank;
    assert_eq!(
        [
            rank(true, true, true, true),
            rank(false, true, true, true),
            rank(true, true, false, true),
            rank(false, true, false, true),
            rank(false, false, true, true),
        ],
        [4, 3, 2, 1, 0]
    );
}

#[test]
fn cache_eviction_pin_safety_and_secret_isolation() {
    assert!(!services::cache_evict_eligible(1));
    assert!(services::cache_evict_eligible(0));
    assert!(!services::cache_evict_better(
        services::CacheEvictCand {
            users: 1,
            superseded: true,
            last_used: 0,
            created: 0,
        },
        services::CacheEvictBest {
            has_best: false,
            superseded: false,
            last_used: 10,
            created: 10,
        },
    ));
    assert!(services::cache_evict_better(
        services::CacheEvictCand {
            users: 0,
            superseded: false,
            last_used: 5,
            created: 10,
        },
        services::CacheEvictBest {
            has_best: true,
            superseded: false,
            last_used: 10,
            created: 0,
        },
    ));
    for (cand, best, evicts) in [(true, false, true), (false, true, false)] {
        assert_eq!(
            services::cache_evict_better(
                services::CacheEvictCand {
                    users: 0,
                    superseded: cand,
                    last_used: 5,
                    created: 5,
                },
                services::CacheEvictBest {
                    has_best: true,
                    superseded: best,
                    last_used: 5,
                    created: 5,
                },
            ),
            evicts
        );
    }
    assert!(!services::cache_can_admit_extra(80, 30, 100));
    assert!(services::cache_can_admit_extra(70, 30, 100));
    assert!(!services::can_save_cache(services::SaveCacheInput {
        exit_zero: false,
        running: true,
        active: true,
        budget: 100,
        was_exact_hit: false,
        exact_exists_now: false,
    }));
    assert!(!services::can_save_cache(services::SaveCacheInput {
        exit_zero: true,
        running: true,
        active: true,
        budget: 100,
        was_exact_hit: true,
        exact_exists_now: false,
    }));
    assert!(!services::secret_job_admit(services::SecretJobInput {
        pr_number: 1,
        ..valid_secret_job()
    }));
    assert!(services::secret_job_admit(valid_secret_job()));
}

#[test]
fn worker_accelerator_and_network_invariants() {
    for cancelled in [false, true] {
        for marked in [false, true] {
            assert!(matches!(
                worker::tart_reconcile(false, cancelled, marked, false),
                worker::TartAction::WaitRecovery
            ));
        }
    }
    assert_eq!(
        [0, 1, 512, 2048, 2049, u32::MAX].map(worker::container_pids),
        [128, 1, 512, 2048, 2048, 2048]
    );
    assert!(worker::job_pids_ok(true, 2048));
    assert!(!worker::job_pids_ok(true, 2049));
    assert!(!worker::job_pids_ok(true, 0));
    assert!(!worker::job_pids_ok(false, 512));
    assert_eq!(worker::reconcile_failure_step(1, true), (2, false));
    assert_eq!(worker::reconcile_failure_step(2, false), (3, false));
    assert_eq!(worker::reconcile_failure_step(2, true), (3, true));
    assert_eq!(
        worker::observe_listener_state(worker::ListenerObsInput {
            was_busy: true,
            marker_io_err: false,
            marked: false,
            has_worker: false,
            has_listener: false,
            log_ok: false,
            log_claimed: false,
            log_listening: false,
            was_idle: false,
        }),
        2
    );
    assert_eq!(
        worker::observe_listener_state(worker::ListenerObsInput {
            was_busy: false,
            marker_io_err: true,
            marked: false,
            has_worker: false,
            has_listener: true,
            log_ok: true,
            log_claimed: false,
            log_listening: true,
            was_idle: true,
        }),
        0
    );
    assert!(!worker::tart_recover_vm(true, true));
    assert!(worker::tart_recover_vm(true, false));

    assert!(!network::hub_access_allowed(network::HubAccessInput {
        age_ms: 30_001,
        peer_known: true,
        host_ok: true,
        has_origin: false,
        origin_matches: true,
        is_restricted: false,
        is_report: false,
        is_post: false,
    }));
    assert!(!network::dashboard_access(network::DashboardAccessInput {
        login_nonempty: true,
        is_owner: true,
        cache_age_ms: 0,
        in_members: true,
        host_named: true,
        origin_ok: true,
        is_root: false,
        clean_api_path: true,
        is_pair: false,
        is_private_route: true,
    }));
}

#[test]
fn github_persistence_and_telemetry_invariants() {
    assert!(!github::webhook_admit(github::WebhookInput {
        known_repo: true,
        signed: false,
        is_private: true,
        name_eq: true,
        id_eq: true,
        has_work: true,
    }));
    assert!(github::include_lane(false, true, true, false));
    assert!(matches!(
        github::held_secret_release(true, github::GateState::Pending),
        github::HeldRelease::WaitGate
    ));
    assert!(matches!(
        github::held_secret_release(true, github::GateState::Pass),
        github::HeldRelease::Release
    ));

    let row = persistence::update_profile(persistence::ProfileUpdateInput {
        has_rt: true,
        rt: 10_000,
        has_w: true,
        w: 2_000,
        fail: 10,
        samples: 5,
        dur: 999_999,
        wait: 500,
        failed: true,
    });
    assert_eq!(row.runtime, 10_000);
    assert_eq!(row.wait, 2_000);
    assert!(row.failures <= 100);
    assert_eq!(row.samples, 6);

    assert_eq!(telemetry::host_cpu_report(false, 80), (0, false));
    assert_eq!(telemetry::host_cpu_report(true, 150), (100, true));
    assert_eq!(
        telemetry::forecast_eligible(true, telemetry::AllocMode::Policy, true, 0, 100),
        (false, 0)
    );
    assert!(!telemetry::backtest_ingest(100, 100));
    assert!(telemetry::backtest_ingest(99, 100));
}

#[test]
fn storage_and_service_reservations_are_independent() {
    use scheduler::{
        persistent_service_admit, volume_admit, PersistentServiceInput, VolumeAdmitInput,
    };

    let disk = || VolumeAdmitInput {
        online: true,
        compute: true,
        exclusive: false,
        disk: 10,
        available_disk: scheduler::remaining(12, 2),
    };
    let service = || PersistentServiceInput {
        online: true,
        compute: true,
        exclusive: false,
        volume_ready: true,
        cpu: 2,
        available_cpu: scheduler::remaining(4, 2),
        ram: 4,
        available_ram: scheduler::remaining(8, 4),
    };

    // No space for a second volume is needed to run a service on the first.
    assert!(volume_admit(disk()));
    assert!(!volume_admit(VolumeAdmitInput {
        available_disk: 0,
        ..disk()
    }));
    assert!(persistent_service_admit(service()));
    for blocked in [
        PersistentServiceInput {
            online: false,
            ..service()
        },
        PersistentServiceInput {
            compute: false,
            ..service()
        },
        PersistentServiceInput {
            exclusive: true,
            ..service()
        },
        PersistentServiceInput {
            volume_ready: false,
            ..service()
        },
        PersistentServiceInput {
            available_cpu: 1,
            ..service()
        },
        PersistentServiceInput {
            available_ram: 3,
            ..service()
        },
        PersistentServiceInput {
            cpu: 0,
            ..service()
        },
        PersistentServiceInput {
            ram: 0,
            ..service()
        },
    ] {
        assert!(!persistent_service_admit(blocked));
    }
}

#[test]
fn volume_consumers_protect_files_until_release() {
    use distributed::{
        can_remove_volume, volume_slot_free, volume_step, VolumeStatus, VolumeTransition,
    };
    assert!(matches!(
        volume_step(VolumeStatus::Creating, false, false, true),
        VolumeTransition::KeepReady
    ));
    assert!(matches!(
        services::select_workdir(false, false, true),
        services::WorkdirMode::Volume
    ));
    assert!(!volume_slot_free(false, 0));
    assert!(volume_slot_free(true, 0));
    assert!(!volume_slot_free(true, 1));
    assert!(!can_remove_volume(true, true, false));
    assert!(!can_remove_volume(true, false, true));
    assert!(can_remove_volume(true, false, false));
    assert!(matches!(
        volume_step(VolumeStatus::Deleting, false, false, true),
        VolumeTransition::KeepDeleting
    ));
    assert!(matches!(
        volume_step(VolumeStatus::Deleting, true, false, false),
        VolumeTransition::Remove
    ));
    assert!(!services::secret_job_admit(services::SecretJobInput {
        has_volume: true,
        ..valid_secret_job()
    }));
}

#[test]
fn running_containers_apply_cpu_limit_changes() {
    assert!(worker::should_update_limit(2, 200, 75));
    assert!(worker::should_update_limit(2, 75, 200));
    assert!(!worker::should_update_limit(2, 75, 75));
    assert!(!worker::should_update_limit(1, 200, 75));
}

#[test]
fn exhausted_budgets_and_elapsed_deadlines_clamp_at_zero() {
    for (total, used) in [
        (0, 0),
        (1, u64::MAX),
        (u64::MAX, 0),
        (u64::MAX, u64::MAX - 1),
        (u64::MAX, u64::MAX),
    ] {
        assert_eq!(telemetry::mem_used(total, used), total.saturating_sub(used));
    }
    for mib in [0_u64, 1023, 1024, 1025, 4096] {
        assert_eq!(
            worker::metal_free_mib(1_048_576, mib, 0, 0),
            mib.saturating_sub(1024)
        );
    }
    for (now, expected) in [(9, 5), (10, 5), (14, 1), (15, 0), (16, 0), (u64::MAX, 0)] {
        assert_eq!(
            github::push_cooldown_remaining_ms(false, false, false, 10, 5, now),
            expected
        );
    }
}

#[test]
fn cache_at_capacity_reserves_a_slot_for_positive_growth() {
    let full = u64::MAX;
    assert!(!services::cache_needs_eviction(full, 0, full, 256));
    assert!(services::cache_needs_eviction(full, 1, full, 255));
    assert!(!services::cache_needs_eviction(full - 1, 1, full, 255));
    assert!(services::cache_needs_eviction(full - 1, 1, full, 256));
    assert!(services::cache_needs_eviction(0, full, full - 1, 0));
}
