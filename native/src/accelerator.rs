// Model leases and disposable macOS jobs run independently of worker heartbeats.
mod cuda;
mod inventory;
mod llama;
pub(crate) mod service;
pub(crate) mod tart;
pub(crate) mod transport;

pub use llama::llama_monitor;
pub use transport::{attach_service, sidecar, Relay};

use crate::worker::{command, docker, IMAGE};
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

type Shared = Arc<Mutex<Value>>;
type Cancel = Arc<AtomicBool>;
fn string(v: &Value) -> Result<&str> {
    v.as_str().context("Expected a string")
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn matches(pattern: &str, s: &str) -> bool {
    Regex::new(pattern).unwrap().is_match(s)
}
fn stopped(cancel: &Cancel) -> bool {
    cancel.load(Ordering::Acquire)
}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Default)]
struct Activity {
    cancel: Cancel,
    report: Shared,
}
impl Activity {
    fn cancel(&self) {
        self.cancel.store(true, Ordering::Release)
    }
}
impl Drop for Activity {
    fn drop(&mut self) {
        self.cancel()
    }
}

#[derive(Default)]
struct Inventory {
    reported: Value,
    flags: Option<(Instant, Vec<String>)>,
    refreshed: Option<Instant>,
    scanning: bool,
    recovered: bool,
}

pub struct Runtime {
    cfg: Value,
    inventory: Arc<Mutex<Inventory>>,
    leases: HashMap<String, (Activity, thread::JoinHandle<()>)>,
    tasks: HashMap<String, Activity>,
    last_contact: Arc<Mutex<Instant>>,
}

impl Runtime {
    pub fn new(cfg: &Value) -> Result<Self> {
        let runtime = Self {
            cfg: cfg.clone(),
            inventory: Default::default(),
            leases: Default::default(),
            tasks: Default::default(),
            last_contact: Arc::new(Mutex::new(Instant::now())),
        };
        runtime.refresh();
        Ok(runtime)
    }

    fn refresh(&self) {
        let mut inv = self.inventory.lock().unwrap();
        if inv.scanning || inv.refreshed.is_some_and(|t| t.elapsed().as_secs() < 15) {
            return;
        }
        inv.scanning = true;
        let recovered = inv.recovered;
        let prior = inv.flags.clone();
        let state = self.inventory.clone();
        let cfg = self.cfg.clone();
        thread::spawn(move || {
            // Try again at each scan until the guests an earlier worker left are gone.
            let recovered = recovered
                || tart::recover(&cfg)
                    .inspect_err(|e| eprintln!("macOS guest recovery failed: {e:#}"))
                    .is_ok();
            let tart = if recovered {
                tart::probe(&cfg).unwrap_or_default()
            } else {
                Value::Null
            };
            let accelerator = inventory::probe(&cfg).unwrap_or_default();
            let flags = match scheduler::worker::cuda_cache_step(
                accelerator["gpu"] == "cuda",
                prior.is_some(),
                prior.as_ref().map_or(0, |(t, _)| t.elapsed().as_secs()),
            ) {
                scheduler::worker::CudaStep::Clear => None,
                scheduler::worker::CudaStep::Reuse => prior,
                scheduler::worker::CudaStep::Probe => {
                    cuda::probe(&cfg).ok().map(|flags| (Instant::now(), flags))
                }
            };
            *state.lock().unwrap() = Inventory {
                reported: json!({"version":2,"transport":transport::available(),"accelerator":accelerator,"tart":tart,"cudaDocker":flags.is_some()}),
                flags,
                refreshed: Some(Instant::now()),
                scanning: false,
                recovered,
            };
        });
    }

