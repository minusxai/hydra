// Device reconciliation. OS calls live here, lifecycle decisions live in scheduler.
mod containers;
mod executor;
mod host;
#[cfg(windows)]
pub use host::profile_monitor;
pub(crate) mod listener;
mod metrics;
mod observer;

use crate::{
    accelerator::Runtime,
    job::Kind,
    proc::{hide_window as hide, run_bounded},
    services::Services,
    util::{
        as_slice as list, as_str as s, merge_object as merge, now_ms as now, truthy as truth,
        valid_uuid as valid,
    },
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use wait_timeout::ChildExt;
pub const RUNNER_IMAGE: &str = "ghcr.io/actions/actions-runner:2.339.1";
pub const IMAGE: &str = "node:22.23.4-bookworm-slim";
fn strings(v: &Value) -> Result<Vec<&str>> {
    list(v)
        .iter()
        .map(|i| i.as_str().context("Expected string"))
        .collect()
}
fn tag(prefix: &str, id: &str) -> Result<String> {
    ensure!(valid(id), "Invalid assignment");
    Ok(format!("hydra-{prefix}-{id}"))
}
fn tail(text: &str, n: usize) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(n))..]
}
fn elapsed(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}
fn stamp(r: &mut Value, key: &str, t: Instant) {
    r["telemetry"][key] = json!(elapsed(t));
    r["telemetry"]["sampledAt"] = json!(now());
}
pub(crate) fn set_running(run: &mut Value, live: bool) {
    if live {
        run["running"] = json!(true);
    } else if let Some(fields) = run.as_object_mut() {
        fields.remove("running");
    }
}

// The workload shell emits a single NUL before any stdout. Consume it on
// the existing log thread. Unmarked streams remain ordinary log output.
pub(crate) fn guest_output(
    pipe: impl Read,
    started: Option<&std::sync::atomic::AtomicBool>,
) -> impl Read {
    use std::io::{BufRead, BufReader};
    let mut reader = BufReader::new(pipe);
    if let Some(started) = started {
        if reader.fill_buf().is_ok_and(|b| b.first() == Some(&0)) {
            reader.consume(1);
            started.store(true, std::sync::atomic::Ordering::Release);
        }
    }
    reader
}
const ASSIGNED: &[u8] = b"assigned";
const BUSY_RUNNER: &[u8] = b"assigned\nbusy";
fn claim(path: &Path) -> Result<()> {
    fs::File::create_new(path)?.write_all(ASSIGNED)?;
    Ok(())
}
// One owner may reconcile a root. Never unlink this file, including on exit.
// The OS releases the lock on crash, leaving the inode stable for restarts.
struct RootLock(fs::File);

impl Drop for RootLock {
    fn drop(&mut self) {
        // Close alone can race a concurrent fork before the child execs.
        // Explicitly release the lock on orderly shutdown.
        let _ = self.0.unlock();
    }
}

