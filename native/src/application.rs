// The local operator defines the container. Only the worker can start it,
// after the hub has reserved the requested CPU and RAM for its exact ID.
use crate::{util::json_digest, worker::docker};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    time::{Duration, Instant},
};

/// Evidence from the worker's most recent complete container inventory.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ContainerState {
    /// A stopped intent eligible for a start grant.
    Created,
    /// Docker confirms the process is running.
    Running,
    /// A known container that cannot be started by a grant.
    Unavailable,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    name: String,
    image: String,
    cpu: u32,
    ram: u32,
    #[serde(default)]
    command: Vec<String>,
    port: Option<u16>,
    home: Option<String>,
    #[serde(rename = "homeVolume")]
    home_volume: Option<String>,
    #[serde(default)]
    stdin: bool,
}
impl Manifest {
    fn args(&self, id: &str) -> Result<Vec<String>> {
        ensure!(
            self.cpu > 0 && self.ram > 0 && !self.image.starts_with('-') && !self.image.is_empty(),
            "Invalid service resources or image"
        );
        ensure!(
            !self.name.is_empty()
                && self.name.len() <= 122
                && self
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "Invalid service name"
        );
        let mut args = vec![
            "create".into(),
            "--init".into(),
            format!("--name=hydra-{}", self.name),
            format!("--label=hydra.service={id}"),
            format!("--label=hydra.cpu={}", self.cpu),
            format!("--label=hydra.ram={}", self.ram),
            format!("--label=hydra.spec={}", json_digest(&json!(self))),
            format!("--cpus={}", self.cpu),
            format!("--memory={}g", self.ram),
            format!("--memory-swap={}g", self.ram),
            "--security-opt=no-new-privileges".into(),
            "--cap-drop=ALL".into(),
            "--pids-limit=768".into(),
            "--log-driver=none".into(),
            format!("--volume=hydra-w-{id}:/work:nocopy"),
            "--workdir=/work".into(),
        ];
        if let Some(port) = self.port {
            ensure!(port != 0, "Invalid port");
            args.push(format!("--publish=127.0.0.1:{port}:{port}"));
        }
        if let Some(target) = &self.home {
            ensure!(
                target.starts_with('/') && !target.contains(':'),
                "Expected a container path"
            );
            let default = format!("hydra-{}-home-{id}", self.name);
            let volume = self.home_volume.as_deref().unwrap_or(&default);
            ensure!(
                volume.starts_with("hydra-")
                    && !volume.starts_with("hydra-w-")
                    && volume
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
                "Invalid service home volume"
            );
            args.push(format!("--volume={volume}:{target}"));
        }
        if self.stdin {
            args.push("-i".into());
        }
        args.push(self.image.clone());
        args.extend(self.command.iter().cloned());
        Ok(args)
    }
}

pub fn run(args: &[String]) -> Result<()> {
    let [action, manifest, volume] = args else {
        bail!("hydra service start|inspect|stop MANIFEST VOLUME_UUID")
    };
    let id = uuid::Uuid::parse_str(volume)?.to_string();
    let spec: Manifest = serde_saphyr::from_slice(&fs::read(manifest)?)?;
    let cfg = json!({"docker":"docker","args":[]});
    apply(&cfg, action, &spec, &id)
}

