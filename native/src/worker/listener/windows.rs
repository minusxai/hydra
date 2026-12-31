// A native Windows runner executes trusted workflows as the signed-in user.
// The Job Object owns the process tree, not an OS sandbox. Only the fixed
// bootstrap runs before assignment, and it cannot proceed without our pipe.
use super::*;
use std::{
    io,
    mem::size_of_val,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND},
    System::JobObjects::*,
    System::SystemServices::{JOB_OBJECT_QUERY, JOB_OBJECT_TERMINATE},
};

const ARCHIVE: &str = "actions-runner-win-x64-2.339.1.zip";
const DIGEST: &str = "f9db00513c1fd98332b2a58c3a4ddc9598074e90f729f465c71a3057048ec54d";

fn powershell() -> Result<Command> {
    let mut c = Command::new(
        PathBuf::from(std::env::var_os("SystemRoot").context("Missing SystemRoot")?)
            .join("System32/WindowsPowerShell/v1.0/powershell.exe"),
    );
    hide(&mut c);
    c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]);
    Ok(c)
}

pub(crate) fn prepare(root: &Path) -> Result<()> {
    fs::create_dir_all(root)?;
    let path = root.join(ARCHIVE);
    if crate::worker::listener::verified(&path, DIGEST) {
        return Ok(());
    }
    let url = format!("https://github.com/actions/runner/releases/download/v2.339.1/{ARCHIVE}");
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(600))
        .https_only(true)
        .build()?
        .get(url)
        .send()?
        .error_for_status()?;
    io::copy(&mut response.take(160 * 1024 * 1024), &mut tmp)?;
    ensure!(
        crate::worker::listener::verified(tmp.path(), DIGEST),
        "Windows runner archive checksum mismatch"
    );
    tmp.persist(path)?;
    Ok(())
}

fn directory(root: &Path, id: &str) -> Result<PathBuf> {
    ensure!(
        uuid::Uuid::parse_str(id).is_ok_and(|u| u.to_string() == id),
        "Invalid runner ticket"
    );
    Ok(root.join(format!("win-{id}")))
}

struct Job(OwnedHandle);

impl Job {
    fn name(id: &str) -> Vec<u16> {
        format!("Local\\hydra-runner-{id}\0")
            .encode_utf16()
            .collect()
    }

    fn create(id: &str) -> Result<Self> {
        let name = Self::name(id);
        // SAFETY: name is NUL-terminated. Default security gives a non-inheritable
        // handle. Ownership transfers to OwnedHandle exactly once.
        unsafe {
            let raw = CreateJobObjectW(ptr::null(), name.as_ptr());
            let error = GetLastError();
            ensure!(!raw.is_null(), "Could not create runner job: {error}");
            let job = Self(OwnedHandle::from_raw_handle(raw));
            ensure!(error != ERROR_ALREADY_EXISTS, "Runner job exists");
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            ensure!(
                SetInformationJobObject(
                    raw,
                    JobObjectExtendedLimitInformation,
                    ptr::from_ref(&limits).cast(),
                    size_of_val(&limits) as u32
                ) != 0,
                "Could not contain runner"
            );
            Ok(job)
        }
    }

    fn active_processes(&self) -> Result<u32> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: the owned handle and correctly sized record outlive the query.
        ensure!(
            unsafe {
                QueryInformationJobObject(
                    self.0.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    ptr::from_mut(&mut info).cast(),
                    size_of_val(&info) as u32,
                    ptr::null_mut(),
                )
            } != 0,
            "Cannot confirm stop"
        );
        Ok(info.ActiveProcesses)
    }

    fn stop(&self) -> Result<()> {
        // SAFETY: the owning handle outlives the call.
        ensure!(
            unsafe { TerminateJobObject(self.0.as_raw_handle(), 137) } != 0,
            "Could not stop runner"
        );
        let start = Instant::now();
        while self.active_processes()? != 0 {
            ensure!(
                start.elapsed() < Duration::from_secs(10),
                "Runner processes still active"
            );
            thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }
}

// Session runs on its own thread. Hold the last handle across stop retries:
// closing it starts asynchronous termination and loses the job name. A new
// worker could then mistake a missing name for a drained process tree.
struct AssignedJob {
    job: Job,
    reader: Option<thread::JoinHandle<()>>,
}

impl AssignedJob {
    fn new(job: Job) -> Self {
        Self { job, reader: None }
    }
}

