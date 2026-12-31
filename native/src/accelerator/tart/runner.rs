// Disposable networked macOS GitHub Actions runner in an isolated Tart clone.
// No host mounts, host logins or credentials. Ordinary Tart jobs stay offline.
use super::*;

const RUNNER_VERSION: &str = "2.339.1";
const RUNNER_URL: &str = "https://github.com/actions/runner/releases/download/v2.339.1/actions-runner-osx-arm64-2.339.1.tar.gz";
const RUNNER_SHA256: &str = "7858ee3f0b31047857e4d2a5ab1858ac57dc585152033cc3c806434376826962";
const BROKER_URL: &str = "https://broker.actions.githubusercontent.com/";
const RUNNER_CPU: u64 = 2;
const RUNNER_RAM_GIB: u64 = 4;
const MIN_TART_VERSION: [u32; 3] = [2, 0, 0];
const PREP_TIMEOUT_SECS: u64 = 360;
#[cfg(all(test, unix))]
const MAX_OBSERVE_LINE: usize = 8192;

const RUNNER_EXEC_SCRIPT: &str = concat!(
    "umask 077; ",
    "IFS= read -r ACTIONS_RUNNER_INPUT_JITCONFIG; ",
    "test -n \"$ACTIONS_RUNNER_INPUT_JITCONFIG\"; ",
    "export ACTIONS_RUNNER_INPUT_JITCONFIG; ",
    "export PATH=\"$PATH:/usr/local/bin:/opt/homebrew/bin:/opt/hydra/rust/bin\"; ",
    "cd \"$HOME/actions-runner\"; ",
    "exec ./run.sh </dev/null"
);

trait RunnerSession: Clone + Send + 'static {
    fn jit(&self) -> Result<String>;
    fn observe(&self, line: &str);
    fn cancelled(&self) -> bool;
}

impl RunnerSession for crate::worker::listener::Session {
    fn jit(&self) -> Result<String> {
        crate::worker::listener::Session::jit(self)
    }

    fn observe(&self, line: &str) {
        crate::worker::listener::Session::observe(self, line)
    }

    fn cancelled(&self) -> bool {
        crate::worker::listener::Session::cancelled(self)
    }
}

fn ensure_arm64_mac(is_arm64_mac: bool) -> Result<()> {
    ensure!(
        is_arm64_mac,
        "macOS Actions runner requires Apple Silicon macOS (arm64)"
    );
    Ok(())
}

fn valid_id(id: &str) -> bool {
    crate::util::valid_uuid(id) && uuid::Uuid::parse_str(id).is_ok_and(|u| u.to_string() == id)
}

fn runner_prefix(cfg: &Value) -> Result<String> {
    Ok(format!("hr-{}-", root_tag(cfg)?))
}

fn vm_name(cfg: &Value, id: &str) -> Result<String> {
    ensure!(valid_id(id), "Invalid assignment");
    let _ = binary(cfg)?;
    let name = format!("{}{id}", runner_prefix(cfg)?);
    let base = string(&cfg["tart"]["base"])?;
    ensure!(
        scheduler::worker::tart_recover_vm(true, base == name),
        "Runner VM name conflicts with Tart base"
    );
    Ok(name)
}

fn parse_tart_version(raw: &str) -> Option<[u32; 3]> {
    let head = raw.trim().split(['-', '+', ' ']).next()?;
    version(head)
}

fn vm_exists(cfg: &Value, name: &str) -> Result<bool> {
    Ok(call(cfg, &["list", "--source", "local", "--quiet"])?
        .lines()
        .any(|line| line.trim() == name))
}