fn apply(cfg: &Value, action: &str, spec: &Manifest, id: &str) -> Result<()> {
    let create = spec.args(id)?;
    let name = format!("hydra-{}", spec.name);
    let volume = format!("hydra-w-{id}");
    let labels: Value = serde_json::from_str(&docker(
        cfg,
        &["volume", "inspect", "-f", "{{json .Labels}}", &volume],
    )?)?;
    // The on-disk volume label is immutable on existing installations.
    ensure!(
        matches!(labels["hydra"].as_str(), Some("volume" | "workspace")),
        "Expected a Hydra volume"
    );
    let existing = docker(
        cfg,
        &[
            "ps",
            "-aq",
            "--no-trunc",
            "--filter",
            &format!("name=^/{name}$"),
        ],
    )?;
    if !existing.is_empty() {
        let state: Value = serde_json::from_str(&docker(
            cfg,
            &["inspect", "--format", "{{json .}}", &existing],
        )?)?;
        let labels = &state["Config"]["Labels"];
        ensure!(
            labels["hydra.service"] == id && state["Id"] == existing,
            "Service name belongs to another installation"
        );
        let running = state["State"]["Running"]
            .as_bool()
            .context("Missing container status")?;
        match action {
            "inspect" => println!(
                "{}",
                json!({"id":existing,"name":name,"volume":id,"running":running})
            ),
            "stop" => {
                if running {
                    docker(cfg, &["stop", &existing])?;
                }
                // A grant may have raced the stop. Remove only this immutable ID.
                docker(cfg, &["rm", "--force", &existing])?;
            }
            "start" => {
                ensure!(
                    labels["hydra.spec"] == json_digest(&json!(spec)),
                    "Service changed. Stop it before starting the new definition"
                );
                ensure!(
                    running || state["State"]["Status"] == "created",
                    "Service exited. Stop it before starting again"
                );
            }
            _ => bail!("Use start, inspect or stop"),
        }
    } else if action == "start" {
        docker(cfg, &create.iter().map(String::as_str).collect::<Vec<_>>())?;
    } else if action != "stop" {
        bail!("Service not installed")
    }
    Ok(())
}

/// A successful scan replaces the whole local inventory. A missing scan must
/// never look like an empty inventory, which would release live reservations.
#[derive(Default)]
pub(crate) struct Persistent {
    scan: Option<std::thread::JoinHandle<Result<Inventory>>>,
    latest: Option<Inventory>,
    discard_scan: bool,
}

// Normal Docker stats take two seconds. Stop lending idle CPU after five
// idle polling intervals, including time spent waiting for a slow Docker call.
const FRESHNESS: Duration = Duration::from_secs(10);

struct Inventory {
    started: Instant,
    services: Vec<Observed>,
}

#[derive(Serialize)]
struct Observed {
    id: String,
    name: String,
    volume: String,
    cpu: u32,
    ram: u32,
    state: ContainerState,
    usage: f64,
}

impl Persistent {
    // After a rejected heartbeat, obtain a fresh volume list without replaying
    // the rejected inventory. Let any in-flight scan finish before retrying.
    pub(crate) fn invalidate(&mut self) {
        self.latest = None;
        self.discard_scan = self.scan.is_some();
    }

    pub(crate) fn report(&mut self, report: &mut Value, engine_up: bool) {
        if !engine_up {
            self.invalidate();
            return;
        }
        if let Some(task) = self.scan.take_if(|task| task.is_finished()) {
            let result = task.join().ok().and_then(Result::ok);
            if !self.discard_scan {
                self.latest = result;
            }
            self.discard_scan = false;
        }
        self.latest.take_if(|s| s.started.elapsed() >= FRESHNESS);
        if let Some(latest) = &self.latest {
            report["persistent"] = json!(latest.services);
        }
    }

    pub(crate) fn reconcile(&mut self, cfg: &Value, offer: &Value) {
        if self.scan.is_some() {
            return;
        }
        // A Docker engine may also contain services owned by a different hub.
        // A partial or malformed list cannot prove any service was removed.
        let Some(volumes) = offer["volumes"].as_array().and_then(|rows| {
            rows.iter()
                .map(|row| {
                    let id = row["id"].as_str()?;
                    let canonical = uuid::Uuid::parse_str(id).ok()?.to_string();
                    (canonical == id).then_some(canonical)
                })
                .collect::<Option<Vec<_>>>()
        }) else {
            self.latest = None;
            return;
        };
        let grants = &offer["persistent"];
        // Only act on IDs we actually reported. Verify the ID and state again
        // in Docker before launching, in case the operator replaced a service.
        let approved: Vec<_> = self
            .latest
            .iter()
            .flat_map(|s| &s.services)
            .filter(|service| {
                service.state == ContainerState::Created
                    && crate::util::as_slice(grants)
                        .iter()
                        .any(|id| id == &service.id)
            })
            .map(|service| service.id.clone())
            .collect();
        let cfg = cfg.clone();
        self.scan = Some(std::thread::spawn(move || {
            Ok(Inventory {
                started: Instant::now(),
                services: scan(&cfg, &volumes, &approved)?,
            })
        }));
    }
}

const PS_FORMAT: &str = r#"{"id":{{json .ID}},"name":{{json .Names}},"state":{{json .State}},"volume":{{json (.Label "hydra.service")}},"cpu":{{json (.Label "hydra.cpu")}},"ram":{{json (.Label "hydra.ram")}}}"#;

