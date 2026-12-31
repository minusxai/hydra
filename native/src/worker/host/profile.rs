// A marker prevents replay. After a crash a replacement worker also waits
// for evidence that the old command has stopped before releasing capacity.
use super::*;

pub(super) fn wait(marker: &Path, report: &Shared) {
    report.lock().unwrap()["log"] = json!("Waiting for the previous profile to stop");
    loop {
        match fs::File::options().read(true).write(true).open(marker) {
            Ok(file) if file.lock().is_ok() => {
                #[cfg(unix)]
                if !group_stopped(file) {
                    thread::sleep(Duration::from_millis(250));
                    continue;
                }
                return;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            _ => thread::sleep(Duration::from_secs(1)),
        }
    }
}

#[cfg(unix)]
fn group_stopped(mut marker: fs::File) -> bool {
    let mut record = Vec::new();
    if marker.read_to_end(&mut record).is_err() {
        return false;
    }
    if record == ASSIGNED {
        return true; // The child did not reach exec.
    }
    let Some(id) = record
        .strip_prefix(ASSIGNED)
        .and_then(|id| id.try_into().ok())
    else {
        return false;
    };
    let group = i32::from_le_bytes(id);
    // SAFETY: Signal zero probes existence without signalling any process.
    // Permission errors or a reused group may delay release, never kill work.
    group > 1
        && unsafe { libc::killpg(group, 0) } == -1
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(unix)]
pub(super) fn launch(marker: &Path, args: &[&str], cwd: Option<&str>) -> Result<Child> {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    let mut cmd = program(args)?;
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    // The lock covers the gap between fork and exec. The command can close
    // inherited descriptors without hiding its process group from recovery.
    let file = fs::File::options().append(true).open(marker)?;
    file.try_lock()?;
    cmd.process_group(0);
    // SAFETY: getpid and write are async-signal-safe. The four-byte buffer
    // lives on the stack and the descriptor belongs to this locked marker.
    unsafe {
        cmd.pre_exec(move || {
            let id = libc::getpid().to_le_bytes();
            if libc::write(file.as_raw_fd(), id.as_ptr().cast(), id.len()) != id.len() as isize {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?)
}

#[cfg(windows)]
pub(super) fn launch(marker: &Path, args: &[&str], cwd: Option<&str>) -> Result<Child> {
    let mut cmd = Command::new(std::env::current_exe()?);
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    hide(&mut cmd);
    let mut child = cmd
        .arg("__profile_monitor")
        .arg(marker.canonicalize()?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // A worker crash before this handshake leaves no permission to start.
    // Once permission is sent the monitor already holds the lock and job.
    let mut control = child.stderr.take().unwrap();
    let mut ready = [0];
    control.read_exact(&mut ready)?;
    ensure!(ready == [1], "Invalid profile monitor response");
    serde_json::to_writer(child.stdin.take().unwrap(), args)?;
    // The monitor is alive before the command. Report only the latter.
    control.read_exact(&mut ready)?;
    ensure!(ready == [2], "Profile did not start");
    Ok(child)
}

#[cfg(windows)]
pub fn monitor(marker: &Path) -> Result<()> {
    use windows_sys::Win32::System::{JobObjects::*, Threading::GetCurrentProcess};
    let file = fs::File::options().read(true).write(true).open(marker)?;
    file.try_lock()?;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: The zero-initialized limits structure has the size passed below.
    // The handle is private to this short-lived monitor. Process exit closes it
    // and stops its entire job, including when the monitor is killed.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        ensure!(
            !job.is_null()
                && SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of_val(&limits) as u32
                ) != 0
                && AssignProcessToJobObject(job, GetCurrentProcess()) != 0,
            "Could not contain profile: {}",
            std::io::Error::last_os_error()
        );
    }
    std::io::stderr().write_all(&[1])?;
    let args: Vec<String> = serde_json::from_reader(std::io::stdin().lock())?;
    let mut child = program(&args.iter().map(String::as_str).collect::<Vec<_>>())?
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::io::stderr().write_all(&[2])?;
    std::process::exit(child.wait()?.code().unwrap_or(1))
}

#[cfg(all(unix, test))]
#[test]
fn replacement_worker_waits_for_the_old_profile_without_replaying_it() -> Result<()> {
    const CHILD: &str = "HYDRA_TEST_PROFILE_CRASH";
    let tmp;
    let root = if let Some(path) = std::env::var_os(CHILD) {
        PathBuf::from(path)
    } else {
        tmp = tempfile::tempdir()?;
        tmp.path().to_owned()
    };
    let marker = root.join("assignment");
    let spec = json!({"args":["/bin/sh","-c",
        "echo launched >> launches; i=0; while [ ! -e release ] && [ $i -lt 200 ]; do i=$((i+1)); sleep .05; done"],"cwd":root});
    let job = json!({"id":"profile","profile":digest(&spec),"status":"running"});
    let mut host = Host::default();
    let mut run = Value::Null;
    if std::env::var_os(CHILD).is_some() {
        let _owner = lock_root(&root)?;
        host.dispatch(&json!({}), &job, &json!([spec]), &marker, &mut run);
        thread::sleep(Duration::from_secs(20));
        return Ok(());
    }
    let mut worker = Command::new(std::env::current_exe()?)
        .env(CHILD, &root)
        .args([
            "--exact",
            "worker::host::profile::replacement_worker_waits_for_the_old_profile_without_replaying_it",
        ])
        .stdout(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let log = root.join("launches");
    while !log.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let contested = lock_root(&root).is_err();
    worker.kill()?;
    worker.wait()?;
    assert!(log.exists() && contested);
    let _replacement = lock_root(&root)?;
    host.dispatch(&json!({}), &job, &json!([spec]), &marker, &mut run);
    let mut reports = json!({});
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        host.collect(&mut reports);
        let r = &reports["profile"];
        assert!(r["error"].is_null() && r["exit"].is_null());
        if r["log"].is_string() {
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    // Give the replacement thread time to try acquiring the marker.
    thread::sleep(Duration::from_millis(100));
    host.collect(&mut reports);
    assert!(reports["profile"]["error"].is_null());
    fs::write(root.join("release"), "")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while reports["profile"]["error"].is_null() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
        host.collect(&mut reports);
    }
    assert_eq!(fs::read_to_string(log)?, "launched\n");
    Ok(())
}
