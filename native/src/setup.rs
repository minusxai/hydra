// Local enrollment uses Tailscale node identities by default and optionally
// NetBird WireGuard public-key pinning. Only explicit watch, runner and
// webhook actions contact GitHub. No command enables public ingress.
use crate::{
    github::api,
    job::Os,
    network::identity::{
        self, DiscoveredPeer, DiscoverySnapshot, PeerTrust, Provider, ProviderConfig,
    },
    worker,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{fs, io::Write, path::Path, process::Command};

#[cfg(test)]
mod tests;
mod webhook;

const USAGE: &str = "hydra setup hub [--provider tailscale|netbird] [--cli PATH] | join HUB_IP [--provider tailscale|netbird] [--key PEER_KEY] [--cli PATH] | allow DEVICE_IP [--key PEER_KEY] | watch OWNER/REPO | runner OWNER/REPO [--os linux|macos|windows] | runner off | webhook OWNER/REPO";

#[derive(Debug, Clone, PartialEq, Eq)]
struct SetupArgs {
    action: String,
    os: Option<Os>,
    value: String,
    provider: Option<Provider>,
    key: Option<String>,
    cli: Option<String>,
}

fn parse_args(args: &[String]) -> Result<Option<SetupArgs>> {
    if args.is_empty() || matches!(args, [a] if a == "--help") {
        return Ok(None);
    }
    let mut os = None;
    let mut positional: Vec<&str> = Vec::new();
    let mut provider: Option<Provider> = None;
    let mut key: Option<String> = None;
    let mut cli: Option<String> = None;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if !arg.starts_with('-') {
            positional.push(arg);
            continue;
        }
        let (flag, value) = match arg.split_once('=') {
            Some((flag, value)) => (flag, value),
            None => (arg, args.next().unwrap_or_default()),
        };
        ensure!(
            !value.is_empty() && !value.starts_with("--"),
            "Missing value for {flag}"
        );
        match flag {
            "--os" if os.is_none() => {
                os = Some(
                    serde_json::from_value(json!(value.to_ascii_lowercase()))
                        .context("Expected --os linux, macos or windows")?,
                );
            }
            "--provider" if provider.is_none() => provider = Some(Provider::parse(value)?),
            "--key" if key.is_none() => key = Some(value.to_owned()),
            "--cli" if cli.is_none() => cli = Some(value.to_owned()),
            "--provider" | "--key" | "--cli" => bail!("Duplicate {flag} flag"),
            _ => bail!("{USAGE}"),
        }
    }

    let (action, value) = match positional.as_slice() {
        ["hub"] => ("hub", ""),
        [a, v] if matches!(*a, "join" | "allow" | "runner" | "watch" | "webhook") => (*a, *v),
        _ => bail!("{USAGE}"),
    };
    if key.is_some() {
        ensure!(
            matches!(action, "allow" | "join"),
            "--key is only valid with allow or join"
        );
    }
    ensure!(
        os.is_none() || (action == "runner" && value != "off"),
        "--os only applies when enabling a runner"
    );
    Ok(Some(SetupArgs {
        os,
        action: action.to_owned(),
        value: value.to_owned(),
        provider,
        key,
        cli,
    }))
}

fn resolve_setup_provider(base: &Path, parsed: &SetupArgs) -> Result<ProviderConfig> {
    let existing = match parsed.action.as_str() {
        "allow" => Some(read(&base.join("config-hub.json"))?),
        "watch" | "runner" | "webhook" => Some(read(&base.join("config-worker.json"))?),
        _ => None,
    };
    if let Some(cfg) = existing {
        let mut resolved = identity::provider_config(&cfg)?;
        if let Some(requested) = parsed.provider {
            ensure!(
                requested == resolved.provider,
                "Existing configuration uses {}, not {}",
                resolved.provider.as_str(),
                requested.as_str()
            );
        }
        if let Some(cli) = &parsed.cli {
            resolved.cli = cli.clone();
        }
        return Ok(resolved);
    }
    let provider = parsed.provider.unwrap_or(Provider::Tailscale);
    let cli = parsed
        .cli
        .clone()
        .unwrap_or_else(|| provider.as_str().to_owned());
    Ok(match provider {
        Provider::Tailscale => ProviderConfig::tailscale(cli),
        Provider::NetBird => ProviderConfig::netbird(cli, None),
    })
}