impl Drop for AssignedJob {
    fn drop(&mut self) {
        while self.job.stop().is_err() {
            thread::sleep(Duration::from_secs(2));
        }
        // Descendants can inherit the output pipe. Join only after draining.
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

pub(super) fn cleanup(cfg: &Value, id: &str) -> Result<()> {
    let dir = directory(Path::new(s(&cfg["root"])), id)?;
    let name = Job::name(id);
    // SAFETY: the name is valid through this call, and a successful open
    // yields one owned handle. Only absence is evidence of completed teardown.
    unsafe {
        let handle = OpenJobObjectW(JOB_OBJECT_TERMINATE | JOB_OBJECT_QUERY, 0, name.as_ptr());
        if handle.is_null() {
            ensure!(
                GetLastError() == ERROR_FILE_NOT_FOUND,
                "Cannot verify previous runner"
            );
        } else {
            drop(AssignedJob::new(Job(OwnedHandle::from_raw_handle(handle))));
        }
    }
    match fs::remove_dir_all(&dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

// Extract only the pinned distribution with the platform ZIP library. Verify
// and extract from the same read-locked stream to avoid a path replacement.
const BOOTSTRAP: &str = r#"
$ErrorActionPreference = 'Stop'
if ([Console]::ReadLine() -ne 'start') { exit 1 }
Add-Type -AssemblyName System.IO.Compression
$f = [IO.File]::OpenRead($env:HYDRA_ARCHIVE)
try {
    $sha = [Security.Cryptography.SHA256]::Create()
    if ([BitConverter]::ToString($sha.ComputeHash($f)).Replace('-','') -ne $env:HYDRA_SHA256) { throw 'Checksum mismatch' }
    $f.Position=0
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipArchive]::new($f)
    [IO.Compression.ZipFileExtensions]::ExtractToDirectory($zip, $env:HYDRA_DIR)
    $zip.Dispose()
} finally { $f.Dispose() }
if (!(Test-Path -PathType Leaf '.\bin\Runner.Listener.exe')) { exit 1 }
[Console]::WriteLine('ready')
$env:ACTIONS_RUNNER_INPUT_JITCONFIG = [Console]::ReadLine()
if (!$env:ACTIONS_RUNNER_INPUT_JITCONFIG) { exit 1 }
& .\bin\Runner.Listener.exe run
exit $LASTEXITCODE
"#;

pub(super) fn run(cfg: &Value, id: &str, session: &Session) -> Result<i32> {
    run_with(cfg, id, session, || session.jit())
}

fn run_with(
    cfg: &Value,
    id: &str,
    session: &Session,
    jit: impl FnOnce() -> Result<String>,
) -> Result<i32> {
    let root = std::path::absolute(s(&cfg["root"]))?;
    let dir = directory(&root, id)?;
    fs::create_dir(&dir)?;
    ensure!(!session.cancelled(), "Runner cancelled");
    let job = Job::create(id)?;
    let mut cmd = powershell()?;
    cmd.env_clear().current_dir(&dir);
    for key in [
        "SystemRoot",
        "WINDIR",
        "SystemDrive",
        "COMSPEC",
        "PATH",
        "PATHEXT",
        "HOMEDRIVE",
        "HOMEPATH",
        "PUBLIC",
        "USERNAME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "ProgramData",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "PROCESSOR_ARCHITECTURE",
        "COMPUTERNAME",
        "NUMBER_OF_PROCESSORS",
        "OS",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let tmp = dir.join("temp");
    fs::create_dir(&tmp)?;
    let mut child = cmd
        .env("TEMP", &tmp)
        .env("TMP", &tmp)
        .env("HYDRA_ARCHIVE", root.join(ARCHIVE))
        .env("HYDRA_SHA256", DIGEST)
        .env("HYDRA_DIR", &dir)
        .arg(BOOTSTRAP)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let result = (|| -> Result<i32> {
        // SAFETY: both handles remain owned through the assignment. Before
        // this succeeds no credential or permission to start is sent.
        ensure!(
            unsafe { AssignProcessToJobObject(job.0.as_raw_handle(), child.as_raw_handle()) } != 0,
            "Could not assign runner job"
        );
        let mut assigned = AssignedJob::new(job);
        let mut stdin = child.stdin.take().context("Missing runner stdin")?;
        // Keep extraction inside the same kill-on-close process tree. The
        // credential is issued only after the pinned archive is verified.
        writeln!(stdin, "start")?;
        let stdout = child.stdout.take().context("Missing runner stdout")?;
        let observer = session.clone();
        let (ready, wait) = std::sync::mpsc::channel();
        assigned.reader = Some(thread::Builder::new().spawn(move || {
            super::observe_output(stdout, |s| {
                if s == "ready" {
                    let _ = ready.send(());
                } else {
                    observer.observe(s);
                }
            })
        })?);
        let started = Instant::now();
        loop {
            match wait.recv_timeout(Duration::from_millis(100)) {
                Ok(()) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    anyhow::bail!("Windows runner extraction failed");
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
            ensure!(!session.cancelled(), "Runner cancelled");
            ensure!(
                child.try_wait()?.is_none(),
                "Windows runner extraction failed"
            );
            ensure!(
                started.elapsed() < Duration::from_secs(120),
                "Runner extraction timed out"
            );
        }
        ensure!(!session.cancelled(), "Runner cancelled");
        let credential = jit()?;
        ensure!(!session.cancelled(), "Runner cancelled");
        writeln!(stdin, "{credential}")?;
        drop(stdin);
        let exit = loop {
            if session.cancelled() {
                break 137;
            }
            if let Some(status) = child.try_wait()? {
                break status.code().unwrap_or(1);
            }
            thread::sleep(Duration::from_millis(100));
        };
        Ok(exit)
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

#[cfg(test)]
mod tests;
