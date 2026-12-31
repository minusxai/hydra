// A profile runs a command from the device's own list, never one from a job.
// Repository lanes receive an archive on stdin and run as separate WSL users.
mod profile;
#[cfg(windows)]
pub use profile::monitor as profile_monitor;

use super::*;
use crate::{job::Kind, util::json_digest as digest};
use anyhow::bail;
use std::{
    io::{BufRead, BufReader},
    process::Child,
    sync::{
        atomic::{AtomicBool, Ordering},
        MutexGuard, TryLockError,
    },
};
type Shared = Arc<Mutex<Value>>;
type Cancel = Arc<AtomicBool>;
pub(super) fn profiles(listing: &Value) -> Value {
    Value::Array(
        list(listing)
            .iter()
            .map(|v| json!({"id":digest(v),"name":v["name"]}))
            .collect(),
    )
}
struct Lane {
    report: Shared,
    cancel: Cancel,
}
#[derive(Default)]
pub(super) struct Host {
    tasks: HashMap<String, Lane>,
    lease: Arc<Mutex<Option<Lease>>>,
}
impl Host {
    pub(super) fn collect(&self, runs: &mut Value) {
        for (id, lane) in &self.tasks {
            if let Ok(value) = lane.report.lock() {
                runs[id] = value.clone();
            }
            if lane.cancel.load(Ordering::Acquire) {
                set_running(&mut runs[id], false);
            }
        }
    }
    pub(super) fn owns(&self, id: &str) -> bool {
        self.tasks.contains_key(id)
    }
    pub(super) fn forget(&mut self, id: &str) {
        if let Some(lane) = self.tasks.remove(id) {
            lane.cancel.store(true, Ordering::Release);
        }
    }
    pub(super) fn dispatch(
        &mut self,
        cfg: &Value,
        j: &Value,
        local: &Value,
        marker: &Path,
        run: &mut Value,
    ) {
        let id = s(&j["id"]);
        if j["status"] == "cancelling" {
            if let Some(lane) = self.tasks.get(id) {
                lane.cancel.store(true, Ordering::Release);
            }
        }
        let action =
            scheduler::worker_result(!run.is_null(), j["status"] == "cancelling", marker.exists());
        if action == 0 {
            return;
        }
        let repo = Kind::of(j) != Kind::Profile;
        *run = json!({});
        let report = Arc::new(Mutex::new(json!({})));
        let cancel = Arc::new(AtomicBool::new(action == 4));
        self.tasks.insert(
            id.into(),
            Lane {
                report: report.clone(),
                cancel: cancel.clone(),
            },
        );
        let (cfg, j, local, marker, lease) = (
            cfg.clone(),
            j.clone(),
            local.clone(),
            marker.to_owned(),
            self.lease.clone(),
        );
        thread::spawn(move || {
            if repo {
                if let Err(e) = repository(&cfg, &j, &marker, &report, &cancel, lease) {
                    report.lock().unwrap()["error"] = json!(if cancel.load(Ordering::Acquire) {
                        "Cancelled".to_owned()
                    } else {
                        format!("Repository execution interrupted: {e:#}")
                    });
                }
            } else if action == 4 {
                profile::wait(&marker, &report);
                *report.lock().unwrap() = json!({"exit":137,"error":"Cancelled"})
            } else if action == 3
                || claim(&marker).is_err()
                || profile(&cfg, &j, &local, &marker, &report).is_err()
            {
                profile::wait(&marker, &report);
                *report.lock().unwrap() = json!({"error":"Profile changed or already assigned. Check the local execution log."})
            }
        });
    }
}
fn append(report: &Shared, key: &str, text: &str, n: usize) {
    let mut r = report.lock().unwrap();
    r[key] = json!(tail(&format!("{}{text}", s(&r[key])), n))
}
fn program(args: &[&str]) -> Result<Command> {
    let (exe, rest) = args.split_first().context("Missing local command")?;
    ensure!(!exe.is_empty(), "Empty local command");
    let mut cmd = Command::new(exe);
    cmd.args(rest);
    hide(&mut cmd);
    Ok(cmd)
}
fn profile(cfg: &Value, j: &Value, local: &Value, marker: &Path, report: &Shared) -> Result<()> {
    let spec = list(local)
        .iter()
        .find(|p| j["profile"] == digest(p))
        .context("Unknown profile")?;
    let mut argv: Vec<_> = cfg["adapterExecutable"].as_str().into_iter().collect();
    argv.extend(strings(&spec["args"])?);
    let mut child = profile::launch(marker, &argv, spec["cwd"].as_str())?;
    let started = Instant::now();
    let output = child.stdout.take().unwrap();
    let status = thread::scope(|scope| {
        scope.spawn(|| read_log(output, report));
        set_running(&mut report.lock().unwrap(), child.try_wait()?.is_none());
        let status = child.wait();
        // Descendants can keep stdout open after the approved process exits.
        set_running(&mut report.lock().unwrap(), false);
        status
    })?;
    let mut r = report.lock().unwrap();
    stamp(&mut r, "executionMs", started);
    r["exit"] = json!(status.code().unwrap_or(1));
    Ok(())
}
fn read_log(mut pipe: impl Read, report: &Shared) {
    let mut buffer = [0u8; 4096];
    while let Ok(n) = pipe.read(&mut buffer) {
        if n == 0 {
            break;
        }
        append(report, "log", &String::from_utf8_lossy(&buffer[..n]), 12000)
    }
}
// The local operator's optional capacity command owns its lock format. Hold one
// subprocess for all active lanes in a workflow, releasing it on stdin EOF.
struct Lease {
    workflow: Value,
    users: usize,
    child: Option<Child>,
}
impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            drop(child.stdin.take());
            if child
                .wait_timeout(Duration::from_secs(10))
                .ok()
                .flatten()
                .is_none()
            {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}
