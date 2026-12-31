// Each assignment owns a disposable guest. Ordinary jobs have no host login or network bridge.
pub(crate) mod runner;
use super::*;
use crate::services::{mounts, stage_guest};
use sha2::{Digest, Sha256};

fn root_tag(cfg: &Value) -> Result<String> {
    let root = string(&cfg["root"])?;
    ensure!(!root.trim().is_empty(), "Missing worker root");
    Ok(hex::encode(Sha256::digest(root.as_bytes()))[..8].to_owned())
}
fn prefix(cfg: &Value) -> Result<String> {
    Ok(format!("hj-{}-", root_tag(cfg)?))
}
pub(crate) fn version(s: &str) -> Option<[u32; 3]> {
    let mut parts = [0; 3];
    for (i, v) in s.split('.').enumerate() {
        if !v.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *parts.get_mut(i)? = v.parse().ok()?;
    }
    Some(parts)
}
pub(crate) fn binary(cfg: &Value) -> Result<Command> {
    let t = &cfg["tart"];
    let (file, home, base) = (
        string(&t["binary"])?,
        string(&t["home"])?,
        string(&t["base"])?,
    );
    ensure!(
        Path::new(file).is_absolute()
            && Path::new(home).is_absolute()
            && matches(r"^[a-zA-Z0-9_][a-zA-Z0-9_.-]*$", base),
        "Invalid Tart configuration"
    );
    let mut cmd = Command::new(file);
    cmd.env("TART_HOME", home)
        .env("TART_NO_AUTO_PRUNE", "1")
        .env("TART_NO_TELEMETRY", "1");
    Ok(cmd)
}
pub(crate) fn call(cfg: &Value, args: &[&str]) -> Result<String> {
    let out = command(
        binary(cfg)?.args(args),
        None,
        if args.ends_with(&["/usr/bin/true"]) {
            5
        } else {
            30
        },
    )?;
    ensure!(out.status.success(), "Tart failed");
    Ok(String::from_utf8(out.stdout)?.trim().to_string())
}
pub(super) fn recover(cfg: &Value) -> Result<()> {
    if cfg["tart"].is_null() {
        return Ok(());
    }
    let owned = Regex::new(&format!("^{}[a-f0-9]{{12}}$", prefix(cfg)?))?;
    for name in call(cfg, &["list", "--source", "local", "--quiet"])?.lines() {
        if scheduler::worker::tart_recover_vm(owned.is_match(name), cfg["tart"]["base"] == name) {
            let _ = call(cfg, &["stop", name, "--timeout", "5"]);
            call(cfg, &["delete", name])?;
        }
    }
    Ok(())
}
pub(super) fn probe(cfg: &Value) -> Result<Value> {
    let t = &cfg["tart"];
    let info: Value = serde_json::from_str(&call(
        cfg,
        &["get", string(&t["base"])?, "--format", "json"],
    )?)?;
    ensure!(
        info["OS"] == "darwin" && info["State"] == "stopped",
        "macOS base unavailable"
    );
    let mut caps = json!({"arch":"arm64"});
    if t["xcode"].as_str().and_then(version).is_some() {
        caps["xcode"] = t["xcode"].clone()
    }
    Ok(caps)
}