fn prep_script() -> String {
    format!(
        concat!(
            "set -eu\n",
            "umask 077\n",
            "dir=\"$HOME/actions-runner\"\n",
            "rm -rf \"$dir\"\n",
            "mkdir -p \"$dir\"\n",
            "archive=\"$dir/actions-runner-osx-arm64-{version}.tar.gz\"\n",
            "/usr/bin/curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 ",
            "--retry 3 --connect-timeout 15 --max-time 300 -o \"$archive\" '{url}'\n",
            "actual=\"$(/usr/bin/shasum -a 256 \"$archive\" | /usr/bin/awk '{{print $1}}')\"\n",
            "if [ \"$actual\" != '{sha256}' ]; then\n",
            "  rm -f \"$archive\"\n",
            "  exit 1\n",
            "fi\n",
            "/usr/bin/tar -xzf \"$archive\" -C \"$dir\"\n",
            "rm -f \"$archive\"\n",
            "test -x \"$dir/run.sh\"\n",
            "/usr/bin/curl -sS --proto '=https' --proto-redir '=https' --tlsv1.2 ",
            "--max-time 10 --output /dev/null '{broker}'\n",
        ),
        version = RUNNER_VERSION,
        url = RUNNER_URL,
        sha256 = RUNNER_SHA256,
        broker = BROKER_URL,
    )
}

fn prepare_for_host(cfg: &Value, is_arm64_mac: bool) -> Result<()> {
    ensure_arm64_mac(is_arm64_mac)?;
    ensure!(
        !cfg["tart"].is_null(),
        "Configure a Tart base with hydra tart-setup first"
    );
    let _ = binary(cfg)?;
    let t = &cfg["tart"];
    let file = string(&t["binary"])?;
    let home = string(&t["home"])?;
    let base = string(&t["base"])?;
    ensure!(Path::new(file).is_file(), "Tart binary not found");
    ensure!(Path::new(home).is_dir(), "Tart home directory not found");
    let prefix = runner_prefix(cfg)?;
    ensure!(
        !base.starts_with(&prefix),
        "Tart base name conflicts with runner namespace"
    );
    ensure!(
        scheduler::worker::tart_admit(RUNNER_CPU, RUNNER_RAM_GIB, true, true),
        "Invalid guest resources"
    );
    let ver = call(cfg, &["--version"]).context("Incompatible or unusable Tart binary")?;
    ensure!(
        parse_tart_version(&ver).is_some_and(|v| v >= MIN_TART_VERSION),
        "Tart 2.0.0 or newer is required"
    );
    let caps = probe(cfg).context("Configured Tart macOS base is unavailable or not stopped")?;
    ensure!(
        caps["arch"] == "arm64",
        "macOS Actions runner requires an arm64 Tart base"
    );
    Ok(())
}

pub(crate) fn prepare(cfg: &Value) -> Result<()> {
    prepare_for_host(cfg, cfg!(all(target_os = "macos", target_arch = "aarch64")))
}

pub(crate) fn cleanup(cfg: &Value, id: &str) -> Result<()> {
    let name = vm_name(cfg, id)?;
    if !vm_exists(cfg, &name)? {
        return Ok(());
    }
    let _ = call(cfg, &["stop", &name, "--timeout", "5"]);
    if let Err(err) = call(cfg, &["delete", &name]) {
        if !vm_exists(cfg, &name)? {
            return Ok(());
        }
        return Err(err);
    }
    Ok(())
}

fn observe_stream<S: RunnerSession + 'static>(
    reader: impl Read + Send + 'static,
    session: S,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        crate::worker::listener::observe_output(reader, |line| session.observe(line))
    })
}

