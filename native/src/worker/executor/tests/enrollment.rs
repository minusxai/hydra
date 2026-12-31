// One fake engine per test. A gate blocks a real CLI subprocess while the
// worker continues polling. Every provider call uses the child-only PATH.
use super::*;

const DOCKER: &str = r#"
cd "$(dirname "$0")"
echo "$*" >> calls
test ! -f offline || exit 1
case "$1" in
  info) echo x86_64 ;;
  ps)
    case "$*" in
      *'--filter label='*) exit 0 ;;
      *) cat state ;;
    esac ;;
  create) echo created >state ;;
  start)
    echo running >state
    touch entered
    while test -e gate; do sleep 0.02; done ;;
  exec)
    test ! -f broker_down || exit 1
    if test "$2" = -i; then cat >delivered; fi ;;
  logs) echo 'Listening for Jobs' ;;
  top) echo '10 Runner.Listener' ;;
  rm)
    test ! -e blocked || exit 1
    : >state
    echo "$3" ;;
esac
"#;

fn wait_for(path: &Path) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(8);
    while !path.exists() {
        ensure!(Instant::now() < until, "Timed out waiting for {path:?}");
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

fn fixture(
    root: &Path,
    test: impl FnOnce(&mut ExecContext<'_>, &mut Executors, &mut Value, &mut Value) -> Result<()>,
) -> Result<()> {
    fs::write(root.join("runner"), "owner/project\n")?;
    fs::write(root.join("state"), "")?;
    let docker = write_script(root, "docker", DOCKER)?;
    let (cfg, mut runtime, mut services, mut metrics) =
        test_harness(root, json!({"docker":docker}))?;
    let mut job = json!({"id":new_id(), "status":"running","runner":"owner/project","limit":1});
    services.sync(&json!({"jobs":[job]}))?;
    let mut ctx = ExecContext {
        cfg: &cfg,
        profiles: &json!([]),
        runtime: &mut runtime,
        services: &mut services,
        metrics: &mut metrics,
    };
    test(&mut ctx, &mut Executors::new(), &mut job, &mut json!({}))
}

#[test]
fn delivery_or_cancellation_during_registration() -> Result<()> {
    // Never replace PATH in the parallel test process.
    const ENV: &str = "HYDRA_TEST_ENROLL_ROOT";
    let Some(dir) = std::env::var_os(ENV) else {
        let tmp = tempfile::tempdir()?;
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(tmp.path().to_owned()).chain(std::env::split_paths(&path));
        let status = Command::new(std::env::current_exe()?)
            .env(ENV, tmp.path())
            .env("PATH", std::env::join_paths(dirs)?)
            .args(["--exact", std::thread::current().name().unwrap()])
            .status()?;
        ensure!(
            status.success() && tmp.path().join("finished").exists(),
            "registration test failed"
        );
        return Ok(());
    };
    let root = Path::new(&dir);
    for cancel in [false, true] {
        fixture(root, |ctx, exec, job, runs| {
            let id = s(&job["id"]).to_owned();
            let gate = root.join("gate.jit");
            fs::write(&gate, "")?;
            write_script(
                root,
                "gh",
                &format!(
                    r#"
cd "$(dirname "$0")"
case "$*" in
  *generate-jitconfig*)
    cat >/dev/null
    touch entered.jit
    while test -e gate.jit; do sleep 0.02; done
    echo '{{"encoded_jit_config":"jit-fixture","runner":{{"id":77,"name":"hydra-{}"}}}}' ;;
  *repos/owner/project*) echo '{{"full_name":"owner/project","private":true,"permissions":{{"admin":true}}}}' ;;
  *) exit 1 ;;
esac
"#,
                    &id[..12]
                ),
            )?;
            let poll =
                |exec: &mut Executors, ctx: &mut ExecContext<'_>, job: &Value, runs: &mut Value| {
                    exec.dispatch_and_reconcile(root, ctx, std::slice::from_ref(job), runs)
                };
            poll(exec, ctx, job, runs)?;
            wait_for(&root.join("entered.jit"))?;
            if cancel {
                // Another assignment loses Docker while GitHub is issuing JIT.
                fs::write(root.join("offline"), "")?;
                assert!(exec.docker.mark_lost(ctx.cfg));
                job["status"] = json!("cancelling");
            }
            poll(exec, ctx, job, runs)?;
            assert!(!terminal(&runs[&id]));
            if cancel {
                // Docker returns before the worker probes it again.
                fs::remove_file(root.join("offline"))?;
            }
            fs::remove_file(&gate)?;
            wait_for_run(&mut exec.docker, &id, runs, |r| {
                r["telemetry"]["createMs"].is_number()
            });
            if cancel {
                assert!(!root.join("delivered").exists());
                assert!(!exec.docker.mark_lost(ctx.cfg));
            }
            poll(exec, ctx, job, runs)?;
            let receipt: Value =
                serde_json::from_slice(&fs::read(root.join(format!("hydra-{id}.registration")))?)?;
            assert_eq!(receipt, json!({"repo":"owner/project","id":77}));
            assert!(!fs::read_to_string(root.join("calls"))?.contains("jit-fixture"));
            assert!(!runs.to_string().contains("jit-fixture"));
            let delivered = root.join("delivered");
            if cancel {
                assert!(!delivered.exists());
                assert_eq!(runs[&id]["exit"], 137);
            } else {
                assert_eq!(runs[&id]["runnerState"], "idle");
                assert_eq!(fs::read_to_string(&delivered)?, "jit-fixture");
                fs::remove_file(delivered)?;
            }
            fs::remove_file(root.join("entered.jit"))?;
            Ok(())
        })?;
    }
    fs::write(root.join("finished"), "")?;
    Ok(())
}