#[cfg(unix)]
fn boot(mut cmd: Command) -> Result<Process> {
    use std::os::fd::AsRawFd;
    use std::os::unix::{net::UnixDatagram, process::CommandExt};
    let (vm, sink) = UnixDatagram::pair()?;
    let fd = vm.as_raw_fd();
    let other = sink.as_raw_fd();
    cmd.args(["--net-fd", &fd.to_string()]);
    // SAFETY: both descriptors are alive through spawn. fcntl is async-signal
    // safe and this only changes the child's private descriptor table.
    unsafe {
        cmd.pre_exec(move || {
            for socket in [fd, other] {
                if libc::fcntl(socket, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    Ok(Process(
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    ))
}
#[cfg(not(unix))]
fn boot(_: Command) -> Result<Process> {
    anyhow::bail!("macOS guest unavailable")
}

#[cfg(unix)]
fn boot_networked(mut cmd: Command) -> Result<Process> {
    Ok(Process(
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    ))
}
#[cfg(not(unix))]
fn boot_networked(_: Command) -> Result<Process> {
    anyhow::bail!("macOS guest unavailable")
}

fn share(label: &str, path: &Path, readonly: bool) -> Result<String> {
    ensure!(path.is_absolute() && path.is_dir(), "Invalid VM volume");
    let dir = path.canonicalize()?;
    let s = dir.to_str().context("Invalid VM volume")?;
    ensure!(!s.contains([':', '\r', '\n']), "Invalid VM volume");
    Ok(format!(
        "--dir={label}:{s}{}",
        if readonly { ":ro" } else { "" }
    ))
}

fn elapsed(report: &Shared, key: &str, start: Instant) {
    let mut r = report.lock().unwrap();
    r["telemetry"][key] = json!(start.elapsed().as_millis());
    r["telemetry"]["sampledAt"] = json!(crate::util::now_ms());
}
fn stream(
    reader: impl Read + Send + 'static,
    report: Shared,
    started: Option<Arc<AtomicBool>>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = crate::worker::guest_output(reader, started.as_deref());
        let mut buf = [0; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            let mut r = report.lock().unwrap();
            let mut text = r["log"].as_str().unwrap_or("").to_owned();
            text.push_str(&String::from_utf8_lossy(&buf[..n]));
            if let Some((i, _)) = text.char_indices().rev().nth(11999) {
                text.drain(..i);
            }
            r["log"] = json!(text)
        }
    })
}
fn execute(
    cfg: &Value,
    name: &str,
    script: String,
    report: &Shared,
    cancel: &Cancel,
) -> Result<i32> {
    let mut guest = Process(
        binary(cfg)?
            .args(["exec", "-i", name, "/bin/sh", "-es"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?,
    );
    let started = Arc::new(AtomicBool::new(false));
    let out = stream(
        guest.0.stdout.take().unwrap(),
        report.clone(),
        Some(started.clone()),
    );
    let err = stream(guest.0.stderr.take().unwrap(), report.clone(), None);
    let mut stdin = guest.0.stdin.take().unwrap();
    thread::spawn(move || {
        let _ = writeln!(stdin, "{script}");
    });
    loop {
        let status = guest.0.try_wait();
        let cancelled = stopped(cancel);
        crate::worker::set_running(
            &mut report.lock().unwrap(),
            !cancelled && matches!(status, Ok(None)) && started.load(Ordering::Acquire),
        );
        ensure!(!cancelled, "Cancelled");
        if let Some(status) = status? {
            let _ = out.join();
            let _ = err.join();
            return status.code().context("Guest disconnected");
        }
        thread::sleep(Duration::from_millis(100))
    }
}
// Setup and jobs boot with the same network isolation. Stop even when
// readiness, execution, or cancellation returns an error.
struct Guest<'a> {
    cfg: &'a Value,
    name: &'a str,
    vm: Process,
}
impl Drop for Guest<'_> {
    fn drop(&mut self) {
        let _ = call(self.cfg, &["stop", self.name, "--timeout", "5"]);
    }
}

fn vm_command(cfg: &Value, name: &str, shares: &[String]) -> Result<Command> {
    let mut cmd = binary(cfg)?;
    cmd.args([
        "run",
        name,
        "--no-graphics",
        "--no-clipboard",
        "--no-audio",
        "--no-usb-accessories",
    ])
    .args(shares);
    Ok(cmd)
}

fn wait_guest<'a>(
    cfg: &'a Value,
    name: &'a str,
    vm: Process,
    mut cancelled: impl FnMut() -> bool,
) -> Result<Guest<'a>> {
    let mut guest = Guest { cfg, name, vm };
    let started = Instant::now();
    loop {
        let is_cancelled = cancelled();
        let elapsed_s = started.elapsed().as_secs().min(u32::MAX as u64) as u32;
        let vm_alive = !is_cancelled && guest.vm.0.try_wait()?.is_none();
        let ready = !is_cancelled
            && vm_alive
            && elapsed_s < 150
            && call(cfg, &["exec", name, "/usr/bin/true"]).is_ok();
        match scheduler::worker::tart_boot_step(is_cancelled, elapsed_s, vm_alive, ready) {
            scheduler::worker::BootStep::Ready => return Ok(guest),
            scheduler::worker::BootStep::Wait => {
                for _ in 0..10 {
                    if cancelled() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
            scheduler::worker::BootStep::Cancel => anyhow::bail!("Cancelled"),
            scheduler::worker::BootStep::Exited | scheduler::worker::BootStep::Timeout => {
                anyhow::bail!("Guest boot failed")
            }
        }
    }
}

fn start_guest<'a>(
    cfg: &'a Value,
    name: &'a str,
    shares: Vec<String>,
    cancel: &Cancel,
) -> Result<Guest<'a>> {
    let vm = boot(vm_command(cfg, name, &shares)?)?;
    wait_guest(cfg, name, vm, || stopped(cancel))
}

fn start_networked_guest<'a>(
    cfg: &'a Value,
    name: &'a str,
    cancelled: impl FnMut() -> bool,
) -> Result<Guest<'a>> {
    let vm = boot_networked(vm_command(cfg, name, &[])?)?;
    wait_guest(cfg, name, vm, cancelled)
}

