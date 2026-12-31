// Bounded subprocess execution with concurrent pipe draining, timeout enforcement
// and Windows console suppression. Shared by hub, GitHub sync, worker and setup.
use anyhow::{anyhow, bail, ensure, Context, Result};
use std::{
    io::{Read, Write},
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};
use wait_timeout::ChildExt;

/// Pin a program to an absolute path for use by unattended workers.
pub(crate) fn find_executable(
    name: &str,
    extra: impl IntoIterator<Item = std::path::PathBuf>,
) -> Result<String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::env::split_paths(&path)
        .chain(extra)
        .filter(|p| p.is_absolute());
    for dir in dirs {
        let file = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        if !file.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if file.metadata()?.permissions().mode() & 0o111 == 0 {
                continue;
            }
        }
        return Ok(file.to_str().context("Invalid program path")?.to_owned());
    }
    bail!("Enable the {name} command in PATH")
}

/// The command was still at work when its time was up.
#[derive(Debug)]
pub struct TimedOut;
impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Command timed out")
    }
}
impl std::error::Error for TimedOut {}

pub fn hide_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

fn drain(
    mut stream: impl Read + Send + 'static,
    max_bytes: usize,
) -> mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(read_capped(&mut stream, max_bytes));
    });
    rx
}

fn read_capped(stream: &mut impl Read, max_bytes: usize) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    stream.take(max_bytes as u64 + 1).read_to_end(&mut out)?;
    std::io::copy(stream, &mut std::io::sink())?;
    Ok(out)
}

// A process the command left behind can hold its pipes open for as long as it
// likes. What the command itself wrote has arrived by the time it exits.
fn collect(rx: mpsc::Receiver<std::io::Result<Vec<u8>>>) -> Result<Vec<u8>> {
    Ok(rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| anyhow!("Output pipe stayed open"))??)
}

/// What a command said went wrong, short enough for a log line or a status.
pub fn first_line(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no message")
        .chars()
        .take(200)
        .collect()
}

fn run_inner(
    cmd: &mut Command,
    stdin: Option<&[u8]>,
    timeout: Duration,
    max_bytes: usize,
    capture_stderr: bool,
) -> Result<Output> {
    hide_window(cmd);
    let mut child = cmd
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(if capture_stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .spawn()?;
    let out = drain(child.stdout.take().unwrap(), max_bytes);
    let err = capture_stderr.then(|| drain(child.stderr.take().unwrap(), max_bytes));
    let writer = stdin.map(|input| {
        let bytes = input.to_vec();
        let mut pipe = child.stdin.take().unwrap();
        thread::spawn(move || pipe.write_all(&bytes))
    });
    let Some(status) = child.wait_timeout(timeout)? else {
        let _ = child.kill();
        let _ = child.wait();
        bail!(TimedOut);
    };
    if let Some(w) = writer {
        let written = w.join().map_err(|_| anyhow!("Input failed"))?;
        if capture_stderr {
            written?;
        }
    }
    let stdout = collect(out)?;
    let stderr = match err {
        Some(rx) => collect(rx)?,
        None => Vec::new(),
    };
    ensure!(
        stdout.len().max(stderr.len()) <= max_bytes,
        "Output too large"
    );
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

pub fn run_bounded(
    cmd: &mut Command,
    stdin: Option<&[u8]>,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Output> {
    run_inner(cmd, stdin, timeout, max_bytes, true)
}

pub fn run_stdout(
    cmd: &mut Command,
    stdin: Option<&[u8]>,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Output> {
    run_inner(cmd, stdin, timeout, max_bytes, false)
}

pub fn read_stdout(exe: &str, args: &[&str], seconds: u64) -> Result<String> {
    let mut cmd = Command::new(exe);
    cmd.args(args);
    let output = run_stdout(&mut cmd, None, Duration::from_secs(seconds), 4_000_000)?;
    ensure!(output.status.success(), "{exe} failed");
    Ok(String::from_utf8(output.stdout)?)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn run_stdout_ignores_large_stderr() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "printf '%*s' 8192 '' >&2; printf '{\"ok\":true}'"]);
        let out = run_stdout(&mut cmd, None, Duration::from_secs(5), 64).unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, br#"{"ok":true}"#);
        assert!(out.stderr.is_empty());
    }

    #[test]
    fn a_process_left_behind_does_not_hold_up_its_parent() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & echo done"]);
        let started = std::time::Instant::now();
        let err = run_stdout(&mut cmd, None, Duration::from_secs(20), 64).unwrap_err();
        assert!(err.to_string().contains("pipe stayed open"));
        assert!(started.elapsed() < Duration::from_secs(15));
    }

    #[test]
    fn run_bounded_caps_stderr() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "printf '%*s' 128 '' >&2; printf 'ok'"]);
        let err = run_bounded(&mut cmd, None, Duration::from_secs(5), 64).unwrap_err();
        assert!(err.to_string().contains("Output too large"));
    }
}