fn parse_row(row: &str, volumes: &[String]) -> Result<Option<Observed>> {
    let raw: Value = serde_json::from_str(row).context("Incomplete Docker service inventory")?;
    let fields = raw
        .as_object()
        .context("Incomplete Docker service inventory")?;
    let volume = fields
        .get("volume")
        .and_then(Value::as_str)
        .context("Incomplete Docker service inventory")?;
    if !volumes.iter().any(|v| v == volume) {
        return Ok(None);
    }
    ensure!(fields.len() == 6, "Incomplete Docker service inventory");
    let field = |key| {
        fields
            .get(key)
            .and_then(Value::as_str)
            .context("Incomplete Docker service inventory")
    };
    let id = field("id")?;
    let name = field("name")?;
    let state = field("state")?;
    let cpu = field("cpu")?;
    let ram = field("ram")?;
    ensure!(
        crate::util::valid_hex_lower(id, 64)
            && name.starts_with("hydra-")
            && name.len() > "hydra-".len()
            && crate::util::valid_text(name, 128)
            && !name.bytes().any(|b| b.is_ascii_whitespace()),
        "Invalid Docker service identity"
    );
    ensure!(
        !state.is_empty() && !state.bytes().any(|b| b.is_ascii_whitespace()),
        "Invalid Docker service state"
    );
    let service = Observed {
        id: id.to_string(),
        volume: volume.to_string(),
        name: name.to_string(),
        cpu: cpu.parse()?,
        ram: ram.parse()?,
        state: match state {
            "created" => ContainerState::Created,
            "running" => ContainerState::Running,
            _ => ContainerState::Unavailable,
        },
        usage: 0.,
    };
    ensure!(service.cpu > 0 && service.ram > 0, "Invalid service budget");
    Ok(Some(service))
}

fn scan(cfg: &Value, volumes: &[String], approved: &[String]) -> Result<Vec<Observed>> {
    let rows = docker(
        cfg,
        &[
            "ps",
            "-a",
            "--no-trunc",
            "--filter",
            "label=hydra.service",
            "--format",
            PS_FORMAT,
        ],
    )?;
    let mut services: Vec<Observed> = Vec::new();
    for row in rows.lines() {
        let Some(service) = parse_row(row, volumes)? else {
            continue;
        };
        ensure!(
            !services.iter().any(|s| s.id == service.id),
            "Duplicate Docker service identity"
        );
        services.push(service);
    }
    for service in &mut services {
        // Docker gets restart authority only after the hub grants capacity.
        // An operator stop, an exited process or a stale grant cannot launch it.
        if service.state == ContainerState::Created
            && approved.iter().any(|grant| grant == &service.id)
        {
            if let Err(error) = docker(cfg, &["update", "--restart=unless-stopped", &service.id])
                .and_then(|_| docker(cfg, &["start", &service.id]))
            {
                eprintln!("Could not start service {}: {error:#}", service.name);
                service.state = ContainerState::Unavailable;
            }
        }
    }
    sample_usage(cfg, &mut services);
    Ok(services)
}

// Query all live services in a single slow Docker stats call off the poll path.
// Missing measurements are charged in full, never lent to another job.
fn sample_usage(cfg: &Value, services: &mut [Observed]) {
    let mut args = vec![
        "stats",
        "--no-stream",
        "--no-trunc",
        "--format",
        "{{.ID}} {{.CPUPerc}}",
    ];
    if !services.iter().any(|s| s.state == ContainerState::Running) {
        return;
    }
    for service in services
        .iter_mut()
        .filter(|s| s.state == ContainerState::Running)
    {
        service.usage = f64::from(service.cpu);
        args.push(service.id.as_str());
    }
    let Ok(rows) = docker(cfg, &args) else { return };
    for row in rows.lines() {
        let Some((id, usage)) = row.split_once(' ') else {
            continue;
        };
        let Some(usage) = usage
            .strip_suffix('%')
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|n| n.is_finite() && *n >= 0.)
        else {
            continue;
        };
        if let Some(service) = services
            .iter_mut()
            .find(|s| s.id == id && s.state == ContainerState::Running)
        {
            service.usage = (usage.round() / 100.).min(f64::from(service.cpu));
        }
    }
}

#[cfg(test)]
mod tests;