    pub fn report(&mut self) -> Value {
        self.refresh();
        let mut services = json!({});
        self.leases.retain(|id, (lease, task)| {
            // Absence acknowledges cleanup to the hub. Revoke the endpoint
            // immediately, but keep the reservation while serve() shuts down.
            if stopped(&lease.cancel) {
                if task.is_finished() {
                    return false;
                }
                services[id] = json!({});
            } else {
                services[id] = lease.report.lock().unwrap().clone();
            }
            true
        });
        let inv = self.inventory.lock().unwrap();
        let caps = if inv.reported.is_null() {
            json!({"version":2,"transport":transport::available(),"accelerator":null,"tart":null,"cudaDocker":false})
        } else {
            inv.reported.clone()
        };
        json!({"capabilities":caps,"serviceReports":services})
    }

    pub fn sync(&mut self, data: &Value, host: &str) -> Result<()> {
        *self.last_contact.lock().unwrap() = Instant::now();
        let requested = items(&data["leases"]);
        for (id, (lease, _)) in &self.leases {
            if !requested.iter().any(|l| l["id"] == *id) {
                lease.cancel();
            }
        }
        for l in requested {
            let id = string(&l["id"])?;
            if self.leases.contains_key(id) {
                continue;
            }
            let lease = Activity::default();
            *lease.report.lock().unwrap() = json!({});
            let (report, cancel, contact) = (
                lease.report.clone(),
                lease.cancel.clone(),
                self.last_contact.clone(),
            );
            let (cfg, spec, host) = (self.cfg.clone(), l["spec"].clone(), host.to_owned());
            let task = thread::spawn(move || {
                let expired = || {
                    let age_ms = contact
                        .lock()
                        .unwrap()
                        .elapsed()
                        .as_millis()
                        .min(u32::MAX as u128) as u32;
                    stopped(&cancel) || scheduler::expired(true, age_ms)
                };
                let _ = llama::serve(&cfg, &spec, &host, &report, expired);
                *report.lock().unwrap() = json!({"error":true});
            });
            self.leases.insert(id.to_owned(), (lease, task));
        }
        self.tasks.retain(|id, task| {
            let job = items(&data["jobs"]).iter().find(|j| j["id"] == *id);
            if job.is_some_and(|j| j["status"] == "cancelling") {
                task.cancel()
            }
            job.is_some()
        });
        Ok(())
    }

    pub fn check_gpu(&mut self, job: &Value) -> Result<Vec<String>> {
        let flags = self
            .inventory
            .lock()
            .unwrap()
            .flags
            .clone()
            .context("CUDA unavailable")?;
        let device = inventory::device(&self.cfg)?;
        let memory = job["requires"]["gpuMemory"]
            .as_u64()
            .context("Missing GPU budget")?;
        match scheduler::worker::gpu_start_step(
            true,
            device["gpu"] == "cuda",
            memory,
            device["freeGpuMemory"].as_u64().unwrap_or(0),
            flags.0.elapsed().as_secs(),
        ) {
            scheduler::worker::GpuStart::Deny => {
                anyhow::bail!("Insufficient available GPU memory")
            }
            scheduler::worker::GpuStart::Reuse => Ok(flags.1),
            scheduler::worker::GpuStart::Reprobe => cuda::probe(&self.cfg),
        }
    }

    pub(crate) fn tart_running(&self, id: &str) -> bool {
        self.tasks.get(id).is_some_and(|task| {
            !stopped(&task.cancel) && task.report.lock().is_ok_and(|r| r["running"] == true)
        })
    }

