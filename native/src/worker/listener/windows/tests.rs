// Tests use only temporary directories and harmless local processes.
use super::*;
use std::{
    io::{BufRead, BufReader},
    process::Child,
};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{
        OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    },
};

const TREE_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$null = [Console]::ReadLine()
$psi = [Diagnostics.ProcessStartInfo]::new((Join-Path $PSHOME 'powershell.exe'), '-NoLogo -NoProfile -NonInteractive -Command Start-Sleep -Seconds 60')
$psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
$p = [Diagnostics.Process]::Start($psi)
[Console]::WriteLine($p.Id); [Console]::Out.Flush()
Start-Sleep -Seconds 60
"#;

struct Tree {
    child: Child,
    grandchild: Option<OwnedHandle>,
}

impl Tree {
    fn spawn(job: &Job) -> Result<Self> {
        let mut cmd = powershell()?;
        cmd.arg(TREE_SCRIPT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut tree = Self {
            child: cmd.spawn()?,
            grandchild: None,
        };
        // SAFETY: handles remain owned through assignment; child blocks on stdin first.
        let assigned =
            unsafe { AssignProcessToJobObject(job.0.as_raw_handle(), tree.child.as_raw_handle()) };
        ensure!(assigned != 0, "Could not assign test process");
        writeln!(tree.child.stdin.take().unwrap(), "go")?;
        let mut line = String::new();
        BufReader::new(tree.child.stdout.as_mut().unwrap()).read_line(&mut line)?;
        let pid: u32 = line.trim().parse().context("Missing grandchild pid")?;
        // SAFETY: OpenProcess returns null on failure or one owned handle.
        let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, pid) };
        ensure!(!raw.is_null(), "Could not open grandchild");
        tree.grandchild = Some(unsafe { OwnedHandle::from_raw_handle(raw) });
        Ok(tree)
    }

    fn wait(&self, ms: u32, want: u32) -> bool {
        let grand = self.grandchild.as_ref().unwrap().as_raw_handle();
        // SAFETY: both handles are owned process handles with SYNCHRONIZE access.
        [self.child.as_raw_handle(), grand]
            .into_iter()
            .all(|h| unsafe { WaitForSingleObject(h, ms) == want })
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        if let Some(ref grand) = self.grandchild {
            // SAFETY: handle stays owned through termination.
            unsafe { TerminateProcess(grand.as_raw_handle(), 1) };
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn job_kill_on_close_and_stop_terminate_child_and_grandchild() -> Result<()> {
    let id = crate::util::new_id();
    let job = Job::create(&id)?;
    assert!(Job::create(&id).is_err());
    let tree = Tree::spawn(&job)?;
    assert!(tree.wait(0, WAIT_TIMEOUT));
    drop(job);
    assert!(tree.wait(10_000, WAIT_OBJECT_0));
    drop(tree);
    let job = Job::create(&id)?;
    let tree = Tree::spawn(&job)?;
    assert!(tree.wait(0, WAIT_TIMEOUT));
    job.stop()?;
    assert!(tree.wait(5_000, WAIT_OBJECT_0));
    Ok(())
}

#[test]
fn cleanup_validates_uuid_stops_live_job_and_preserves_unrelated_files() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (root, id) = (tmp.path(), crate::util::new_id());
    let cfg = json!({"root": root});
    let dir = directory(root, &id)?;
    let other = directory(root, &crate::util::new_id())?;
    assert_eq!(dir, root.join(format!("win-{id}")));
    fs::create_dir_all(dir.join("temp"))?;
    let file = dir.join("temp/work.txt");
    fs::write(&file, "runner")?;
    let mut mode = fs::metadata(&file)?.permissions();
    mode.set_readonly(true);
    fs::set_permissions(file, mode)?;
    fs::create_dir(&other)?;
    let (keep, other_keep) = (root.join("keep.txt"), other.join("keep.txt"));
    fs::write(&keep, "keep")?;
    fs::write(&other_keep, "keep")?;
    for bad in ["", "not-a-uuid", "../escape", "..\\escape"] {
        assert!(directory(root, bad).is_err() && cleanup(&cfg, bad).is_err());
    }
    for bad in [
        id.to_ascii_uppercase(),
        id.replace('-', ""),
        format!("{{{id}}}"),
    ] {
        assert!(directory(root, &bad).is_err() && cleanup(&cfg, &bad).is_err());
    }
    assert!(dir.is_dir() && keep.is_file() && other_keep.is_file());
    let job = Job::create(&id)?;
    let tree = Tree::spawn(&job)?;
    assert!(tree.wait(0, WAIT_TIMEOUT));
    cleanup(&cfg, &id)?;
    assert!(tree.wait(5_000, WAIT_OBJECT_0) && !dir.exists());
    assert!(keep.is_file() && other_keep.is_file());
    drop(job);
    cleanup(&cfg, &id)?;
    assert!(keep.is_file() && other_keep.is_file());
    Ok(())
}

/// Run only on a disposable Windows host with a trusted private smoke job
/// already queued. Use a single-use GitHub JIT configuration, never a PAT.
#[test]
#[ignore = "requires a private repository and a queued Windows workflow"]
fn live_windows_runner() -> Result<()> {
    let secret = std::env::var("HYDRA_TEST_WINDOWS_JIT")?;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let cfg = json!({"root": root});
    let id = crate::util::new_id();
    let session = Session::new(
        root,
        &id,
        Target {
            repo: "test/private".into(),
            os: Os::Windows,
        },
    );
    prepare(root)?;
    let watchdog = session.clone();
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let timer = thread::spawn(move || {
        if wait.recv_timeout(Duration::from_secs(300)).is_err() {
            watchdog.stop();
        }
    });
    let exit = run_with(&cfg, &id, &session, || Ok(secret));
    let _ = done.send(());
    timer.join().unwrap();
    cleanup(&cfg, &id)?;
    assert!(!directory(root, &id)?.exists());
    assert_eq!(exit?, 0);
    Ok(())
}

#[test]
fn damaged_archive_never_requests_a_credential() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let cfg = json!({"root":root});
    let id = crate::util::new_id();
    fs::write(root.join(ARCHIVE), "corrupt")?;
    let session = Session::new(
        root,
        &id,
        Target {
            repo: "test/private".into(),
            os: Os::Windows,
        },
    );
    let result = run_with(&cfg, &id, &session, || panic!("unexpected enrollment"));
    cleanup(&cfg, &id)?;
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("extraction failed"));
    Ok(())
}

#[test]
fn failed_bootstrap_drains_descendants_and_joins_reader_before_return() -> Result<()> {
    let id = crate::util::new_id();
    let job = Job::create(&id)?;
    // A second handle disables kill-on-last-close as a fallback. The guard
    // must explicitly terminate the tree, even on an early return.
    let witness = Job(job.0.try_clone()?);
    let mut tree = Tree::spawn(&job)?;
    assert!(witness.active_processes()? >= 2);
    let stdout = tree.child.stdout.take().unwrap();
    let (done, joined) = std::sync::mpsc::channel();
    let failed = (|| -> Result<()> {
        let mut assigned = AssignedJob::new(job);
        assigned.reader = Some(thread::spawn(move || {
            super::super::observe_output(stdout, |_| {});
            let _ = done.send(());
        }));
        anyhow::bail!("registration failed")
    })();
    assert!(failed.is_err());
    assert_eq!(witness.active_processes()?, 0);
    joined.try_recv()?;
    // Process handles may signal after job accounting reaches zero.
    assert!(tree.wait(5_000, WAIT_OBJECT_0));
    Ok(())
}
