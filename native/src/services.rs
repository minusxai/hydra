// Docker service, source and cache preparation run off the worker heartbeat.
// The live assignment list is authoritative for cleanup and cancellation.
mod cache;
mod image;
mod network;
mod source;
#[cfg(test)]
mod tests;

use crate::{
    proc::hide_window,
    util::{
        as_slice as arr, as_str as s, json_digest as digest, now_ms as now, valid_uuid as uuid,
    },
    worker::{checked, command, IMAGE},
};
use anyhow::{bail, ensure, Context, Result};
pub(crate) use image::trust;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
pub use source::{capabilities, mounts, stage_guest, start_secret, verified_revision};
use std::{
    collections::{HashMap, HashSet},
    fs,
    process::{Command, Stdio},
    sync::{Arc, Mutex, RwLock},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use uuid::Uuid;

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}
fn matches(pattern: &str, value: &str) -> bool {
    regex::Regex::new(pattern).unwrap().is_match(value)
}
fn overlap(a: &str, b: &str) -> bool {
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
}
fn docker_command(cfg: &Value) -> Command {
    let mut cmd = Command::new(s(&cfg["docker"]));
    hide_window(&mut cmd);
    cmd.args(arr(&cfg["args"]).iter().map(s));
    cmd
}
/// How long one Docker call may take here. On a disk that another job keeps busy
/// it can block for minutes, and giving up would fail a job that did nothing wrong.
const DOCKER_LIMIT: u64 = 300;
fn docker(cfg: &Value, args: &[&str]) -> Result<String> {
    checked(command(docker_command(cfg).args(args), None, DOCKER_LIMIT)?)
}
// An older hub may still send the previous mount field. Never interpret
// a persistent command as permission to use a scratch directory.
fn validate_job_volume(j: &Value) -> Result<()> {
    ensure!(
        !crate::util::truthy(&j["workspace"]),
        "Upgrade the hub before running volume jobs"
    );
    if !j["volume"].is_null() {
        ensure!(
            Uuid::parse_str(s(&j["volume"])).is_ok_and(|id| id.to_string() == j["volume"])
                && !crate::util::truthy(&j["workflow"])
                && j["checkout"] != true
                && arr(&j["caches"]).is_empty(),
            "Invalid job volume"
        );
    }
    Ok(())
}

#[test]
fn volume_jobs_cannot_fall_back_to_a_temporary_directory() {
    assert!(validate_job_volume(&json!({"workspace":Uuid::new_v4().to_string()})).is_err());
    assert!(validate_job_volume(&json!({"volume":false})).is_err());
    assert!(validate_job_volume(&json!({"volume":"-".repeat(36)})).is_err());
    assert!(validate_job_volume(&json!({"workspace":""})).is_ok());
    assert!(validate_job_volume(&json!({"volume":Uuid::new_v4().to_string()})).is_ok());
}