pub(crate) fn install(cfg: &Value, stage: &Path, script: String) -> Result<()> {
    let base = string(&cfg["tart"]["base"])?;
    call(cfg, &["set", base, "--disk-size", "96"])?;
    let report = Shared::default();
    let cancel = Cancel::default();
    let _guest = start_guest(cfg, base, vec![share("tools", stage, true)?], &cancel)?;
    let status = execute(cfg, base, script, &report, &cancel);
    print_log(&report);
    ensure!(status? == 0, "Guest setup failed");
    Ok(())
}

fn print_log(report: &Shared) {
    eprint!(
        "{}",
        report.lock().unwrap()["log"].as_str().unwrap_or_default()
    )
}

pub(crate) fn smoke(cfg: &Value, marker: &Path, command: String) -> Result<()> {
    let mut job = json!({"cpu":2, "ram":4, "command":command});
    if let Some(xcode) = cfg["tart"]["xcode"].as_str() {
        job["requires"] = json!({"xcode":xcode});
    }
    let report = Shared::default();
    let status = run(cfg, &job, marker, &report, &Cancel::default());
    print_log(&report);
    ensure!(status? == 0, "Guest smoke test failed");
    Ok(())
}

pub(super) fn run(
    cfg: &Value,
    job: &Value,
    marker: &Path,
    report: &Shared,
    cancel: &Cancel,
) -> Result<i32> {
    let cpu = job["cpu"].as_u64().context("Missing CPU")?;
    let ram = job["ram"].as_u64().context("Missing RAM")?;
    let services_empty =
        job["services"].is_null() || job["services"].as_object().is_some_and(|s| s.is_empty());
    ensure!(
        scheduler::worker::tart_admit(cpu, ram, services_empty, true),
        "Invalid guest resources"
    );
    let required = job["requires"]
        .get("xcode")
        .map(|v| version(string(v)?).context("Invalid Xcode version"))
        .transpose()?;
    let caps = probe(cfg)?;
    let xcode_ok = caps["xcode"].as_str().and_then(version) >= required;
    ensure!(
        scheduler::worker::tart_admit(cpu, ram, services_empty, xcode_ok),
        "Xcode unavailable"
    );
    let mut shares = vec![];
    let mut script = vec![
        "export PATH=\"/opt/hydra/rust/bin:$PATH\"".to_owned(),
        "cd \"$(mktemp -d)\"".to_owned(),
    ];
    for (i, spec) in mounts(cfg, &job["volumes"], true)?.iter().enumerate() {
        let fields: Vec<_> = spec.split(':').collect();
        let [label, target, mode] = fields.as_slice() else {
            anyhow::bail!("Invalid volume")
        };
        shares.push(share(
            &format!("v{i}"),
            Path::new(string(&cfg["volumes"][*label])?),
            *mode == "ro",
        )?);
        script.push(format!(
            "test ! -e '{target}'\nsudo -n ln -s '/Volumes/My Shared Files/v{i}' '{target}'"
        ));
    }
    let mut source = None;
    if job["checkout"] == true {
        let start = Instant::now();
        let staged = stage_guest(cfg, job)?;
        elapsed(report, "stagingMs", start);
        ensure!(
            staged.path().join("source.tar").is_file(),
            "Missing archive"
        );
        shares.push(share("source", staged.path(), true)?);
        script.push("tar -xf '/Volumes/My Shared Files/source/source.tar'".into());
        source = Some(staged);
    }
    let escaped = string(&job["command"])?.replace('\'', "'\\''");
    script.push(format!(
        r#"exec /bin/sh -ec 'printf "\000"
{escaped}' </dev/null"#
    ));
    ensure!(!stopped(cancel), "Cancelled");
    fs::File::create_new(marker)?.write_all(b"assigned")?;
    let name = format!("{}{}", prefix(cfg)?, hex::encode(rand::random::<[u8; 6]>()));
    let create = Instant::now();
    call(cfg, &["clone", string(&cfg["tart"]["base"])?, &name])?;
    let mut vm = None;
    let outcome = (|| {
        call(
            cfg,
            &[
                "set",
                &name,
                "--cpu",
                &cpu.to_string(),
                "--memory",
                &(ram * 1024).to_string(),
            ],
        )?;
        report.lock().unwrap()["log"] = json!("Booting disposable macOS guest\n");
        vm = Some(start_guest(cfg, &name, shares, cancel)?);
        if let Some(min) = required {
            let actual = call(cfg, &["exec", &name, "/usr/bin/xcodebuild", "-version"])?;
            ensure!(
                actual
                    .lines()
                    .find_map(|s| s.strip_prefix("Xcode ").and_then(version))
                    >= Some(min),
                "Xcode changed"
            )
        }
        ensure!(!stopped(cancel), "Cancelled");
        elapsed(report, "createMs", create);
        let start = Instant::now();
        let status = execute(cfg, &name, script.join("\n"), report, cancel);
        elapsed(report, "executionMs", start);
        status
    })();
    let cleanup = Instant::now();
    drop(vm);
    drop(source);
    if let Err(e) = call(cfg, &["delete", &name]) {
        // The next worker start removes it. The job's own result stands.
        eprintln!("Could not delete {name}: {e:#}");
    }
    elapsed(report, "cleanupMs", cleanup);
    outcome
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn offline_guest_and_owned_clone_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let bin = dir.join("tart");
        crate::test_script::write_executable(
            &bin,
            r#"#!/bin/sh
set -eu
echo "$@" >> "$TART_HOME/calls"
case "$1" in
  get) echo '{"OS":"darwin","State":"stopped"}';;
  run) touch "$TART_HOME/ready"; exec sleep 20;;
  exec)
    test -f "$TART_HOME/ready"
    if [ "$2" = "-i" ]; then
      cat > "$TART_HOME/script"
      launch=$(sed -n '/^exec \/bin\/sh -ec/,$p' "$TART_HOME/script")
      if test -f "$TART_HOME/hang"; then exec /bin/sh -c "$launch"; fi
      /bin/sh -c "$launch"
      echo guest-output
      exit 17
    fi;;
  list) cat "$TART_HOME/list";;