struct Guard(Arc<Mutex<Option<Lease>>>);
impl Drop for Guard {
    fn drop(&mut self) {
        let mut slot = self.0.lock().unwrap();
        if let Some(l) = slot.as_mut() {
            let (next, release) =
                scheduler::worker::lease_release_count(l.users.min(u32::MAX as usize) as u32);
            l.users = next as usize;
            if release {
                *slot = None
            }
        }
    }
}
fn open(lease: &Mutex<Option<Lease>>) -> Result<Option<MutexGuard<'_, Option<Lease>>>> {
    match lease.try_lock() {
        Ok(slot) => Ok(Some(slot)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Poisoned(_)) => bail!("Lease lost"),
    }
}
fn acquire(
    c: &Value,
    j: &Value,
    cancel: &Cancel,
    lease: Arc<Mutex<Option<Lease>>>,
) -> Result<Guard> {
    // The previous workflow's lane may still be stopping, or another lane may
    // be waiting for the machine, so look again until it is free.
    let (mut slot, occupied, step) = loop {
        ensure!(!cancel.load(Ordering::Acquire), "Cancelled");
        if let Some(mut slot) = open(&lease)? {
            let (occupied, same_workflow, alive) = match slot.as_mut() {
                Some(l) => {
                    let same = l.workflow == j["workflow"];
                    let alive = match l.child.as_mut() {
                        Some(p) => p.try_wait()?.is_none(),
                        None => true,
                    };
                    (true, same, alive)
                }
                None => (false, false, false),
            };
            let step = scheduler::worker::lease_acquire_check(occupied, same_workflow, alive);
            if !matches!(step, scheduler::worker::LeaseAcquire::BusyForeign) {
                break (slot, occupied, step);
            }
        }
        thread::sleep(Duration::from_millis(250));
    };
    match step {
        scheduler::worker::LeaseAcquire::Reuse => {
            slot.as_mut().unwrap().users += 1;
        }
        scheduler::worker::LeaseAcquire::BusyForeign => unreachable!(),
        scheduler::worker::LeaseAcquire::SpawnNew => {
            ensure!(!occupied, "Lease lost");
            let mut child = None;
            if let Some(spec) = c.get("capacityCommand") {
                let args = strings(spec)?;
                loop {
                    ensure!(!cancel.load(Ordering::Acquire), "Cancelled");
                    let mut p = program(&args)?
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()?;
                    let (tx, rx) = std::sync::mpsc::channel();
                    let stdout = p.stdout.take().unwrap();
                    thread::spawn(move || {
                        let mut line = String::new();
                        let read = BufReader::new(stdout).read_line(&mut line);
                        let _ = tx.send(read.is_ok() && line.trim() == "ready");
                    });
                    // The command may wait for hours. Cancelling must not.
                    let ready_line = loop {
                        match rx.recv_timeout(Duration::from_millis(250)) {
                            Ok(ready) => break ready,
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break false,
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        }
                        if cancel.load(Ordering::Acquire) {
                            let _ = p.kill();
                            let _ = p.wait();
                            bail!("Cancelled");
                        }
                    };
                    let exit_code = if ready_line {
                        0
                    } else {
                        drop(p.stdin.take());
                        p.wait()?.code().unwrap_or(-1)
                    };
                    match scheduler::worker::capacity_cmd_step(ready_line, exit_code) {
                        scheduler::worker::CapWait::Ready => {
                            child = Some(p);
                            break;
                        }
                        scheduler::worker::CapWait::RetryBusy => {
                            thread::sleep(Duration::from_secs(2));
                        }
                        scheduler::worker::CapWait::Failed => bail!("Lease request failed"),
                    }
                }
            }
            *slot = Some(Lease {
                workflow: j["workflow"].clone(),
                users: 1,
                child,
            });
        }
    }
    drop(slot);
    Ok(Guard(lease))
}
const LANE_LIMIT: Duration = Duration::from_secs(1800);
fn over_limit(gave_up: bool, passed: bool, cancelled: bool, ran: Duration) -> bool {
    !cancelled && (gave_up || !passed && ran >= LANE_LIMIT)
}
/// What the guest's shell exits with once the lane has passed. systemd calls a
/// unit that something else stopped a success, so 0 says nothing about the lane.
const LANE_PASSED: i32 = 93;
fn lane_exit(code: Option<i32>) -> Option<i32> {
    match code? {
        0 => None,
        LANE_PASSED => Some(0),
        code => Some(code),
    }
}
fn guest(c: &Value) -> Command {
    let mut cmd = Command::new("wsl.exe");
    hide(&mut cmd);
    cmd.args(["-d", s(&c["distro"]), "-u", "root", "--cd", "/", "--exec"]);
    cmd
}
fn stop(c: &Value, unit: &str) -> Result<()> {
    let ctl = |args: &[&str]| {
        checked(command(
            guest(c).arg("/usr/bin/systemctl").args(args).arg(unit),
            None,
            30,
        )?)
    };
    if ctl(&["stop"]).is_err() {
        ensure!(
            ctl(&["show", "--property=LoadState", "--value"])? == "not-found",
            "Could not stop guest"
        )
    }
    Ok(())
}
// This runs on the lane thread, so the worker can keep reporting progress.
// A guest unit may outlive its local waiter across a disconnect or restart.
fn confirm_stopped(c: &Value, unit: &str, report: &Shared) {
    while stop(c, unit).is_err() {
        report.lock().unwrap()["log"] = json!("Waiting for the guest to confirm shutdown");
        thread::sleep(Duration::from_secs(1));
    }
}
fn archive(c: &Value, dir: &str, commit: &str, prefix: Option<&str>) -> Command {
    let mut git = Command::new(s(&c["git"]));
    hide(&mut git);
    git.args(["-C", dir, "archive"]);
    if let Some(prefix) = prefix {
        git.arg(format!("--prefix={prefix}/"));
    }
    git.arg(format!("{commit}^{{tree}}"));
    git
}
/// The commit that the checkout's own submodule in `dir` is at.
fn submodule(c: &Value, mirror: &str, commit: &str, dir: &str) -> Result<String> {
    let mut git = Command::new(s(&c["git"]));
    hide(&mut git);
    let entry = checked(command(
        git.args(["-C", mirror, "ls-tree", commit, "--", dir]),
        None,
        30,
    )?)?;
    let mut fields = entry.split_whitespace();
    ensure!(
        fields.next() == Some("160000") && fields.next() == Some("commit"),
        "This revision has no submodule in {dir}"
    );
    Ok(fields.next().context("Unexpected submodule entry")?.into())
}
/// The other repositories a lane asked for: only those the operator lists for
/// this repository and event, and only at commits of their main branches.
fn sources(
    cfg: &Value,
    c: &Value,
    j: &Value,
    (main, head): (&str, &str),
    r: &Shared,
) -> Result<Vec<Command>> {
    let mut archives = Vec::new();
    let push = crate::services::trust(s(&j["event"])) == "push";
    let allowed = list(
        &c[if push {
            "sources"
        } else {
            "pullRequestSources"
        }],
    );
    for (dir, source) in j["sources"].as_object().into_iter().flatten() {
        let name = &source["repository"];
        ensure!(
            allowed.contains(name),
            "This device does not hand {} to these jobs",
            s(name)
        );
        let other = list(&cfg["repositories"])
            .iter()
            .find(|v| v["repo"] == *name)
            .context("Unknown source repository")?;
        let revision = match s(&source["revision"]) {
            "submodule" => submodule(c, main, head, dir)?,
            commit => commit.into(),
        };
        let wanted =
            json!({"id":j["id"],"event":"push","sourceId":other["id"],"repo":name,"sha":revision});
        let (mirror, commit) = crate::services::verified_revision(other, &wanted)?;
        append(
            r,
            "log",
            &format!("Verified {commit} of {} for {dir}\n", s(name)),
            12000,
        );
        archives.push(archive(other, &mirror, &commit, Some(dir)));
    }
    Ok(archives)
}
/// One archive after the other. Dropping the pipe ends what the guest reads.
fn send(archives: Vec<Command>, mut input: std::process::ChildStdin) -> bool {
    archives.into_iter().all(|mut git| {
        let child = git
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else { return false };
        let sent = std::io::copy(&mut child.stdout.take().unwrap(), &mut input).is_ok();
        child.wait().is_ok_and(|status| status.success()) && sent
    })
}
fn repository(
    cfg: &Value,
    j: &Value,
    marker: &Path,
    r: &Shared,
    cancel: &Cancel,
    lease: Arc<Mutex<Option<Lease>>>,
) -> Result<()> {
    // A guest job has a budget and its workflow's time limit. A lane has neither,
    // so it waits for the machine and stops after a fixed time.
    let budgeted = Kind::of(j) == Kind::Guest;
    let id = &j[if budgeted { "sourceId" } else { "repoId" }];
    let c = list(&cfg["repositories"])
        .iter()
        .find(|v| v["id"] == *id && v["repo"] == j["repo"]);
    let unit = format!("hydra-{}.service", s(&j["id"]));
    let distro = regex::Regex::new("^[a-zA-Z0-9_][a-zA-Z0-9_.-]*$")?;
    if marker.try_exists()? {
        // Only a matching local grant identifies the guest to stop. A
        // removed grant cannot prove that the old unit has disappeared.
        let Some(c) = c.filter(|c| distro.is_match(s(&c["distro"]))) else {
            r.lock().unwrap()["log"] = json!("Restore the repository configuration and restart this worker to verify guest shutdown");
            return Ok(());
        };
        confirm_stopped(c, &unit, r);
        bail!("Interrupted assignment")
    }
    let c = c.context("Unknown repository")?;
    let trust = crate::services::trust(s(&j["event"]));
    // Only main's own code may get it, and only where the operator says so.
    let sudo = budgeted && trust == "push" && c["sudo"] == true;
    let limit = if budgeted {
        let minutes = j["timeoutMinutes"]
            .as_u64()
            .map_or(0, |n| n.min(1440) as u32);
        Duration::from_secs(60 * u64::from(scheduler::timeout_minutes(minutes)))
    } else {
        LANE_LIMIT
    };
    let cache = c["cache"].as_str().unwrap_or("ci-cache");
    let user = s(&c["users"][trust]);
    let lane = s(&j["lane"]);
    let ident = regex::Regex::new("^[a-z][a-z0-9_-]*$")?;
    ensure!(
        scheduler::worker::repo_isolation_ok(scheduler::worker::RepoIsolationInput {
            cache_ok: regex::Regex::new("^[a-z0-9][a-z0-9_-]*$")?.is_match(cache),
            distro_ok: distro.is_match(s(&c["distro"])),
            lane_ok: ident.is_match(lane),
            lane_listed: list(&c["lanes"]).contains(&j["lane"]),
            user_ok: ident.is_match(user),
            not_root: user != "root",
            push_neq_pr: c["users"]["push"] != c["users"]["pull_request"],
        }),
        "Invalid guest account or lane"
    );
    claim(marker)?;
    let start = Instant::now();
    ensure!(!cancel.load(Ordering::Acquire), "Cancelled");
    let _guard = if budgeted {
        None
    } else {
        r.lock().unwrap()["log"] = json!("Waiting for host capacity\n");
        Some(acquire(c, j, cancel, lease)?)
    };
    ensure!(!cancel.load(Ordering::Acquire), "Cancelled");
    stamp(&mut r.lock().unwrap(), "preflightMs", start);
    let start = Instant::now();
    let (dir, commit) = crate::services::verified_revision(c, j)?;
    ensure!(!cancel.load(Ordering::Acquire), "Cancelled");
    append(r, "log", &format!("Verified {commit}\n"), 12000);
    let mut archives = vec![archive(c, &dir, &commit, None)];
    archives.extend(sources(cfg, c, j, (&dir, &commit), r)?);
    ensure!(!cancel.load(Ordering::Acquire), "Cancelled");
    let script = r#"set -eu
test "$(id -u)" -ne 0
export PATH="$HOME/.cargo/bin:$HOME/.elan/bin:/usr/local/bin:/usr/bin:/bin"
export CI=true HYDRA_CACHE="$HOME/$2" RUNNER_TEMP=/tmp/runner
export HYDRA_SHA="$3" HYDRA_EVENT_NAME="$4" HYDRA_CPU="$5" HYDRA_RAM="$6"
mkdir "$RUNNER_TEMP" /tmp/source
cd /tmp/source
echo "Receiving source" >&2
tar --extract --ignore-zeros --no-same-owner --no-same-permissions
BASH_ENV=<(echo 'unset BASH_ENV; printf "\000"') bash tools/ci/run.sh "$1" </dev/null || exit "$(($? == $7 ? 1 : $?))"
exit "$7""#;
    let running = Instant::now();
    let mut proc = guest(c)
        .args([
            "/usr/bin/systemd-run",
            "--quiet",
            "--wait",
            "--pipe",
            "--collect",
            &format!("--unit={unit}"),
            &format!("--uid={user}"),
            "-p",
            "PrivateTmp=yes",
            "-p",
            if sudo {
                "NoNewPrivileges=no"
            } else {
                "NoNewPrivileges=yes"
            },
            "-p",
            &format!("RuntimeMaxSec={}", limit.as_secs()),
            "-p",
            "TimeoutStopSec=5",
            "--",
            "/bin/bash",
            "-c",
            script,
            "hydra",
            lane,
            cache,
            &commit,
            s(&j["event"]),
            &j["cpu"].to_string(),
            &j["ram"].to_string(),
            &LANE_PASSED.to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let input = proc.stdin.take().unwrap();
    let sender = thread::spawn(move || send(archives, input));
    let out = proc.stdout.take().unwrap();
    let err = proc.stderr.take().unwrap();
    let (a, b) = (r.clone(), r.clone());
    let started = Arc::new(AtomicBool::new(false));
    let witness = started.clone();
    let first = thread::spawn(move || read_log(guest_output(out, Some(&witness)), &a));
    let second = thread::spawn(move || read_log(err, &b));
    let mut gave_up = false;
    let status = loop {
        let exited = proc
            .wait_timeout(Duration::from_millis(250))
            .inspect_err(|_| {
                set_running(&mut r.lock().unwrap(), false);
                confirm_stopped(c, &unit, r)
            })?;
        // The hub cancels a guest job at its own limit.
        let elapsed_s = if budgeted {
            0
        } else {
            start.elapsed().as_secs().min(u32::MAX as u64) as u32
        };
        let step = scheduler::worker::repo_wait_step(
            exited.is_some(),
            cancel.load(Ordering::Acquire),
            elapsed_s,
        );
        gave_up |= matches!(step, scheduler::worker::RepoStep::Timeout);
        set_running(
            &mut r.lock().unwrap(),
            matches!(step, scheduler::worker::RepoStep::Wait) && started.load(Ordering::Acquire),
        );
        match step {
            scheduler::worker::RepoStep::Done => break exited.unwrap(),
            scheduler::worker::RepoStep::Cancel | scheduler::worker::RepoStep::Timeout => {
                let _ = stop(c, &unit);
            }
            scheduler::worker::RepoStep::Wait => {}
        }
    };
    let ran = running.elapsed();
    let exit = lane_exit(status.code());
    // The guest's unit can outlive the program that waited for it.
    if exit != Some(0) {
        confirm_stopped(c, &unit, r);
    }
    let ok = sender.join().unwrap_or(false);
    let _ = first.join();
    let _ = second.join();
    if !budgeted
        && over_limit(
            gave_up,
            exit == Some(0),
            cancel.load(Ordering::Acquire),
            ran,
        )
    {
        append(
            r,
            "log",
            "\nStopped after the 30 minute lane limit\n",
            12000,
        );
    }
    ensure!(
        ok && !cancel.load(Ordering::Acquire),
        "Repository transfer interrupted"
    );
    let mut result = r.lock().unwrap();
    stamp(&mut result, "executionMs", start);
    result["exit"] = json!(exit.context("The guest stopped before the lane finished")?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_lane_that_its_limit_ended_says_so() {
        let short = Duration::from_secs(60);
        assert!(over_limit(false, false, false, LANE_LIMIT));
        assert!(over_limit(true, false, false, short));
        assert!(!over_limit(false, true, false, LANE_LIMIT));
        assert!(!over_limit(false, false, false, short));
        assert!(!over_limit(true, false, true, LANE_LIMIT));
    }
    #[test]
    fn a_stopped_guest_is_not_a_passed_lane() {
        assert_eq!(lane_exit(Some(LANE_PASSED)), Some(0));
        assert_eq!(lane_exit(Some(1)), Some(1));
        assert_eq!(lane_exit(Some(0)), None);
        assert_eq!(lane_exit(None), None);
    }
    #[test]
    fn claims_are_exclusive_and_profiles_are_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("assignment");
        claim(&marker).unwrap();
        assert!(claim(&marker).is_err());
        assert_eq!(fs::read_to_string(marker).unwrap(), "assigned");
        let local = json!([{"name":"check","args":["verify.mjs"]}]);
        let public = profiles(&local);
        assert!(public[0]["args"].is_null());
        assert_ne!(
            public[0]["id"],
            profiles(&json!([{"name":"check","args":["other.mjs"]}]))[0]["id"]
        );
    }
}

#[cfg(all(test, unix))]
#[test]
fn repository_guest_handoff_and_recovery() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    // Set PATH only in the subprocess. Other tests may call real tools.
    if std::env::var_os("HYDRA_TEST_GUEST_DIR").is_none() {
        let tmp = tempfile::tempdir()?;
        let mut dirs = vec![tmp.path().to_owned()];
        dirs.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let test = Command::new(std::env::current_exe()?)
            .env("HYDRA_TEST_GUEST_DIR", tmp.path())
            .env("PATH", std::env::join_paths(dirs)?)
            .args([
                "--exact",
                "worker::host::repository_guest_handoff_and_recovery",
            ])
            .status()?;
        ensure!(test.success(), "Guest child test failed");
        return Ok(());
    }
    let root = PathBuf::from(std::env::var_os("HYDRA_TEST_GUEST_DIR").unwrap());
    let script = |name: &str, source: &str| -> Result<PathBuf> {
        let path = root.join(name);
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{source}"))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        Ok(path)
    };
    let git = script(
        "mock-git",
        r#"
case "$*" in
  *" archive --prefix=product/ "*) echo product ;;
  *" archive "*) echo archive ;;
  *" ls-tree "*" -- product") printf "160000 commit %40s\tproduct\n" "" | tr " " d | sed "s/^160000dcommitd/160000 commit /" ;;
  *" ls-tree "*) exit 0 ;;
  *" show "*) for c in c b a; do printf "%40s " "" | tr " " $c | cut -c1-40 | tr "\n" " "; done ;;
  *" fetch "*|*" merge-base "*|"init --bare "*) exit 0 ;;
  *) exit 9 ;;