fn lock_root(root: &Path) -> Result<RootLock> {
    let file = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("worker.lock"))?;
    file.try_lock()
        .context("Cannot take exclusive ownership of the worker directory")?;
    Ok(RootLock(file))
}
pub fn command(cmd: &mut Command, stdin: Option<&[u8]>, seconds: u64) -> Result<Output> {
    run_bounded(cmd, stdin, Duration::from_secs(seconds), 16 * 1024 * 1024)
}
pub(crate) fn checked(out: Output) -> Result<String> {
    ensure!(
        out.status.success(),
        "Command failed: {}",
        crate::proc::first_line(&out.stderr)
    );
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}
fn engine(cfg: &Value) -> Result<Command> {
    let mut c = Command::new(s(&cfg["docker"]));
    c.args(strings(&cfg["args"])?);
    Ok(c)
}
pub fn docker(cfg: &Value, args: &[&str]) -> Result<String> {
    checked(command(engine(cfg)?.args(args), None, 25)?)
}
pub(crate) fn verify(cfg: &Value) -> Result<String> {
    use crate::network::identity;
    let provider = identity::provider_config(cfg)?;
    identity::verify_hub_peer(cfg, &identity::read_snapshot(&provider, 8)?)
}
/// How long to wait before the next look. A job that is being prepared or has ended
/// waits for each look, and one that runs for the look that sees its end.
fn pause(changing: bool, running: bool) -> Duration {
    Duration::from_millis(match (changing, running) {
        (true, _) => 250,
        (_, true) => 1000,
        _ => 2000,
    })
}
struct Worker {
    cfg: Value,
    root: PathBuf,
    runtime: Runtime,
    services: Option<Services>,
    runs: Value,
    tickets: Value,
    volumes: Value,
    cleaned: Value,
    executors: executor::Executors,
    metrics: metrics::Metrics,
    observer: observer::Observer,
    persistent: crate::application::Persistent,
}
pub fn run(cfg: Value) -> Result<()> {
    let root = PathBuf::from(cfg["root"].as_str().context("Worker directory required")?);
    let mut options = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        options.mode(0o700);
    }
    options.recursive(true).create(&root)?;
    let _owner = lock_root(&root)?;
    // A login daemon often starts with a minimal PATH. Use only absolute CLI
    // paths from the local installation, before spawning any worker threads.
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let tools = ["adapterExecutable", "docker", "tailscale", "netbird"]
        .into_iter()
        .map(|k| Path::new(s(&cfg[k])))
        .chain([Path::new(s(&cfg["network"]["cli"]))])
        .filter(|p| p.is_absolute())
        .filter_map(|p| p.parent().map(Path::to_owned));
    let paths = tools.chain(std::env::split_paths(&inherited));
    // LaunchAgents do not inherit the interactive Homebrew PATH used by gh.
    #[cfg(target_os = "macos")]
    let paths = paths.chain([
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ]);
    let path = std::env::join_paths(paths)?;
    std::env::set_var("PATH", path);
    let mut worker = Worker {
        root,
        runtime: Runtime::new(&cfg)?,
        services: if cfg["inferenceOnly"] == true {
            None
        } else {
            Some(Services::new(&cfg)?)
        },
        runs: json!({}),
        tickets: json!({}),
        volumes: json!({}),
        cleaned: json!({}),
        executors: executor::Executors::new(),
        metrics: metrics::Metrics::new(&cfg),
        observer: observer::Observer::new(&cfg),
        persistent: crate::application::Persistent::default(),
        cfg,
    };
    let mut last = String::new();
    loop {
        let looked = worker.poll();
        let trouble = match &looked {
            Ok(()) => worker
                .executors
                .docker_error()
                .unwrap_or_default()
                .to_owned(),
            Err(e) => format!("Waiting for the hub or runtime: {e:#}"),
        };
        if trouble != last && !trouble.is_empty() {
            eprintln!("{trouble}");
        }
        last = trouble;
        thread::sleep(pause(
            looked.is_ok() && worker.changing(),
            looked.is_ok() && !worker.runs.as_object().is_none_or(|r| r.is_empty()),
        ))
    }
}
impl Worker {
    fn changing(&self) -> bool {
        self.executors.docker_up() && self.services.as_ref().is_some_and(Services::busy)
            || self.executors.has_actionable_terminal(&self.runs)
    }
    fn poll(&mut self) -> Result<()> {
        let host = verify(&self.cfg)?;
        let cfg = &self.cfg;
        let mut report = self.runtime.report();
        report["executionVersion"] = json!(1);
        report["tickets"] = self.tickets.clone();
        if self.services.is_some() {
            report["volumeVersion"] = json!(1);
            self.executors.recover(cfg, &mut report);
            self.persistent
                .report(&mut report, self.executors.docker_up());
        }
        let profiles = self.root.join("profiles.json");
        let profiles: Value = if profiles.exists() {
            serde_json::from_slice(&fs::read(profiles)?)?
        } else {
            json!([])
        };
        merge(&mut report, self.metrics.report());
        merge(&mut report, self.observer.report());
        if let Some(ref mut manager) = self.services {
            report["cache"] = manager.report();
        }
        let mut extra = crate::services::capabilities(cfg);
        report["repositoryIds"] = extra["repositoryIds"].take();
        if let Some(map) = extra.as_object_mut() {
            map.remove("repositoryIds");
        }
        merge(&mut report["capabilities"], extra);
        if let Ok(Some(target)) = listener::Target::read(&self.root) {
            report["runner"] = json!(target.repo);
            report["runnerOs"] = json!(target.os);
        }
        self.executors.collect(&mut self.runs);
        self.metrics.collect(&mut self.runs);
        merge(
            &mut report,
            json!({"workflowVersion":1,"profiles":host::profiles(&profiles),"volumes":self.volumes,"cleaned":self.cleaned,
        "os":match std::env::consts::OS{"macos"=>"darwin","windows"=>"win32",os=>os},
        "arch":containers::arch(std::env::consts::ARCH)}),
        );
        report["runs"] = self.executors.observations(&mut self.runs, &self.runtime);
        let data = crate::post(
            &format!("{}/api/report", s(&cfg["url"]).trim_end_matches('/')),
            &report,
        )
        .inspect_err(|_| self.persistent.invalidate())?;
        self.cleaned = json!({});
        if self.services.is_none() {
            return self
                .runtime
                .sync(&json!({"jobs":[],"leases":data["leases"]}), &host);
        }
        let jobs = data["jobs"].as_array().context("Invalid hub response")?;
        self.tickets = jobs
            .iter()
            .filter_map(|job| {
                Some((
                    job["id"].as_str()?.to_owned(),
                    job["execution"].get("ticket")?.clone(),
                ))
            })
            .collect::<serde_json::Map<_, _>>()
            .into();
        let mut ctx = executor::ExecContext {
            cfg,
            profiles: &profiles,
            runtime: &mut self.runtime,
            services: self.services.as_mut().unwrap(),
            metrics: &mut self.metrics,
        };
        self.executors.sync_and_cleanup(
            &self.root,
            &mut ctx,
            jobs,
            &mut self.runs,
            &mut self.cleaned,
        )?;
        if let Err(e) = ctx.runtime.sync(&data, &host) {
            eprintln!("Retrying runtime cleanup: {e:#}")
        }
        if self.executors.docker_up() {
            if let Err(e) = ctx.services.sync(&data) {
                eprintln!("Retrying service cleanup: {e:#}")
            }
            self.persistent.reconcile(cfg, &data);
        }
        // The hub omits deleted volumes after committing our receipt.
        if let (Some(rows), Some(reports)) =
            (data["volumes"].as_array(), self.volumes.as_object_mut())
        {
            let active: HashSet<_> = rows.iter().filter_map(|w| w["id"].as_str()).collect();
            reports.retain(|id, _| active.contains(id.as_str()));
        }
        for w in list(&data["volumes"]) {
            if !self.executors.docker_up() {
                break;
            }
            let id = s(&w["id"]);
            if containers::volume(cfg, w, &mut self.volumes).is_err() {
                // An unreachable engine gives no evidence about this volume.
                if self.executors.mark_docker_lost(cfg) {
                    break;
                }
                self.volumes[id] =
                    json!({"error":"Docker could not initialize or remove this volume"});
            }
        }
        self.executors
            .dispatch_and_reconcile(&self.root, &mut ctx, jobs, &mut self.runs)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_worker_root_has_one_owner_until_release() -> Result<()> {
        let a = tempfile::tempdir()?;
        let b = tempfile::tempdir()?;
        let owner = lock_root(a.path())?;
        let _other = lock_root(b.path())?;
        assert!(lock_root(a.path()).is_err());
        drop(owner);
        lock_root(a.path())?;
        Ok(())
    }

    #[test]
    fn only_a_guest_start_prefix_is_evidence() {
        use std::sync::atomic::{AtomicBool, Ordering};
        for (input, expected, live) in [
            ("", "", false),
            ("setup\0log", "setup\0log", false),
            ("\0first\n", "first\n", true),
        ] {
            let started = AtomicBool::new(false);
            let mut log = String::new();
            guest_output(input.as_bytes(), Some(&started))
                .read_to_string(&mut log)
                .unwrap();
            assert_eq!(log, expected);
            assert_eq!(started.load(Ordering::Acquire), live);
        }
    }

    #[test]
    fn a_job_that_changes_is_looked_at_soonest() {
        assert!(pause(true, true) < pause(false, true));
        assert!(pause(false, true) < pause(false, false));
        assert_eq!(pause(true, false), pause(true, true));
    }
}