esac
"#,
        )
        .unwrap();
        let cfg = json!({"root":dir,"tart":{"binary":bin,"base":"template","home":dir,"xcode":"26.6"},"volumes":{"cache":dir}});
        let mut job = json!({"cpu":2,"ram":4,"command":"echo \"don't\"","volumes":["cache:/Volumes/cache:ro"],"requires":{"xcode":"26.10"}});
        let result = Shared::default();
        let marker = dir.join("marker");
        assert!(run(&cfg, &job, &marker, &result, &Cancel::default()).is_err());
        assert!(!marker.exists());
        job["requires"] = json!({});
        for (key, value) in [
            ("cpu", json!(1)),
            ("ram", json!(3)),
            ("cpu", json!(2.5)),
            ("services", json!({"db":{}})),
            ("volumes", json!(["cache:/Volumes/cache:rw"])),
            ("volumes", json!(["private:/Volumes/cache:ro"])),
            ("volumes", json!(["cache:/Volumes/../etc:ro"])),
            ("volumes", json!(["cache:/Volumes/x;exec:rw"])),
            ("volumes", json!(["cache:/Volumes/db:invalid"])),
        ] {
            let mut invalid = job.clone();
            invalid[key] = value;
            assert!(run(&cfg, &invalid, &marker, &result, &Cancel::default()).is_err());
        }
        assert!(!marker.exists());
        assert!(!fs::read_to_string(dir.join("calls"))
            .unwrap()
            .contains("clone "));
        assert_eq!(
            run(&cfg, &job, &marker, &result, &Cancel::default()).unwrap(),
            17
        );
        assert!(result.lock().unwrap()["log"]
            .as_str()
            .unwrap()
            .contains("guest-output"));
        assert!(result.lock().unwrap().get("running").is_none());
        assert!(!result.lock().unwrap()["log"]
            .as_str()
            .unwrap()
            .contains('\0'));
        let calls = fs::read_to_string(dir.join("calls")).unwrap();
        let name = calls
            .lines()
            .find_map(|s| s.strip_prefix("clone template "))
            .unwrap();
        assert!(calls.contains(&format!("set {name} --cpu 2 --memory 4096")));
        assert!(calls.contains("--net-fd "));
        assert!(calls.ends_with(&format!("delete {name}\n")));
        assert!(!calls.contains("echo"));
        let script = fs::read_to_string(dir.join("script")).unwrap();
        assert!(script.contains("don'\\''t"));
        assert!(script.contains("/Volumes/cache"));
        fs::write(dir.join("list"), format!("template\nunrelated\n{name}\n")).unwrap();
        recover(&cfg).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("calls"))
                .unwrap()
                .lines()
                .filter(|s| s.starts_with("delete "))
                .count(),
            2
        );
        assert!(run(&cfg, &job, &marker, &result, &Cancel::default()).is_err());
        // Cancel after the guest has begun executing a command, then check the
        // assignment was stopped and deleted, even though the command hung.
        fs::write(dir.join("hang"), "").unwrap();
        job["command"] = json!("exec sleep 20");
        let cancel = Cancel::default();
        let report = Shared::default();
        thread::scope(|scope| {
            let task = scope.spawn(|| run(&cfg, &job, &dir.join("cancel"), &report, &cancel));
            let started = Instant::now();
            while report.lock().unwrap()["running"] != true {
                assert!(!task.is_finished() && started.elapsed() < Duration::from_secs(10));
                thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, Ordering::Release);
            assert_eq!(task.join().unwrap().unwrap_err().to_string(), "Cancelled");
            assert!(report.lock().unwrap().get("running").is_none());
        });
        let calls = fs::read_to_string(dir.join("calls")).unwrap();
        let clone = calls
            .lines()
            .rev()
            .find_map(|s| s.strip_prefix("clone template "))
            .unwrap();
        assert!(calls.ends_with(&format!("stop {clone} --timeout 5\ndelete {clone}\n")));
    }
}