fn prepare_guest<S: RunnerSession>(
    cfg: &Value,
    name: &str,
    vm: &mut Option<Guest<'_>>,
    session: &S,
) -> Result<()> {
    let mut prep = Process(
        binary(cfg)?
            .args(["exec", "-i", name, "/bin/sh", "-es"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let script = prep_script();
    let mut stdin = prep.0.stdin.take().unwrap();
    let writer = thread::spawn(move || {
        let res = stdin
            .write_all(script.as_bytes())
            .and_then(|()| stdin.flush());
        drop(stdin);
        res
    });
    let started = Instant::now();
    loop {
        if session.cancelled() {
            drop(prep);
            let _ = writer.join();
            anyhow::bail!("Cancelled");
        }
        if let Some(status) = prep.0.try_wait()? {
            let _ = writer.join();
            ensure!(status.success(), "macOS Actions runner preparation failed");
            return Ok(());
        }
        if let Some(ref mut guest) = vm {
            if guest.vm.0.try_wait()?.is_some() {
                drop(prep);
                let _ = writer.join();
                anyhow::bail!("Guest VM exited during runner preparation");
            }
        }
        if started.elapsed() >= Duration::from_secs(PREP_TIMEOUT_SECS) {
            drop(prep);
            let _ = writer.join();
            anyhow::bail!("macOS Actions runner preparation timed out");
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn run_listener<S: RunnerSession>(
    cfg: &Value,
    name: &str,
    jit: String,
    vm: &mut Option<Guest<'_>>,
    session: &S,
) -> Result<i32> {
    ensure!(
        !jit.is_empty() && !jit.contains(['\r', '\n', '\0']),
        "Invalid JIT registration"
    );
    let mut listener = Process(
        binary(cfg)?
            .args([
                "exec",
                "-i",
                name,
                "/bin/sh",
                "-eu",
                "-c",
                RUNNER_EXEC_SCRIPT,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?,
    );
    let out = observe_stream(listener.0.stdout.take().unwrap(), session.clone());
    let err = observe_stream(listener.0.stderr.take().unwrap(), session.clone());
    let mut stdin = listener.0.stdin.take().unwrap();
    let writer = thread::spawn(move || {
        let mut payload = jit;
        payload.push('\n');
        let res = stdin
            .write_all(payload.as_bytes())
            .and_then(|()| stdin.flush());
        drop(stdin);
        res
    });
    loop {
        if session.cancelled() {
            drop(listener);
            let _ = writer.join();
            let _ = out.join();
            let _ = err.join();
            anyhow::bail!("Cancelled");
        }
        if let Some(status) = listener.0.try_wait()? {
            let _ = writer.join();
            let _ = out.join();
            let _ = err.join();
            return status.code().context("Guest runner disconnected");
        }
        if let Some(ref mut guest) = vm {
            if guest.vm.0.try_wait()?.is_some() {
                drop(listener);
                let _ = writer.join();
                let _ = out.join();
                let _ = err.join();
                anyhow::bail!("Guest VM exited unexpectedly");
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn run_with<S: RunnerSession>(cfg: &Value, id: &str, session: &S) -> Result<i32> {
    let name = vm_name(cfg, id)?;
    ensure!(
        scheduler::worker::tart_admit(RUNNER_CPU, RUNNER_RAM_GIB, true, true),
        "Invalid guest resources"
    );
    ensure!(!session.cancelled(), "Cancelled");
    let caps = probe(cfg)?;
    ensure!(
        caps["arch"] == "arm64",
        "macOS Actions runner requires an arm64 Tart base"
    );
    ensure!(!session.cancelled(), "Cancelled");
    let base = string(&cfg["tart"]["base"])?;
    let mut vm = None;
    let outcome = (|| -> Result<i32> {
        call(cfg, &["clone", base, &name])?;
        ensure!(!session.cancelled(), "Cancelled");
        call(
            cfg,
            &[
                "set",
                &name,
                "--cpu",
                &RUNNER_CPU.to_string(),
                "--memory",
                &(RUNNER_RAM_GIB * 1024).to_string(),
            ],
        )?;
        ensure!(!session.cancelled(), "Cancelled");
        vm = Some(start_networked_guest(cfg, &name, || session.cancelled())?);
        prepare_guest(cfg, &name, &mut vm, session)?;
        ensure!(!session.cancelled(), "Cancelled");
        let jit = session.jit()?;
        ensure!(!session.cancelled(), "Cancelled");
        run_listener(cfg, &name, jit, &mut vm, session)
    })();
    drop(vm);
    if let Err(err) = cleanup(cfg, id) {
        eprintln!("Could not remove macOS runner VM {name}: {err:#}");
    }
    outcome
}

pub(crate) fn run(
    cfg: &Value,
    id: &str,
    session: &crate::worker::listener::Session,
) -> Result<i32> {
    ensure_arm64_mac(cfg!(all(target_os = "macos", target_arch = "aarch64")))?;
    run_with(cfg, id, session)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[derive(Clone)]
    struct MockSession {
        jit_value: Arc<Mutex<Result<String, String>>>,
        jit_calls: Arc<AtomicUsize>,
        observed: Arc<Mutex<Vec<String>>>,
        cancelled: Arc<AtomicBool>,
        on_jit: Option<Arc<dyn Fn() + Send + Sync>>,
    }

    impl MockSession {
        fn new(jit: &str) -> Self {
            Self {
                jit_value: Arc::new(Mutex::new(Ok(jit.to_owned()))),
                jit_calls: Arc::new(AtomicUsize::new(0)),
                observed: Arc::new(Mutex::new(Vec::new())),
                cancelled: Arc::new(AtomicBool::new(false)),
                on_jit: None,
            }
        }

        fn cancel(&self) {
            self.cancelled.store(true, Ordering::Release);
        }

        fn jit_calls(&self) -> usize {
            self.jit_calls.load(Ordering::Acquire)
        }

        fn lines(&self) -> Vec<String> {
            self.observed.lock().unwrap().clone()
        }
    }

    impl RunnerSession for MockSession {
        fn jit(&self) -> Result<String> {
            self.jit_calls.fetch_add(1, Ordering::AcqRel);
            if let Some(cb) = &self.on_jit {
                cb();
            }
            ensure!(!self.cancelled(), "Cancelled");
            self.jit_value
                .lock()
                .unwrap()
                .clone()
                .map_err(|msg| anyhow::anyhow!(msg))
        }

        fn observe(&self, line: &str) {
            self.observed.lock().unwrap().push(line.to_owned());
        }

        fn cancelled(&self) -> bool {
            self.cancelled.load(Ordering::Acquire)
        }
    }

    fn write_mock_tart(dir: &Path) -> std::path::PathBuf {
        let bin = dir.join("tart");
        crate::test_script::write_executable(
            &bin,
            r#"#!/bin/sh
set -eu
test "$TART_NO_TELEMETRY" = 1
test "$TART_NO_AUTO_PRUNE" = 1
echo "$@" >> "$TART_HOME/calls"
vms="$TART_HOME/vms"
mkdir -p "$vms"
case "$1" in
  --version)
    if [ -f "$TART_HOME/version" ]; then
      cat "$TART_HOME/version"
    else
      echo "2.43.0"
    fi
    ;;
  get)
    if [ -f "$TART_HOME/get_json" ]; then
      cat "$TART_HOME/get_json"
    else
      echo '{"OS":"darwin","State":"stopped"}'
    fi
    ;;
  list)
    if [ -f "$TART_HOME/fail_list" ]; then
      exit 1
    fi
    ls -1 "$vms" 2>/dev/null || true
    ;;
  clone)
    touch "$vms/$3"
    ;;
  set)
    ;;
  run)
    touch "$TART_HOME/running-$2"
    trap 'rm -f "$TART_HOME/running-$2"; exit 0' TERM INT
    sleep 30 &
    wait
    ;;
  stop)
    rm -f "$TART_HOME/running-$2"
    ;;
  delete)
    if [ -f "$TART_HOME/fail_delete_once" ]; then
      rm -f "$TART_HOME/fail_delete_once"
      exit 1
    fi
    if [ -f "$TART_HOME/fail_delete_after_vanish" ]; then
      rm -f "$TART_HOME/fail_delete_after_vanish"
      rm -f "$vms/$2"
      exit 1
    fi
    test -f "$vms/$2"
    rm -f "$vms/$2"
    ;;
  exec)
    if [ "$2" = "-i" ]; then
      vm="$3"
      test -f "$TART_HOME/running-$vm"
      if [ "${4:-}" = "/bin/sh" ] && [ "${5:-}" = "-es" ]; then
        cat > "$TART_HOME/prep.sh"
        touch "$TART_HOME/prep_started"
        if [ -f "$TART_HOME/hang_prep" ]; then
          exec sleep 30
        fi
        if [ -f "$TART_HOME/fail_prep" ]; then
          exit 1
        fi
        touch "$TART_HOME/prep_done"
      else
        cat > "$TART_HOME/listen_stdin"
        if [ -f "$TART_HOME/hang_listen" ]; then
          echo "2026-12-31 00:00:00Z: Listening for Jobs"
          exec sleep 30
        fi
        echo "2026-12-31 00:00:00Z: Listening for Jobs"
        echo "2026-12-31 00:00:01Z: Running job: build" >&2
        echo "2026-12-31 00:00:02Z: Job build completed with result: Succeeded"
        if [ -f "$TART_HOME/listen_exit" ]; then
          exit "$(cat "$TART_HOME/listen_exit")"
        fi
      fi
    else
      test -f "$TART_HOME/running-$2"
    fi
    ;;
  *)
    exit 1
    ;;
esac
"#,
        )
        .unwrap();
        bin
    }

    #[test]
    fn prepare_checks_platform_config_compatibility_and_base() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let bin = write_mock_tart(dir);
        let cfg = json!({
            "root": dir,
            "tart": {"binary": bin, "base": "hb-base", "home": dir}
        });

        assert!(prepare_for_host(&cfg, false)
            .unwrap_err()
            .to_string()
            .contains("Apple Silicon"));
        prepare_for_host(&cfg, true).unwrap();

        fs::write(dir.join("version"), "2.43.0-dev\n").unwrap();
        prepare_for_host(&cfg, true).unwrap();

        fs::write(dir.join("version"), "1.9.0\n").unwrap();
        assert!(prepare_for_host(&cfg, true).is_err());
        fs::write(dir.join("version"), "not-a-version\n").unwrap();
        assert!(prepare_for_host(&cfg, true).is_err());
        fs::remove_file(dir.join("version")).unwrap();

        fs::write(dir.join("get_json"), r#"{"OS":"linux","State":"stopped"}"#).unwrap();
        assert!(prepare_for_host(&cfg, true).is_err());

        fs::write(dir.join("get_json"), r#"{"OS":"darwin","State":"running"}"#).unwrap();
        assert!(prepare_for_host(&cfg, true).is_err());
        fs::remove_file(dir.join("get_json")).unwrap();

        assert!(prepare_for_host(&json!({"root": dir}), true).is_err());

        let mut bad_base = cfg.clone();
        bad_base["tart"]["base"] = json!(format!("{}collision", runner_prefix(&cfg).unwrap()));
        assert!(prepare_for_host(&bad_base, true).is_err());

        let mut missing_bin = cfg.clone();
        missing_bin["tart"]["binary"] = json!(dir.join("missing-tart"));
        assert!(prepare_for_host(&missing_bin, true).is_err());

        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        prepare(&cfg).unwrap();
    }

    #[test]
    fn owned_namespace_is_validated_and_separate_from_ordinary_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let other_root = dir.join("other-worker");
        fs::create_dir_all(&other_root).unwrap();
        let bin = write_mock_tart(dir);
        let cfg = json!({
            "root": dir,
            "tart": {"binary": bin, "base": "hb-base", "home": dir}
        });
        let other_cfg = json!({
            "root": other_root,
            "tart": {"binary": bin, "base": "hb-base", "home": dir}
        });

        let id = uuid::Uuid::new_v4().to_string();
        let owned = vm_name(&cfg, &id).unwrap();
        let other_owned = vm_name(&other_cfg, &id).unwrap();
        assert_ne!(owned, other_owned);
        assert!(owned.starts_with(&runner_prefix(&cfg).unwrap()));
        assert!(!owned.starts_with(&prefix(&cfg).unwrap()));

        for bad in [
            "",
            "not-a-uuid",
            &id.to_uppercase(),
            &format!("../{id}"),
            "--all",
            "00000000-0000-0000-0000-00000000000g",
            "------------------------------------",
        ] {
            assert!(vm_name(&cfg, bad).is_err(), "expected invalid id: {bad}");
            assert!(cleanup(&cfg, bad).is_err(), "cleanup must reject: {bad}");
        }

        let mut base_collision = cfg.clone();
        base_collision["tart"]["base"] = json!(owned.clone());
        assert!(vm_name(&base_collision, &id).is_err());

        let vms = dir.join("vms");
        fs::create_dir_all(&vms).unwrap();
        let job_vm = format!("{}abcdef012345", prefix(&cfg).unwrap());
        fs::write(vms.join("hb-base"), "").unwrap();
        fs::write(vms.join(&job_vm), "").unwrap();
        fs::write(vms.join(&owned), "").unwrap();
        fs::write(vms.join(&other_owned), "").unwrap();
        fs::write(vms.join("unrelated"), "").unwrap();

        // Ordinary Tart recovery sweeps only hj-<root>-<12hex>, never hr-<root>-<uuid>.
        super::recover(&cfg).unwrap();
        assert!(!vms.join(&job_vm).exists());
        assert!(vms.join(&owned).exists());
        assert!(vms.join(&other_owned).exists());
        assert!(vms.join("hb-base").exists());
        assert!(vms.join("unrelated").exists());

        // Runner cleanup removes only its exact owned hr-<root>-<uuid> VM.
        cleanup(&cfg, &id).unwrap();
        assert!(!vms.join(&owned).exists());
        assert!(vms.join(&other_owned).exists());
        assert!(vms.join("hb-base").exists());
        assert!(vms.join("unrelated").exists());
    }

    #[test]
    fn cleanup_is_idempotent_absent_and_retryable_after_crash() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let bin = write_mock_tart(dir);
        let cfg = json!({
            "root": dir,
            "tart": {"binary": bin, "base": "hb-base", "home": dir}
        });
        let id = uuid::Uuid::new_v4().to_string();
        let owned = vm_name(&cfg, &id).unwrap();

        // Absent VM succeeds without stop or delete.
        cleanup(&cfg, &id).unwrap();
        let calls = fs::read_to_string(dir.join("calls")).unwrap();
        assert!(!calls.contains("stop "));
        assert!(!calls.contains("delete "));

        // Crash leftover VM: transient delete failure returns Err so caller retries.
        let vms = dir.join("vms");
        fs::create_dir_all(&vms).unwrap();
        fs::write(vms.join(&owned), "").unwrap();
        fs::write(dir.join(format!("running-{owned}")), "").unwrap();
        fs::write(dir.join("fail_delete_once"), "").unwrap();
        assert!(cleanup(&cfg, &id).is_err());
        assert!(vms.join(&owned).exists());

        // Retry succeeds and leaves VM absent.
        cleanup(&cfg, &id).unwrap();
        assert!(!vms.join(&owned).exists());
        assert!(!dir.join(format!("running-{owned}")).exists());

        // Idempotent repeat cleanup after removal.
        cleanup(&cfg, &id).unwrap();

        // Concurrent removal during delete still succeeds once absence is confirmed.
        fs::write(vms.join(&owned), "").unwrap();
        fs::write(dir.join("fail_delete_after_vanish"), "").unwrap();
        cleanup(&cfg, &id).unwrap();

        // Listing failure fails closed so caller retries.
        fs::write(dir.join("fail_list"), "").unwrap();
        assert!(cleanup(&cfg, &id).is_err());
    }

    #[test]
    fn run_provisions_networked_guest_verifies_runner_and_pipes_jit_over_stdin() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let bin = write_mock_tart(dir);
        let cfg = json!({
            "root": dir,
            "tart": {"binary": bin, "base": "hb-base", "home": dir}
        });
        let id = uuid::Uuid::new_v4().to_string();
        let owned = vm_name(&cfg, &id).unwrap();
        let secret = "SUPER_SECRET_JIT_TOKEN_DO_NOT_LOG";
        let prep_done_path = dir.join("prep_done");
        let mut session = MockSession::new(secret);
        session.on_jit = Some(Arc::new(move || {
            assert!(
                prep_done_path.exists(),
                "session.jit() must be called only after guest prep completes"
            );
        }));

        let code = run_with(&cfg, &id, &session).unwrap();
        assert_eq!(code, 0);
        assert_eq!(session.jit_calls(), 1);

        let lines = session.lines();
        assert!(lines.iter().any(|l| l.contains("Listening for Jobs")));
        assert!(lines.iter().any(|l| l.contains("Running job: build")));
        assert!(lines
            .iter()
            .any(|l| l.contains("completed with result: Succeeded")));

        let calls = fs::read_to_string(dir.join("calls")).unwrap();
        assert!(calls.contains(&format!("clone hb-base {owned}")));
        assert!(calls.contains(&format!("set {owned} --cpu 2 --memory 4096")));
        assert!(calls.contains(&format!(
            "run {owned} --no-graphics --no-clipboard --no-audio --no-usb-accessories"
        )));
        assert!(!calls.contains("--net-fd"));
        assert!(!calls.contains("--net-bridged"));
        assert!(!calls.contains("--dir="));
        assert!(calls.contains(&format!("exec -i {owned} /bin/sh -es")));
        assert!(calls.contains(&format!("exec -i {owned} /bin/sh -eu -c")));
        assert!(!calls.contains(secret));

        let prep = fs::read_to_string(dir.join("prep.sh")).unwrap();
        assert!(prep.contains(RUNNER_URL));
        assert!(prep.contains(RUNNER_SHA256));
        assert!(prep.contains(BROKER_URL));
        let sha_pos = prep.find(RUNNER_SHA256).unwrap();
        let tar_pos = prep.find("/usr/bin/tar -xzf").unwrap();
        assert!(sha_pos < tar_pos, "must verify sha256 before extracting");
        assert!(!prep.contains(secret));

        let listen_stdin = fs::read_to_string(dir.join("listen_stdin")).unwrap();
        assert_eq!(listen_stdin, format!("{secret}\n"));
        assert!(!dir.join("vms").join(&owned).exists());

        // Prep script itself must be valid POSIX sh syntax.
        let mut sh = Command::new("/bin/sh")
            .args(["-n"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        sh.stdin.take().unwrap().write_all(prep.as_bytes()).unwrap();
        assert!(sh.wait().unwrap().success());

        // Non-zero runner exit code propagates while still deleting the VM.
        fs::write(dir.join("listen_exit"), "42").unwrap();
        let id2 = uuid::Uuid::new_v4().to_string();
        let owned2 = vm_name(&cfg, &id2).unwrap();
        let session2 = MockSession::new("SECOND_JIT_SECRET");
        assert_eq!(run_with(&cfg, &id2, &session2).unwrap(), 42);
        assert_eq!(session2.jit_calls(), 1);
        assert!(!dir.join("vms").join(&owned2).exists());
    }

    #[test]
    fn prep_failure_never_requests_jit_and_cleans_up_vm() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let bin = write_mock_tart(dir);
        let cfg = json!({
            "root": dir,
            "tart": {"binary": bin, "base": "hb-base", "home": dir}
        });
        let id = uuid::Uuid::new_v4().to_string();
        let owned = vm_name(&cfg, &id).unwrap();
        fs::write(dir.join("fail_prep"), "").unwrap();

        let session = MockSession::new("UNUSED_JIT");
        assert!(run_with(&cfg, &id, &session).is_err());
        assert_eq!(session.jit_calls(), 0);
        assert!(!dir.join("vms").join(&owned).exists());
    }

    #[test]
    fn cancel_during_prep_and_listen_stops_and_deletes_vm() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let bin = write_mock_tart(dir);
        let cfg = json!({
            "root": dir,
            "tart": {"binary": bin, "base": "hb-base", "home": dir}
        });

        // 1) Cancel during prep -> no JIT call, VM cleaned up.
        let id1 = uuid::Uuid::new_v4().to_string();
        let owned1 = vm_name(&cfg, &id1).unwrap();
        fs::write(dir.join("hang_prep"), "").unwrap();
        let session1 = MockSession::new("NEVER_USED");
        thread::scope(|scope| {
            let task = scope.spawn(|| run_with(&cfg, &id1, &session1));
            let started = Instant::now();
            while !dir.join("prep_started").exists() {
                assert!(!task.is_finished() && started.elapsed() < Duration::from_secs(10));
                thread::sleep(Duration::from_millis(20));
            }
            session1.cancel();
            assert_eq!(task.join().unwrap().unwrap_err().to_string(), "Cancelled");
        });
        assert_eq!(session1.jit_calls(), 0);
        assert!(!dir.join("vms").join(&owned1).exists());
        fs::remove_file(dir.join("hang_prep")).unwrap();

        // 2) Cancel while listening -> JIT called once, listener stopped, VM deleted.
        let id2 = uuid::Uuid::new_v4().to_string();
        let owned2 = vm_name(&cfg, &id2).unwrap();
        fs::write(dir.join("hang_listen"), "").unwrap();
        let session2 = MockSession::new("CANCEL_LISTEN_JIT");
        thread::scope(|scope| {
            let task = scope.spawn(|| run_with(&cfg, &id2, &session2));
            let started = Instant::now();
            while !session2
                .lines()
                .iter()
                .any(|l| l.contains("Listening for Jobs"))
            {
                assert!(!task.is_finished() && started.elapsed() < Duration::from_secs(10));
                thread::sleep(Duration::from_millis(20));
            }
            session2.cancel();
            assert_eq!(task.join().unwrap().unwrap_err().to_string(), "Cancelled");
        });
        assert_eq!(session2.jit_calls(), 1);
        assert!(!dir.join("vms").join(&owned2).exists());
        let calls = fs::read_to_string(dir.join("calls")).unwrap();
        assert!(!calls.contains("CANCEL_LISTEN_JIT"));
        assert!(calls.contains(&format!("stop {owned2} --timeout 5")));
        assert!(calls.contains(&format!("delete {owned2}")));
    }

    #[test]
    fn observe_stream_handles_crlf_eof_and_bounds_oversized_lines() {
        let session = MockSession::new("unused");
        let huge = format!(
            "Listening for Jobs {}\nRunning job: x\r\ntrailing",
            "a".repeat(MAX_OBSERVE_LINE * 2)
        );
        observe_stream(std::io::Cursor::new(huge.into_bytes()), session.clone())
            .join()
            .unwrap();
        let lines = session.lines();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("Listening for Jobs "));
        assert_eq!(lines[0].len(), MAX_OBSERVE_LINE);
        assert_eq!(lines[1], "Running job: x");
        assert_eq!(lines[2], "trailing");
    }

    #[test]
    fn listener_script_reads_jit_from_stdin_without_argv_exposure_and_rejects_bad_jit() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let runner_dir = home.join("actions-runner");
        fs::create_dir_all(&runner_dir).unwrap();
        let capture = home.join("captured_env");
        crate::test_script::write_executable(
            runner_dir.join("run.sh"),
            &format!(
                "#!/bin/sh\nset -eu\nprintf '%s' \"$ACTIONS_RUNNER_INPUT_JITCONFIG\" > '{}'\necho 'Listening for Jobs'\n",
                capture.display()
            ),
        )
        .unwrap();

        let secret = "jit'with\"$special\\chars";
        let mut child = Command::new("/bin/sh")
            .args(["-eu", "-c", RUNNER_EXEC_SCRIPT])
            .env("HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{secret}\n").as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(fs::read_to_string(&capture).unwrap(), secret);
        assert!(String::from_utf8_lossy(&output.stdout).contains("Listening for Jobs"));

        // Invalid JIT values (empty or multiline) are rejected before spawning tart exec.
        let bin = write_mock_tart(home);
        let cfg = json!({
            "root": home,
            "tart": {"binary": bin, "base": "hb-base", "home": home}
        });
        let id = uuid::Uuid::new_v4().to_string();
        for bad in ["", "line1\nline2", "bad\rvalue", "nul\0byte"] {
            let session = MockSession::new(bad);
            let err = run_with(&cfg, &id, &session).unwrap_err().to_string();
            assert!(err.contains("Invalid JIT registration"));
            assert!(!err.contains(bad) || bad.is_empty());
        }
    }
}
