// The downloaded executable installs itself. Data and configuration stay
// outside the replaceable program directory through upgrades and rollbacks.
mod checks;
pub(crate) mod docker;
mod service;
#[cfg(test)]
mod tests;

use crate::network::identity::{self, Provider};
use anyhow::{bail, ensure, Context, Result};
use checks::{Enrollment, Target};
use docker::Engine;
use serde_json::{json, Value};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

// Windows may briefly retain an image or directory handle after the worker exits.
fn update_files(mut change: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let started = std::time::Instant::now();
    loop {
        match change() {
            Err(e)
                if cfg!(windows)
                    && matches!(e.raw_os_error(), Some(5 | 32 | 33 | 145))
                    && started.elapsed() < Duration::from_secs(5) =>
            {
                thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

fn private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = fs::OpenOptions::new();
    file.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        file.mode(0o600);
    }
    file.open(path)?.write_all(bytes)?;
    Ok(())
}

fn private_dir(path: &Path) -> Result<()> {
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.recursive(true).create(path)?;
    Ok(())
}

struct Install {
    #[cfg(unix)]
    home: PathBuf,
    dir: PathBuf,
    source: PathBuf,
}

struct Lock(PathBuf);
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

// Keep OS and network effects at the edge, so tests never touch a login session.
trait Host {
    fn read(&self) -> Result<Enrollment>;
    fn engine(&self) -> Result<Engine>;
    fn prepare(&self, engine: &Engine, stage: &Path) -> Result<()>;
    fn service(&self, install: &Install, start: bool) -> Result<()>;
    fn pause(&self);
}
impl Host for Target {
    fn read(&self) -> Result<Enrollment> {
        checks::enrollment(self)
    }
    fn engine(&self) -> Result<Engine> {
        docker::engine()
    }
    fn prepare(&self, engine: &Engine, stage: &Path) -> Result<()> {
        checks::prepare(engine, &crate::proc::read_stdout)?;
        checks::stage_relay(self, engine, stage)
    }
    fn service(&self, install: &Install, start: bool) -> Result<()> {
        service::set(install, start)
    }
    fn pause(&self) {
        thread::sleep(Duration::from_millis(1500))
    }
}

/// What a worker that reports in says is wrong with it.
fn trouble(device: &Value) -> Option<&str> {
    ["error", "linuxError"]
        .iter()
        .find_map(|key| device[*key].as_str())
}

fn heartbeat(host: &impl Host, seen: u64) -> Result<Value> {
    for attempt in 0..20u32 {
        host.pause();
        let device = host.read()?.device;
        let trouble = trouble(&device);
        match scheduler::network::heartbeat_step(
            attempt,
            device["seen"].as_u64().unwrap_or_default(),
            seen,
            device["online"] == true && trouble.is_none(),
            trouble.is_some(),
        ) {
            scheduler::network::HbStep::Ok => return Ok(device),
            scheduler::network::HbStep::ErrRuntime => {
                bail!(
                    "Worker reported a runtime problem. Check Docker access at login: {}",
                    trouble.unwrap_or_default()
                )
            }
            scheduler::network::HbStep::ErrTimeout => {
                bail!("No new worker heartbeat. Check the login service and VPN")
            }
            scheduler::network::HbStep::Wait => {}
        }
    }
    bail!("No new worker heartbeat. Check the login service and VPN")
}

fn idle(state: &Enrollment, new: bool) -> Result<()> {
    if !scheduler::network::client_idle_ok(state.busy, new, state.device["online"] == true) {
        ensure!(
            !state.busy,
            "Wait for active jobs on this device to finish, then retry"
        );
        bail!("A worker is already online. Stop it before switching installations");
    }
    Ok(())
}

impl Install {
    fn new(home: PathBuf, source: PathBuf) -> Self {
        Self {
            dir: home.join(".hydra/client"),
            #[cfg(unix)]
            home,
            source,
        }
    }
    fn binary(&self) -> PathBuf {
        self.dir
            .join("current")
            .join(format!("hydra{}", env::consts::EXE_SUFFIX))
    }
    fn config(&self) -> PathBuf {
        self.dir.join("config-worker.json")
    }
    fn apply(
        &self,
        action: &str,
        previous: &Value,
        target: &Target,
        host: &impl Host,
    ) -> Result<()> {
        let new = previous.is_null();
        ensure!(
            new || previous["url"] == target.url && previous["node"] == target.node,
            "This client is pinned to a different hub. Existing configuration was preserved"
        );
        let state = host.read()?;
        let device = &state.device;
        let name = device["name"].as_str().unwrap_or("Device");
        if action == "status" {
            let online = device["online"] == true;
            println!(
                "{name} · {} · {}",
                if online { "online" } else { "offline" },
                target.url
            );
            ensure!(
                online,
                "No healthy heartbeat. Check your VPN, Docker and your login service"
            );
            if let Some(why) = trouble(device) {
                bail!("Containers unavailable on this device: {why}");
            }
            return Ok(());
        }
        idle(&state, new)?;
        private_dir(&self.dir)?;
        let lock = self.dir.join("install.lock");
        private_file(&lock, std::process::id().to_string().as_bytes()).with_context(|| {
            format!(
                "Check for another install or stale lock at {}",
                lock.display()
            )
        })?;
        let _lock = Lock(lock);
        if action == "uninstall" {
            host.service(self, false)?;
            println!(
                "Removed automatic startup. Preserved configuration and data at {}",
                self.dir.display()
            );
            return Ok(());
        }

        let current = self.dir.join("current");
        let old = self.dir.join("previous");
        ensure!(
            !old.try_exists()?,
            "Previous upgrade interrupted. Inspect {} before continuing",
            self.dir.display()
        );
        let upgrade = current.try_exists()?;
        ensure!(
            !upgrade || (!new && self.binary().is_file()),
            "Unrecognized client installation. Inspect {} before continuing",
            current.display()
        );
        let engine = host.engine()?;
        ensure!(
            new || previous["docker"] == engine.docker && previous["args"] == json!(engine.args),
            "Use the original Docker command and context. Existing configuration was preserved"
        );
        ensure!(
            matches!(
                (device["cpu"].as_u64(), device["ram"].as_u64()),
                (Some(cpu), Some(ram))
                    if scheduler::network::client_budget_fits(cpu, ram, engine.cores, engine.bytes)
            ),
            "Reduce the device budget on the hub to fit the Docker engine"
        );
        let stage = tempfile::Builder::new()
            .prefix("stage-")
            .tempdir_in(&self.dir)?;
        host.prepare(&engine, stage.path())?;
        let dest = stage.path().join(self.binary().file_name().unwrap());
        fs::copy(&self.source, &dest)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dest, fs::Permissions::from_mode(0o700))?;
        }
        let latest = host.read()?;
        idle(&latest, new)?;
        let data = self.dir.join("data");
        private_dir(&data)?;
        if new {
            let mut cfg = json!({"url":target.url,"node":target.node,"root":data,"docker":engine.docker,"args":engine.args});
            crate::util::merge_object(&mut cfg, target.network.clone());
            private_file(&self.config(), &serde_json::to_vec_pretty(&cfg)?)?;
        }
        if upgrade {
            host.service(self, false)?;
            if let Err(err) = update_files(|| fs::rename(&current, &old)) {
                host.service(self, true)
                    .context("Could not restart the existing worker")?;
                return Err(err.into());
            }
        }
        let result = (|| -> Result<Value> {
            let baseline = if upgrade { host.read()? } else { latest };
            idle(&baseline, false)?;
            fs::rename(stage.path(), &current)?;
            host.service(self, true)?;
            heartbeat(host, baseline.device["seen"].as_u64().unwrap_or_default())
        })();
        match result {
            Ok(online) => {
                if upgrade {
                    update_files(|| fs::remove_dir_all(&old))?;
                }
                println!(
                    "{name} online · {} CPU · {} GB · {}",
                    online["cpu"], online["ram"], target.url
                );
                Ok(())
            }
            Err(err) => {
                if current.try_exists()? {
                    host.service(self, false)
                        .context("Could not stop the new worker during rollback")?;
                    // Restore service before cleanup. Even a locked replacement
                    // executable must not prevent the old worker from restarting.
                    update_files(|| fs::rename(&current, stage.path()))
                        .context("Could not move the failed worker aside")?;
                }
                match scheduler::network::client_rollback(upgrade, new) {
                    scheduler::network::RollbackPlan::RestorePrevious => {
                        update_files(|| fs::rename(&old, &current))
                            .context("Could not restore the previous worker")?;
                        host.service(self, true)
                            .context("Could not restart the previous worker")?;
                    }
                    scheduler::network::RollbackPlan::CleanFresh => {
                        fs::remove_file(self.config())?;
                    }
                    scheduler::network::RollbackPlan::StopOnly => {}
                }
                if let Err(cleanup) = update_files(|| fs::remove_dir_all(stage.path())) {
                    return Err(err.context(format!("Could not remove staged worker: {cleanup}")));
                }
                Err(err)
            }
        }
    }
}