struct ContextData {
    cfg: Value,
    label: String,
    current: Mutex<Value>,
    gate: RwLock<()>,
    network: Mutex<network::Manager>,
    cache: Mutex<Option<cache::Store>>,
    /// The built image each job uses, by job.
    images: Mutex<HashMap<String, String>>,
}
impl ContextData {
    /// Prepare a job, or say `None` when the engine went away meanwhile. That is
    /// no fault of the job, and nothing of it has run, so it can start over.
    fn attempt(&self, j: &Value) -> Result<Option<Prepared>> {
        match self.prepare(j) {
            Ok(prepared) => Ok(Some(prepared)),
            Err(e) if self.active(j) => {
                let up = docker(&self.cfg, &["info", "--format", "{{.ID}}"]).is_ok();
                if up {
                    Err(e)
                } else {
                    Ok(None)
                }
            }
            Err(e) => Err(e),
        }
    }
    fn active(&self, j: &Value) -> bool {
        arr(&self.current.lock().unwrap()["jobs"])
            .iter()
            .any(|v| v["id"] == j["id"] && v["status"] != "cancelling")
    }
    fn sweep(&self) -> Result<()> {
        let _guard = self.gate.write().unwrap();
        let data = self.current.lock().unwrap().clone();
        let jobs = arr(&data["jobs"]);
        self.network.lock().unwrap().sweep(self, jobs)?;
        source::sweep(&self.cfg, jobs, &self.label)?;
        if let Some(cache) = self.cache.lock().unwrap().as_mut() {
            cache.maintain(self, jobs, &data["cachePolicy"])?
        }
        Ok(())
    }
    fn prepare(&self, j: &Value) -> Result<Prepared> {
        let mut prep = Prepared::default();
        let cfg = &self.cfg;
        let id = s(&j["id"]);
        ensure!(uuid(id), "Invalid job");
        validate_job_volume(j)?;
        let mut args = vec![];
        if !s(&j["workflow"]).is_empty() {
            args.extend(["--label".into(), self.label.clone()])
        }
        // A build can take minutes. Finish it before holding anything others wait for.
        let start = Instant::now();
        let (built, revision) = image::ensure(self, j)?.unzip();
        if built.is_some() {
            prep.metrics["imageMs"] = json!(start.elapsed().as_millis());
        }
        let runtime = source::runtime(cfg, j, built.as_deref())?;
        let defs = network::definitions(j)?;
        if !s(&j["executionArch"]).is_empty() || !defs.is_empty() {
            let start = Instant::now();
            if let Some(reason) =
                network::preflight(cfg, j, &defs, built.as_deref(), &mut prep.metrics)?
            {
                prep.incompatible = Some(reason);
                return Ok(prep);
            }
            prep.metrics["preflightMs"] = json!(start.elapsed().as_millis());
        }
        // Plain commands have no labelled service resources. They can proceed
        // even when a slow workflow cleanup is waiting on the Docker engine.
        let _guard = (!s(&j["workflow"]).is_empty()).then(|| self.gate.read().unwrap());
        ensure!(self.active(j), "Cancelled");
        let mut work = None;
        if j["checkout"] == true {
            let start = Instant::now();
            // A pull request's merge ref may have moved since its image was
            // looked up, while that commit is still the one to test.
            let revision = match revision {
                Some(verified) => verified,
                None => verified_revision(source::repository(cfg, j)?, j)?,
            };
            if let Some(files) = source::changed_files(cfg, j, &revision)? {
                args.extend(["-e".into(), format!("HYDRA_CHANGED_FILES={files}")]);
            }
            work = Some(source::stage_linux(cfg, j, &self.label, &revision)?);
            prep.metrics["stagingMs"] = json!(start.elapsed().as_millis());
        }
        let has_secrets = !j["secrets"].is_null();
        let mut cmd = s(&j["command"]).to_owned();
        let grant_net = if has_secrets {
            let (net, flags, script) = source::secret_runtime(cfg, j)?;
            args.extend(flags);
            cmd = script;
            net == "bridge"
        } else {
            false
        };
        let network =
            match scheduler::services::select_network(has_secrets, grant_net, !defs.is_empty()) {
                scheduler::services::NetMode::None => "none".to_string(),
                scheduler::services::NetMode::Bridge => "bridge".to_string(),
                scheduler::services::NetMode::JobPrivate => {
                    let start = Instant::now();
                    let net = network::prepare(self, j, &defs)?;
                    prep.metrics["servicesMs"] = json!(start.elapsed().as_millis());
                    net
                }
            };
        let mut mount = match scheduler::services::select_workdir(
            !arr(&j["caches"]).is_empty(),
            work.is_some(),
            !s(&j["volume"]).is_empty(),
        ) {
            scheduler::services::WorkdirMode::CacheRestore => {
                let start = Instant::now();
                let cached = self
                    .cache
                    .lock()
                    .unwrap()
                    .as_mut()
                    .context("Cache unavailable")?
                    .restore(self, j, work)?;
                let flags = cached.mount();
                prep.cached = Some(cached);
                prep.metrics["cacheRestoreMs"] = json!(start.elapsed().as_millis());
                flags
            }
            scheduler::services::WorkdirMode::Checkout => {
                let volume = work.unwrap();
                strings(&["-v", &format!("{volume}:/work:nocopy")])
            }
            scheduler::services::WorkdirMode::Volume => {
                let w = s(&j["volume"]);
                ensure!(uuid(w), "Invalid volume");
                strings(&["-v", &format!("hydra-w-{w}:/work:nocopy")])
            }
            scheduler::services::WorkdirMode::Tmpfs => {
                strings(&["--tmpfs", "/work:rw,exec,size=1g,uid=1000,gid=1000"])
            }
        };
        mount.extend(source::docker_mounts(cfg, &j["volumes"])?);
        prep.value =
            json!({"network":network,"mount":mount,"args":args,"runtime":runtime,"command":cmd});
        Ok(prep)
    }
}
#[derive(Default)]
struct Prepared {
    value: Value,
    metrics: Value,
    incompatible: Option<String>,
    cached: Option<cache::Restore>,
}
enum Task {
    Starting(JoinHandle<Result<Option<Prepared>>>),
    Ready(Box<Prepared>),
    Saving(JoinHandle<(Vec<Value>, Result<()>, u128)>),
}
pub struct Services {
    ctx: Arc<ContextData>,
    tasks: HashMap<String, Task>,
    cleanup: Option<JoinHandle<Result<()>>>,
    last: Value,
    next: i64,
    view: Value,
}
impl Services {
    pub fn new(cfg: &Value) -> Result<Self> {
        let root = std::path::absolute(s(&cfg["root"]))?;
        let owner = digest(&json!([cfg["node"], root]));
        let cache = cache::Store::open(&root, &owner).ok();
        let ctx = ContextData {
            cfg: cfg.clone(),
            label: format!("hydra.worker={owner}"),
            current: Mutex::new(Value::Null),
            gate: RwLock::new(()),
            network: Default::default(),
            cache: Mutex::new(cache),
            images: Default::default(),
        };
        Ok(Self {
            ctx: Arc::new(ctx),
            tasks: HashMap::new(),
            cleanup: None,
            last: Value::Null,
            next: 0,
            view: Value::Null,
        })
    }
    // Actions listeners require outbound access but must not share docker0 or
    // the internal-only bridges used for declared services. Let Docker choose
    // the subnet from its available pool on this engine.
    pub(crate) fn runner_bridge(
        &self,
        job: &Value,
    ) -> impl FnOnce() -> Result<(String, String)> + Send + 'static {
        let ctx = self.ctx.clone();
        let job = job.clone();
        move || {
            let j = &job;
            let _guard = ctx.gate.read().unwrap();
            ensure!(
                ctx.active(j) && uuid(s(&j["id"])) && j["runner"].is_string(),
                "Invalid listener"
            );
            let net = network::bridge(j);
            docker(
                &ctx.cfg,
                &[
                    "network", "create", "--driver", "bridge", "--label", &ctx.label, &net,
                ],
            )?;
            Ok((net, ctx.label.clone()))
        }
    }
    /// Whether a job is being prepared or its cache saved.
    pub fn busy(&self) -> bool {
        self.tasks
            .values()
            .any(|t| matches!(t, Task::Starting(_) | Task::Saving(_)))
    }
    pub fn report(&mut self) -> Value {
        if let Ok(cache) = self.ctx.cache.try_lock() {
            self.view = cache
                .as_ref()
                .map(cache::Store::report)
                .unwrap_or(Value::Null);
        }
        self.view.clone()
    }
    pub fn sync(&mut self, data: &Value) -> Result<()> {
        let jobs = arr(&data["jobs"]);
        let ids: Vec<_> = jobs.iter().map(|j| (&j["id"], &j["status"])).collect();
        let signature = json!([ids, data["cachePolicy"]]);
        self.tasks
            .retain(|id, _| jobs.iter().any(|j| j["id"] == id.as_str()));
        *self.ctx.current.lock().unwrap() = data.clone();
        if let Some(task) = self.cleanup.take() {
            if !task.is_finished() {
                self.cleanup = Some(task);
                return Ok(());
            }
            let swept = task.join();
            if let Ok(Err(e)) = &swept {
                eprintln!("Retrying service cleanup: {e:#}");
            }
            if !matches!(swept, Ok(Ok(()))) {
                self.next = 0;
            }
        }
        if self.last != signature || now() >= self.next {
            self.last = signature;
            self.next = now() + 300000;
            let ctx = self.ctx.clone();
            self.cleanup = Some(thread::spawn(move || ctx.sweep()));
        }
        Ok(())
    }
    pub fn prepare(&mut self, j: &Value, r: &mut Value) -> Result<Option<Value>> {
        let id = s(&j["id"]).to_owned();
        if !self.tasks.contains_key(&id) {
            let ctx = self.ctx.clone();
            let job = j.clone();
            if s(&j["workflow"]).is_empty()
                && j["executionArch"].is_null()
                && j["checkout"] != true
                && j["secrets"].is_null()
                && arr(&j["caches"]).is_empty()
            {
                return Ok(Some(ctx.prepare(j)?.value));
            }
            r["log"] = json!("Preparing workflow runtime");
            self.tasks.insert(
                id.clone(),
                Task::Starting(thread::spawn(move || ctx.attempt(&job))),
            );
        }
        if matches!(self.tasks.get(&id),Some(Task::Starting(handle)) if handle.is_finished()) {
            let Some(Task::Starting(task)) = self.tasks.remove(&id) else {
                unreachable!()
            };
            let prepared = match task.join() {
                Ok(Ok(Some(prepared))) => prepared,
                Ok(Ok(None)) => return Ok(None),
                failed => {
                    let why = match failed {
                        Ok(Err(e)) => format!("{e:#}"),
                        _ => "the worker hit a bug, see its log".into(),
                    };
                    r["error"] = json!(format!("Could not prepare the workflow: {why}"));
                    return Ok(None);
                }
            };
            if let Some(reason) = prepared.incompatible {
                r["incompatible"] = json!(reason);
                return Ok(None);
            }
            if let Some(c) = &prepared.cached {
                r["cacheResults"] = json!(c.results)
            }
            for (k, v) in prepared.metrics.as_object().into_iter().flatten() {
                r["telemetry"][k] = v.clone()
            }
            r["prepared"] = json!(true);
            self.tasks
                .insert(id.clone(), Task::Ready(Box::new(prepared)));
        }
        Ok(match self.tasks.get(&id) {
            Some(Task::Ready(p)) => Some(p.value.clone()),
            _ => None,
        })
    }
    pub fn finish(&mut self, j: &Value, r: &mut Value, exit: i64) -> Result<()> {
        let id = s(&j["id"]).to_owned();
        let existing = self.tasks.remove(&id);
        let (state, has_cache, save_done) = match &existing {
            None => (scheduler::services::PrepState::None, false, false),
            Some(Task::Starting(_)) => (scheduler::services::PrepState::Starting, false, false),
            Some(Task::Ready(p)) => (
                scheduler::services::PrepState::Ready,
                p.cached.is_some(),
                false,
            ),
            Some(Task::Saving(task)) => (
                scheduler::services::PrepState::Saving,
                true,
                task.is_finished(),
            ),
        };
        match scheduler::services::finish_step(state, has_cache, save_done) {
            scheduler::services::FinishAction::StartSave => {
                let Some(Task::Ready(p)) = existing else {
                    unreachable!()
                };
                let ctx = self.ctx.clone();
                let job = j.clone();
                let mut c = p.cached.unwrap();
                let task = thread::spawn(move || {
                    let start = Instant::now();
                    let _guard = ctx.gate.read().unwrap();
                    let mut cache = ctx.cache.lock().unwrap();
                    let saved = cache
                        .as_mut()
                        .context("The cache index is not ready")
                        .and_then(|store| store.finish(&ctx, &job, &mut c, exit));
                    (c.results, saved, start.elapsed().as_millis())
                });
                self.tasks.insert(id, Task::Saving(task));
            }
            scheduler::services::FinishAction::WaitSave => {
                if let Some(task) = existing {
                    self.tasks.insert(id, task);
                }
            }
            scheduler::services::FinishAction::EmitExit => {
                if let Some(Task::Saving(task)) = existing {
                    match task.join() {
                        Ok((results, saved, elapsed)) => {
                            r["cacheResults"] = json!(results);
                            r["telemetry"]["cacheSaveMs"] = json!(elapsed);
                            if let Err(e) = saved {
                                r["log"] = json!(format!(
                                    "{}\nCould not save workflow cache: {e:#}",
                                    s(&r["log"])
                                ))
                            }
                        }
                        Err(_) => r["log"] = json!("Could not save workflow cache"),
                    }
                }
                r["exit"] = json!(exit);
            }
        }
        Ok(())
    }
}