esac
"#,
    )?;
    script(
        "wsl.exe",
        r#"
case "$*" in
  *"/usr/bin/systemctl stop hydra-"*)
    test ! -e "$HYDRA_TEST_GUEST_DIR/unreachable" || exit 1
    touch "$HYDRA_TEST_GUEST_DIR/stopped"
    exit 0 ;;
  *"/usr/bin/systemctl show "*) exit 1 ;;
esac
test "$1" = "-d" && test "$2" = "guest"
printf '%s\n' "$@" | grep -qx -- "--uid=main"
printf '%s\n' "$@" | grep -qx -- "PrivateTmp=yes"
printf '%s\n' "$@" | grep -E "^(NoNewPrivileges|RuntimeMaxSec)=" > "$HYDRA_TEST_GUEST_DIR/unit"
cat > "$HYDRA_TEST_GUEST_DIR/input"
if test -e "$HYDRA_TEST_GUEST_DIR/live"; then
  cd "$HYDRA_TEST_GUEST_DIR"
  printf '%s\n' "$@" | sed -n '/^BASH_ENV=/p' | bash -s build
fi
echo received
test ! -e "$HYDRA_TEST_GUEST_DIR/shut-down" || exit 0
for last; do :; done
exit "$last"
"#,
    )?;
    let mut cfg = json!({"repositories":[{"id":42,"repo":"example/project","distro":"guest","lanes":["build"],"users":{"push":"main","pull_request":"pr"},"root":root,"git":git,"gh":git}]});
    let job = json!({"id":uuid::Uuid::new_v4().to_string(),"workflow":"test","event":"push","repoId":42,"repo":"example/project","lane":"build","sha":"a".repeat(40)});
    let marker = root.join("marker");
    let report = Arc::new(Mutex::new(json!({})));
    let run = |cfg: &Value| {
        repository(
            cfg,
            &job,
            &marker,
            &report,
            &Cancel::default(),
            Default::default(),
        )
    };
    fs::create_dir_all(root.join("tools/ci"))?;
    fs::write(
        root.join("tools/ci/run.sh"),
        "for i in {1..100}; do test -f live || exit 0; sleep 0.05; done; exit 1",
    )?;
    fs::write(root.join("live"), "")?;
    thread::scope(|scope| -> Result<()> {
        let task = scope.spawn(|| run(&cfg));
        let deadline = Instant::now() + Duration::from_secs(5);
        while report.lock().unwrap()["running"] != true {
            ensure!(
                !task.is_finished() && Instant::now() < deadline,
                "No lane evidence"
            );
            thread::sleep(Duration::from_millis(15));
        }
        fs::remove_file(root.join("live"))?;
        task.join().unwrap()
    })?;
    assert!(report.lock().unwrap().get("running").is_none());
    assert!(!s(&report.lock().unwrap()["log"]).contains('\0'));
    assert_eq!(report.lock().unwrap()["exit"], 0);
    assert!(s(&report.lock().unwrap()["log"]).contains("received"));
    assert!(run(&cfg).is_err());
    assert!(root.join("stopped").exists());
    // A stop-only offer after a restart cannot confirm a missing grant or
    // a disconnected guest. Retry on the lane thread until the unit stops.
    fs::remove_file(root.join("stopped"))?;
    let mut pending = job.clone();
    pending["status"] = json!("cancelling");
    pending["sourceId"] = pending["repoId"].take();
    let mut host = Host::default();
    let id = s(&pending["id"]);
    let mut runs = json!({});
    host.dispatch(&json!({}), &pending, &Value::Null, &marker, &mut runs[id]);
    let wait_for = |host: &Host, runs: &mut Value, key: &str| -> Result<()> {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            host.collect(runs);
            if runs[id][key].is_string() {
                return Ok(());
            }
            ensure!(Instant::now() < until, "Missing {key}");
            thread::sleep(Duration::from_millis(15));
        }
    };
    wait_for(&host, &mut runs, "log")?;
    assert!(runs[id]["error"].is_null());
    let mut host = Host::default();
    runs[id] = Value::Null;
    fs::write(root.join("unreachable"), "")?;
    host.dispatch(&cfg, &pending, &Value::Null, &marker, &mut runs[id]);
    wait_for(&host, &mut runs, "log")?;
    assert!(runs[id]["error"].is_null() && runs[id]["exit"].is_null());
    assert!(!root.join("stopped").exists());
    fs::remove_file(root.join("unreachable"))?;
    wait_for(&host, &mut runs, "error")?;
    assert_eq!(runs[id]["error"], "Cancelled");
    assert!(root.join("stopped").exists());
    // The same lane as a workflow job: its own limit, and sudo for main only.
    cfg["repositories"][0]["sudo"] = json!(true);
    let unit = || fs::read_to_string(root.join("unit"));
    assert_eq!(unit()?, "NoNewPrivileges=yes\nRuntimeMaxSec=1800\n");
    let mut step = job.clone();
    step["sourceId"] = step["repoId"].take();
    merge(&mut step, json!({"timeoutMinutes":45,"cpu":4,"ram":8}));
    let start = |cfg: &Value, step: &Value| {
        fs::remove_file(&marker)?;
        repository(
            cfg,
            step,
            &marker,
            &report,
            &Cancel::default(),
            Default::default(),
        )
    };
    start(&cfg, &step)?;
    assert_eq!(unit()?, "NoNewPrivileges=no\nRuntimeMaxSec=2700\n");
    // Another repository comes along only where the operator allows it for this event.
    let input = || fs::read_to_string(root.join("input"));
    assert_eq!(input()?, "archive\n");
    step["sources"] = json!({"product":{"repository":"example/other","revision":"d".repeat(40)}});
    let other = json!({"id":43,"repo":"example/other","root":root,"git":git,"gh":git});
    cfg["repositories"].as_array_mut().unwrap().push(other);
    assert!(start(&cfg, &step).is_err());
    cfg["repositories"][0]["sources"] = json!(["example/other"]);
    start(&cfg, &step)?;
    assert_eq!(input()?, "archive\nproduct\n");
    cfg["repositories"][0]["users"]["pull_request"] = json!("main");
    cfg["repositories"][0]["users"]["push"] = json!("other");
    merge(
        &mut step,
        json!({"event":"pull_request","number":1,"base":"b".repeat(40),"merge":"c".repeat(40)}),
    );
    assert!(start(&cfg, &step).is_err());
    cfg["repositories"][0]["pullRequestSources"] = json!(["example/other"]);
    start(&cfg, &step)?;
    // The submodule that this revision records.
    step["sources"]["product"]["revision"] = json!("submodule");
    start(&cfg, &step)?;
    assert_eq!(input()?, "archive\nproduct\n");
    step["sources"] = json!({"missing":{"repository":"example/other","revision":"submodule"}});
    assert!(start(&cfg, &step).is_err());
    step.as_object_mut().unwrap().remove("sources");
    start(&cfg, &step)?;
    assert_eq!(unit()?, "NoNewPrivileges=yes\nRuntimeMaxSec=2700\n");
    // A guest that shuts down under a lane exits with 0.
    fs::write(root.join("shut-down"), "")?;
    assert!(start(&cfg, &step).is_err());
    fs::remove_file(&marker)?;
    cfg["repositories"][0]["users"]["push"] = json!("root");
    assert!(run(&cfg).is_err());
    assert!(!marker.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn capacity_claim_is_shared_until_the_last_lane_finishes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let file = tmp.path().join("lock.sh");
    fs::write(
        &file,
        r#"echo held >> "$1"
echo ready
cat >/dev/null
echo released >> "$1"
"#,
    )?;
    let local = json!({"capacityCommand":["/bin/sh",file,tmp.path().join("lease")]});
    let job = json!({"workflow":"first"});
    let cancel = Cancel::default();
    let state = Arc::new(Mutex::new(None));
    let first = acquire(&local, &job, &cancel, state.clone())?;
    let second = acquire(&local, &job, &cancel, state.clone())?;
    // Another workflow waits for the last lane, and can be cancelled meanwhile.
    let next = |cancel: &Cancel| {
        let (local, cancel, state) = (local.clone(), cancel.clone(), state.clone());
        thread::spawn(move || {
            acquire(&local, &json!({"workflow":"other"}), &cancel, state).map(drop)
        })
    };
    let stopped = Cancel::default();
    let gives_up = next(&stopped);
    let waits = next(&cancel);
    thread::sleep(Duration::from_millis(400));
    assert!(!gives_up.is_finished() && !waits.is_finished());
    stopped.store(true, Ordering::Release);
    assert!(gives_up.join().unwrap().is_err());
    drop(first);
    assert_eq!(fs::read_to_string(tmp.path().join("lease"))?, "held\n");
    drop(second);
    waits.join().unwrap()?;
    assert_eq!(
        fs::read_to_string(tmp.path().join("lease"))?,
        "held\nreleased\n".repeat(2)
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_wait_for_capacity_can_be_cancelled() {
    let local = json!({"capacityCommand":["/bin/sleep","60"]});
    let cancel = Cancel::default();
    let stop = cancel.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        stop.store(true, Ordering::Release)
    });
    let start = Instant::now();
    assert!(acquire(
        &local,
        &json!({"workflow":"w"}),
        &cancel,
        Default::default()
    )
    .is_err());
    assert!(start.elapsed() < Duration::from_secs(20));
}