    pub fn tart(&mut self, job: &Value, result: &mut Value, marker: &Path) -> Result<()> {
        let id = string(&job["id"])?;
        let has_task = self.tasks.contains_key(id);
        let cancelling = job["status"] == "cancelling";
        let marked = !has_task && marker.try_exists()?;
        // A previous worker's guest may still be running even after the hub
        // asks to cancel it. Never acknowledge that stop before recovery.
        let recovered = if self.cfg["tart"].is_null() {
            !marked
        } else {
            self.inventory.lock().unwrap().recovered
        };
        match scheduler::worker::tart_reconcile(has_task, cancelling, marked, recovered) {
            scheduler::worker::TartAction::PollRunning => {
                let task = self.tasks.get(id).unwrap();
                if cancelling {
                    task.cancel()
                }
                let data = task.report.lock().unwrap();
                if let Some(fields) = data.as_object() {
                    for (k, v) in fields {
                        if k != "running" {
                            result[k] = v.clone()
                        }
                    }
                }
                return Ok(());
            }
            scheduler::worker::TartAction::CancelImmediate => {
                result["exit"] = json!(137);
                return Ok(());
            }
            scheduler::worker::TartAction::InterruptMarked => {
                result["error"] = json!("Interrupted assignment. Verify before retrying.");
                return Ok(());
            }
            scheduler::worker::TartAction::WaitRecovery => {
                result["log"] = if self.cfg["tart"].is_null() {
                    json!("Restore this worker's Tart configuration to verify guest cleanup\n")
                } else {
                    json!("Removing guests of the previous worker\n")
                };
                return Ok(());
            }
            scheduler::worker::TartAction::Spawn => {}
        }
        let task = Activity::default();
        let (cfg, job, marker) = (self.cfg.clone(), job.clone(), marker.to_owned());
        let (report, cancel) = (task.report.clone(), task.cancel.clone());
        let log = if job["checkout"] == true {
            "Staging verified source"
        } else {
            "Starting disposable macOS guest\n"
        };
        result["log"] = json!(log);
        *report.lock().unwrap() = json!({"log":log});
        thread::spawn(move || {
            let outcome = tart::run(&cfg, &job, &marker, &report, &cancel);
            let mut data = report.lock().unwrap();
            if stopped(&cancel) {
                data["exit"] = json!(137)
            } else if let Ok(code) = outcome {
                data["exit"] = json!(code)
            } else {
                data["error"] = json!("Could not prepare the verified source or disposable guest")
            }
        });
        self.tasks.insert(id.to_owned(), task);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for_service_exit(runtime: &Runtime) {
        let (_, task) = &runtime.leases["model"];
        let deadline = Instant::now() + Duration::from_secs(5);
        while !task.is_finished() {
            assert!(Instant::now() < deadline, "service thread did not exit");
            thread::yield_now();
        }
    }

    #[test]
    fn failed_service_reports_error_until_withdrawn() -> Result<()> {
        let mut runtime = Runtime::new(&json!({}))?;
        let offered = json!({"leases":[{"id":"model"}]});
        // An invalid host fails before preflight or process creation.
        runtime.sync(&offered, "")?;
        wait_for_service_exit(&runtime);
        let failed = json!({"model":{"error":true}});
        assert_eq!(runtime.report()["serviceReports"], failed);
        runtime.sync(&offered, "")?;
        assert_eq!(runtime.report()["serviceReports"], failed);
        runtime.sync(&json!({"leases":[]}), "")?;
        assert_eq!(runtime.report()["serviceReports"], json!({}));
        Ok(())
    }

    #[test]
    fn stopping_service_hides_endpoint_and_acknowledges_only_after_cleanup() -> Result<()> {
        let mut runtime = Runtime::new(&json!({}))?;
        let lease = Activity::default();
        *lease.report.lock().unwrap() = json!({"endpoint":{"port":1234}});
        let cancel = lease.cancel.clone();
        // Hold the service thread open until two heartbeats have observed teardown.
        let (finish, cleanup) = std::sync::mpsc::channel();
        let task = thread::spawn(move || {
            let _ = cleanup.recv();
        });
        runtime.leases.insert("model".to_owned(), (lease, task));
        let offered = json!({"leases":[{"id":"model"}]});
        runtime.sync(&offered, "")?;
        assert!(!stopped(&cancel));
        assert_eq!(
            runtime.report()["serviceReports"]["model"]["endpoint"]["port"],
            1234
        );
        for _ in 0..2 {
            runtime.sync(&json!({"leases":[]}), "")?;
            assert!(stopped(&cancel));
            assert_eq!(runtime.report()["serviceReports"], json!({"model":{}}));
        }
        finish.send(())?;
        wait_for_service_exit(&runtime);
        assert_eq!(runtime.report()["serviceReports"], json!({}));
        assert!(runtime.leases.is_empty());
        Ok(())
    }
}