#[test]
fn cleanup_holds_reservation_through_engine_loss_and_failed_removal() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for cancel in [false, true] {
        fixture(root, |ctx, exec, job, runs| {
            let id = s(&job["id"]).to_owned();
            let marker = root.join(format!("hydra-j-{id}"));
            for flag in ["gate", "blocked", "broker_down"] {
                fs::write(root.join(flag), "")?;
            }
            let poll =
                |ctx: &mut ExecContext<'_>, exec: &mut Executors, job: &Value, runs: &mut Value| {
                    exec.dispatch_and_reconcile(root, ctx, std::slice::from_ref(job), runs)
                };
            poll(ctx, exec, job, runs)?;
            wait_for(&root.join("entered"))?;
            if cancel {
                job["status"] = json!("cancelling");
            }
            poll(ctx, exec, job, runs)?;
            assert!(marker.exists() && !terminal(&runs[&id]));
            fs::remove_file(root.join("gate"))?;
            wait_for_run(&mut exec.docker, &id, runs, |r| {
                r["telemetry"]["createMs"].is_number()
            });
            fs::write(root.join("offline"), "")?;
            poll(ctx, exec, job, runs)?;
            assert!(!exec.docker_up() && !terminal(&runs[&id]));
            fs::remove_file(root.join("offline"))?;
            assert!(!exec.docker.mark_lost(ctx.cfg));
            for _ in 0..4 {
                poll(ctx, exec, job, runs)?;
                assert!(exec.docker_up() && !terminal(&runs[&id]));
            }
            let mut cleaned = json!({});
            exec.sync_and_cleanup(root, ctx, &[], runs, &mut cleaned)?;
            assert!(marker.exists() && !runs[&id].is_null());
            fs::remove_file(root.join("blocked"))?;
            poll(ctx, exec, job, runs)?;
            if cancel {
                assert_eq!(runs[&id]["exit"], 137);
            } else {
                assert!(s(&runs[&id]["error"]).contains("Runner enrollment failed"));
            }
            let calls = fs::read_to_string(root.join("calls"))?;
            assert_eq!(
                calls.lines().filter(|l| l.starts_with("create ")).count(),
                1
            );
            assert_eq!(calls.lines().any(|l| l.starts_with("exec ")), !cancel);
            exec.sync_and_cleanup(root, ctx, &[], runs, &mut cleaned)?;
            assert!(runs.as_object().unwrap().is_empty() && !marker.exists());
            fs::remove_file(root.join("entered"))?;
            fs::remove_file(root.join("calls"))?;
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn restart_never_reenrolls_an_existing_claim() -> Result<()> {
    for state in ["", "created", "running"] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fixture(root, |ctx, exec, job, runs| {
            let id = s(&job["id"]);
            claim(&root.join(format!("hydra-j-{id}")))?;
            fs::write(root.join("state"), state)?;
            exec.dispatch_and_reconcile(root, ctx, std::slice::from_ref(job), runs)?;
            if state == "running" {
                assert_eq!(runs[id]["runnerState"], "idle");
            } else {
                assert!(s(&runs[id]["error"]).contains("Interrupted assignment"));
            }
            assert!(!fs::read_to_string(root.join("calls"))?.contains("create "));
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn withdrawn_offer_keeps_marker_until_enrollment_stops() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fixture(root, |ctx, exec, job, runs| {
        let id = s(&job["id"]);
        let marker = root.join(format!("hydra-j-{id}"));
        fs::write(root.join("gate"), "")?;
        // No GitHub calls even if the cancellation check regresses.
        fs::write(root.join("broker_down"), "")?;
        exec.dispatch_and_reconcile(root, ctx, std::slice::from_ref(job), runs)?;
        wait_for(&root.join("entered"))?;
        let mut cleaned = json!({});
        exec.sync_and_cleanup(root, ctx, &[], runs, &mut cleaned)?;
        assert!(marker.exists() && !runs[id].is_null());
        fs::remove_file(root.join("gate"))?;
        wait_for_run(&mut exec.docker, id, runs, |r| {
            r["telemetry"]["createMs"].is_number()
        });
        exec.sync_and_cleanup(root, ctx, &[], runs, &mut cleaned)?;
        assert!(!marker.exists() && runs[id].is_null());
        let calls = fs::read_to_string(root.join("calls"))?;
        assert!(!calls.lines().any(|line| line.starts_with("exec ")));
        assert!(fs::read_to_string(root.join("state"))?.is_empty());
        Ok(())
    })
}

#[test]
fn disabled_runner_never_starts_a_container() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fixture(root, |ctx, exec, job, runs| {
        fs::remove_file(root.join("runner"))?;
        exec.dispatch_and_reconcile(root, ctx, std::slice::from_ref(job), runs)?;
        assert!(s(&runs[s(&job["id"])]["error"]).contains("Runner enrollment failed"));
        assert!(!fs::read_to_string(root.join("calls"))?.contains("create "));
        Ok(())
    })
}