pub fn run(args: &[String]) -> Result<()> {
    let Some(parsed) = parse_args(args)? else {
        println!("{USAGE}");
        return Ok(());
    };
    let base = Path::new(".");
    let provider = resolve_setup_provider(base, &parsed)?;
    let snapshot = identity::read_snapshot(&provider, 15)?;
    if parsed.action == "runner" {
        return configure_runner(
            base,
            &parsed.value,
            parsed.os.unwrap_or(Os::Linux),
            snapshot.healthy,
        );
    }
    configure_with_snapshot(
        base,
        &snapshot,
        &provider,
        &parsed.action,
        &parsed.value,
        parsed.key.as_deref(),
    )
}

fn read(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(
        &fs::read(path).with_context(|| format!("Read {}", path.display()))?,
    )?)
}

// Keep local credentials private. New setups must never replace an existing file.
fn write(path: &Path, data: &[u8], replace: bool) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("Missing directory")?)?;
    file.write_all(data)?;
    if replace {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(())
}
fn save(path: &Path, cfg: &Value, replace: bool) -> Result<()> {
    let mut data = serde_json::to_vec_pretty(cfg)?;
    data.push(b'\n');
    write(path, &data, replace)
}

fn entry(peer: &DiscoveredPeer) -> Value {
    json!({"name": peer.display_name(), "node": peer.id, "cpu": 2, "ram": 2, "disk": 4})
}

#[cfg(test)]
fn configure(base: &Path, ts: &Value, action: &str, value: &str) -> Result<()> {
    let snapshot = identity::tailscale::parse_status(ts);
    let provider = ProviderConfig::tailscale("tailscale");
    configure_with_snapshot(base, &snapshot, &provider, action, value, None)
}