const USAGE: &str = "Usage: hydra client install HUB_IP [--provider tailscale|netbird|wireguard] [--interface NAME] [--key HUB_KEY] [--cli PATH] | status [HUB_IP] [--provider tailscale|netbird|wireguard] [--interface NAME] [--key HUB_KEY] [--cli PATH] | uninstall";

use crate::setup::{parse_enrollment, EnrollmentArgs};

fn parse_args(args: &[String]) -> Result<Option<EnrollmentArgs>> {
    let Some(parsed) = parse_enrollment(args, USAGE)? else {
        return Ok(None);
    };
    ensure!(parsed.os.is_none(), "{USAGE}");
    match parsed.action.as_str() {
        "install" if !parsed.value.is_empty() => (),
        "status" => (),
        "uninstall" if args.len() == 1 => (),
        _ => bail!("{USAGE}"),
    }
    Ok(Some(parsed))
}

fn resolve_identity(parsed: &EnrollmentArgs, previous: &Value) -> Result<(String, Value)> {
    let hub = if parsed.value.is_empty() {
        previous["url"]
            .as_str()
            .context("No packaged client is installed for this user")?
    } else {
        &parsed.value
    };
    if previous.is_null() {
        let provider = parsed.provider.unwrap_or(Provider::Tailscale);
        let mut cfg = json!({"network":{"provider":provider.as_str()}});
        if let Some(name) = &parsed.interface {
            cfg["network"]["interface"] = json!(name);
        }
        if let Some(cli) = &parsed.cli {
            cfg["network"]["cli"] = json!(cli);
        }
        if let Some(key) = &parsed.key {
            cfg["node"] = json!(key);
        }
        identity::provider_kind(&cfg)?;
        return Ok((hub.to_owned(), cfg));
    }
    let saved = identity::provider_kind(previous)?;
    ensure!(
        parsed.provider.is_none_or(|p| p == saved),
        "Network provider differs from the existing installation"
    );
    for (requested, pinned, field) in [
        (
            parsed.interface.as_deref(),
            previous["network"]["interface"].as_str(),
            "interface",
        ),
        (parsed.key.as_deref(), previous["node"].as_str(), "hub key"),
        (
            parsed.cli.as_deref(),
            identity::configured_cli(previous, saved)?.as_deref(),
            "CLI",
        ),
    ] {
        ensure!(
            requested.is_none() || requested == pinned,
            "Requested {field} differs from the existing installation"
        );
    }
    Ok((hub.to_owned(), previous.clone()))
}

pub fn run(args: &[String]) -> Result<()> {
    let Some(parsed) = parse_args(args)? else {
        println!("{USAGE}");
        return Ok(());
    };
    let install = Install::new(
        env::home_dir().context("Cannot locate home directory")?,
        env::current_exe()?,
    );
    let previous: Value = if install.config().try_exists()? {
        let cfg: Value = serde_json::from_slice(&fs::read(install.config())?)?;
        ensure!(cfg.is_object(), "Invalid client configuration");
        cfg
    } else {
        Value::Null
    };
    let (hub, identity) = resolve_identity(&parsed, &previous)?;
    let target = checks::connect(&hub, &identity, !previous.is_null())?;
    install.apply(&parsed.action, &previous, &target, &target)
}