fn configure_with_snapshot(
    base: &Path,
    snapshot: &DiscoverySnapshot,
    provider: &ProviderConfig,
    action: &str,
    value: &str,
    expected_key: Option<&str>,
) -> Result<()> {
    ensure!(
        provider.provider == snapshot.provider,
        "Network provider mismatch"
    );
    ensure!(
        snapshot.healthy,
        match snapshot.provider {
            Provider::Tailscale => "Sign in to Tailscale first.",
            Provider::NetBird => "Connect NetBird to its management server first.",
        }
    );
    let local = snapshot.local.as_ref().context(match snapshot.provider {
        Provider::Tailscale => "Missing Tailscale identity",
        Provider::NetBird => "Missing NetBird identity",
    })?;
    let ip = local
        .primary_ip
        .context(match snapshot.provider {
            Provider::Tailscale => "Missing Tailscale address",
            Provider::NetBird => "Missing NetBird address",
        })?
        .to_string();
    let dns = || {
        local.dns_name.as_deref().context(match snapshot.provider {
            Provider::Tailscale => "Missing Tailscale DNS name",
            Provider::NetBird => "Missing NetBird FQDN",
        })
    };
    let hub = base.join("config-hub.json");
    let worker = base.join("config-worker.json");
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.recursive(true).create(base.join("data"))?;
    match action {
        "hub" => {
            ensure!(!hub.try_exists()?, "Hub already configured. Use hydra hub.");
            ensure!(
                !local.hostname.is_empty(),
                match snapshot.provider {
                    Provider::Tailscale => "Missing Tailscale hostname",
                    Provider::NetBird => "Missing NetBird hostname",
                }
            );
            let host = local.hostname.to_lowercase();
            let local_peer = identity::verify_enrollment_peer(snapshot, &ip, None, None)?;
            let mut cfg = json!({
                "ip": ip,
                "port": 8787,
                "hosts": [ip, host, dns()?],
                "db": "data/hydra.db",
                "devices": {"local": entry(local_peer)}
            });
            crate::util::merge_object(&mut cfg, snapshot.settings(&provider.cli)?);
            let join = match local_peer.trust {
                PeerTrust::Tailscale { user_id, .. } => {
                    cfg["owner"] = json!(user_id);
                    String::new()
                }
                PeerTrust::NetBird { .. } => format!(" --provider netbird --key {}", local_peer.id),
            };
            save(&hub, &cfg, false)?;
            println!("Start hydra hub and open http://{ip}:8787. To contribute this host run hydra setup join {ip}{join} in a separate terminal.");
        }
        "allow" => {
            let mut cfg = read(&hub)?;
            let hub_provider = identity::validate_hub_config(&cfg)?;
            ensure!(
                hub_provider.provider == snapshot.provider,
                "Hub uses {}, not {}",
                hub_provider.provider.as_str(),
                snapshot.provider.as_str()
            );
            if snapshot.provider == Provider::NetBird {
                ensure!(
                    identity::netbird_hub_matches(&cfg, snapshot),
                    "NetBird hub key or IP changed"
                );
            }
            let node = identity::verify_enrollment_peer(
                snapshot,
                value,
                expected_key,
                hub_provider.management_url.as_deref(),
            )?;
            if snapshot.provider == Provider::Tailscale {
                let PeerTrust::Tailscale { user_id, .. } = local.trust else {
                    bail!("Missing Tailscale owner");
                };
                ensure!(
                    cfg["owner"] == user_id,
                    "Use the hub owner's Tailscale account."
                );
            }
            let devices = cfg["devices"]
                .as_object_mut()
                .context("Missing hub devices")?;
            let dev_key = match snapshot.provider {
                Provider::Tailscale => node.id.clone(),
                Provider::NetBird => identity::netbird_device_key(&node.id),
            };
            ensure!(
                !devices.contains_key(&dev_key)
                    && devices
                        .values()
                        .all(|d| d["node"].as_str() != Some(node.id.as_str())),
                "Already enrolled."
            );
            devices.insert(dev_key, entry(node));
            save(&hub, &cfg, true)?;
            println!("Approved device. Review capacity in config-hub.json and restart hydra hub.");
        }
        "join" => {
            let node = identity::verify_enrollment_peer(
                snapshot,
                value,
                expected_key,
                provider.management_url.as_deref(),
            )?;
            ensure!(
                !worker.try_exists()?,
                "Worker already configured. Use hydra worker."
            );
            let engine = crate::client::docker::engine()?;
            let mut cfg = json!({
                "url": format!("http://{value}:8787"),
                "node": node.id,
                "root": "data",
                "docker": engine.docker,
                "args": engine.args
            });
            crate::util::merge_object(&mut cfg, snapshot.settings(&provider.cli)?);
            if worker::docker(&cfg, &["image", "inspect", worker::IMAGE]).is_err() {
                pull(&cfg, worker::IMAGE)?;
            }
            save(&worker, &cfg, false)?;
            match snapshot.provider {
                Provider::Tailscale => {
                    println!("Your address is {ip}. Get hub approval, then run hydra worker.");
                }
                Provider::NetBird => {
                    println!(
                        "Your address is {ip} (NetBird key: {}). On the hub run hydra setup allow {ip} --key {}, then run hydra worker.",
                        local.id, local.id
                    );
                }
            }
        }
        #[cfg(test)]
        "runner" => configure_runner(base, value, Os::Linux, snapshot.healthy)?,
        "watch" | "webhook" => {
            let mut cfg = read(&worker)?;
            let root = base.join(cfg["root"].as_str().context("Missing worker root")?);
            let syntax_ok = crate::github::valid_repository_name(value);
            ensure!(syntax_ok, "Specify OWNER/REPO.");
            let target = json!({"repo":value});
            if action == "watch" {
                api(&target, "actions/runs?per_page=1", None, None)?;
                cfg["repo"] = json!(value);
                save(&worker, &cfg, true)?;
                println!("Restart the worker. It reads Actions every 60 seconds.");
            } else {
                ensure!(
                    snapshot.provider == Provider::Tailscale,
                    "Temporary webhook Funnel setup requires Tailscale."
                );
                ensure!(
                    scheduler::network::setup_webhook_admit(
                        snapshot.healthy,
                        syntax_ok,
                        cfg["repo"] == value,
                    ),
                    "Set up watch for this repository first."
                );
                webhook::run(value, dns()?, &root.join("refresh"))?;
            }
        }
        _ => bail!("{USAGE}"),
    }
    Ok(())
}

fn configure_runner(base: &Path, repo: &str, os: Os, healthy: bool) -> Result<()> {
    let cfg = read(&base.join("config-worker.json"))?;
    let root = base.join(cfg["root"].as_str().context("Missing worker root")?);
    let path = root.join("runner");
    if repo == "off" {
        match fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        println!("Enrollment disabled. Active jobs can finish.");
        return Ok(());
    }
    ensure!(healthy, "Connect the configured private network first");
    let target = worker::listener::Target {
        repo: repo.to_owned(),
        os,
    };
    target.validate()?;
    crate::github::check_runner_target(repo, healthy)?;
    match os {
        Os::Linux => pull(&cfg, worker::RUNNER_IMAGE)?,
        Os::Macos => crate::accelerator::tart::runner::prepare(&cfg)?,
        #[cfg(not(windows))]
        Os::Windows => bail!("Windows host required"),
        #[cfg(windows)]
        Os::Windows => {
            eprintln!("Windows workflows have native access as this user. Use a dedicated account and trusted jobs only.");
            worker::listener::windows::prepare(&root)?;
        }
    }
    fs::create_dir_all(&root)?;
    write(&path, &serde_json::to_vec(&target)?, true)?;
    println!(
        "Enabled one ephemeral Actions slot. Use runs-on: [self-hosted, hydra, {}].",
        target.label()
    );
    Ok(())
}

fn pull(cfg: &Value, image: &str) -> Result<()> {
    let mut cmd = Command::new(
        cfg["docker"]
            .as_str()
            .context("Missing Docker executable")?,
    );
    for arg in cfg["args"].as_array().context("Missing Docker arguments")? {
        cmd.arg(arg.as_str().context("Invalid Docker argument")?);
    }
    ensure!(
        cmd.args(["pull", image]).status()?.success(),
        "Could not pull the worker image."
    );
    Ok(())
}

#[cfg(test)]
mod netbird_tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};

    fn wg_key(byte: u8) -> String {
        STANDARD.encode([byte; 32])
    }

    fn netbird_fixture() -> Value {
        json!({
            "daemonStatus": "Connected",
            "management": {
                "url": "https://api.netbird.io:443",
                "connected": true,
                "error": ""
            },
            "netbirdIp": "100.70.0.1/16",
            "publicKey": wg_key(1),
            "fqdn": "Hub.netbird.cloud",
            "peers": {
                "total": 2,
                "connected": 1,
                "details": [
                    {
                        "fqdn": "Desktop.netbird.cloud",
                        "netbirdIp": "100.70.0.2",
                        "publicKey": wg_key(2),
                        "status": "Connected"
                    },
                    {
                        "fqdn": "IdleNode.netbird.cloud",
                        "netbirdIp": "100.70.0.3",
                        "publicKey": wg_key(3),
                        "status": "Idle"
                    }
                ]
            }
        })
    }

    #[test]
    fn parse_args_keeps_tailscale_default_and_accepts_netbird_flags() {
        let s = |list: &[&str]| list.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
        let hub = parse_args(&s(&["hub"])).unwrap().unwrap();
        assert_eq!(hub.action, "hub");
        assert_eq!(hub.provider, None);
        assert_eq!(hub.key, None);

        let nb_hub = parse_args(&s(&["hub", "--provider", "netbird"]))
            .unwrap()
            .unwrap();
        assert_eq!(nb_hub.provider, Some(Provider::NetBird));

        let allow = parse_args(&s(&["allow", "100.70.0.2", "--key", &wg_key(2)]))
            .unwrap()
            .unwrap();
        assert_eq!(allow.action, "allow");
        assert_eq!(allow.value, "100.70.0.2");
        assert_eq!(allow.key.as_deref(), Some(wg_key(2).as_str()));

        let join = parse_args(&s(&[
            "join",
            "100.70.0.1",
            "--provider=netbird",
            &format!("--key={}", wg_key(1)),
            "--cli=/usr/local/bin/netbird",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(join.provider, Some(Provider::NetBird));
        assert_eq!(join.cli.as_deref(), Some("/usr/local/bin/netbird"));

        assert!(parse_args(&s(&["hub", "--key", &wg_key(1)])).is_err());
        assert!(parse_args(&s(&["hub", "--provider", "unknown"])).is_err());
        assert!(parse_args(&s(&["hub", "--cli", "--provider=netbird"])).is_err());
        assert!(parse_args(&s(&["hub", "--cli=a", "--cli", "b"])).is_err());
        assert!(parse_args(&s(&["allow", "100.70.0.2", "--bogus"])).is_err());
    }

    #[test]
    fn netbird_hub_and_allow_pin_verified_keys_without_synthetic_owner() -> Result<()> {
        let root = tempfile::tempdir()?;
        let base = root.path();
        let hub_path = base.join("config-hub.json");
        let provider = ProviderConfig::netbird("netbird", None);

        // Unhealthy NetBird fails closed without creating config.
        let mut down = netbird_fixture();
        down["management"]["connected"] = json!(false);
        assert!(configure_with_snapshot(
            base,
            &identity::parse_status(Provider::NetBird, &down),
            &provider,
            "hub",
            "",
            None
        )
        .is_err());
        assert!(!hub_path.exists());

        // Healthy NetBird initializes hub without any synthetic numeric owner.
        let snap = identity::parse_status(Provider::NetBird, &netbird_fixture());
        configure_with_snapshot(base, &snap, &provider, "hub", "", None)?;
        let cfg = read(&hub_path)?;
        assert!(cfg.get("owner").is_none());
        assert!(cfg.get("tailscale").is_none());
        assert_eq!(
            cfg["network"],
            json!({
                "provider": "netbird",
                "cli": "netbird",
                "managementUrl": "https://api.netbird.io:443"
            })
        );
        assert_eq!(
            cfg["hosts"],
            json!(["100.70.0.1", "hub", "Hub.netbird.cloud"])
        );
        assert_eq!(cfg["devices"]["local"]["node"], wg_key(1));

        // IP-only allow (missing --key) MUST fail closed.
        assert!(
            configure_with_snapshot(base, &snap, &provider, "allow", "100.70.0.2", None).is_err()
        );
        // Wrong key MUST fail closed.
        assert!(configure_with_snapshot(
            base,
            &snap,
            &provider,
            "allow",
            "100.70.0.2",
            Some(&wg_key(99))
        )
        .is_err());
        let mut changed = netbird_fixture();
        changed["publicKey"] = json!(wg_key(98));
        assert!(configure_with_snapshot(
            base,
            &identity::parse_status(Provider::NetBird, &changed),
            &provider,
            "allow",
            "100.70.0.2",
            Some(&wg_key(2))
        )
        .is_err());
        assert_eq!(read(&hub_path)?, cfg);

        // Management URL drift MUST fail closed.
        let mut drifted = netbird_fixture();
        drifted["management"]["url"] = json!("https://other.example:443");
        assert!(configure_with_snapshot(
            base,
            &identity::parse_status(Provider::NetBird, &drifted),
            &provider,
            "allow",
            "100.70.0.2",
            Some(&wg_key(2))
        )
        .is_err());

        // Verified allow pins full publicKey under safe deterministic device key.
        configure_with_snapshot(
            base,
            &snap,
            &provider,
            "allow",
            "100.70.0.2",
            Some(&wg_key(2)),
        )?;
        let updated = read(&hub_path)?;
        let dev_key = identity::netbird_device_key(&wg_key(2));
        assert_eq!(updated["devices"][&dev_key]["node"], wg_key(2));
        assert_eq!(updated["devices"][&dev_key]["name"], "Desktop");

        // Duplicate enrollment fails closed.
        assert!(configure_with_snapshot(
            base,
            &snap,
            &provider,
            "allow",
            "100.70.0.2",
            Some(&wg_key(2))
        )
        .is_err());

        // Re-running hub never overwrites existing config.
        assert!(configure_with_snapshot(base, &snap, &provider, "hub", "", None).is_err());

        // Remote join without --key fails closed before touching Docker.
        assert!(
            configure_with_snapshot(base, &snap, &provider, "join", "100.70.0.2", None).is_err()
        );

        // Webhook Funnel setup fails closed on NetBird workers.
        save(
            &base.join("config-worker.json"),
            &json!({
                "root": "data",
                "repo": "a/b",
                "network": {"provider": "netbird", "cli": "netbird"}
            }),
            false,
        )?;
        assert!(configure_with_snapshot(base, &snap, &provider, "webhook", "a/b", None).is_err());
        Ok(())
    }
}
