// Preserve the local Docker selection and pin the exact Tailscale or NetBird
// peer before contacting the hub. User-provided hosts are never passed to a shell.
use super::docker::{Engine, Invoke};
use crate::{
    network::identity::{self, DiscoverySnapshot, Provider, ProviderConfig},
    worker::IMAGE,
};
use anyhow::{bail, ensure, Context, Result};
use reqwest::{blocking::Client, redirect::Policy};
use serde::Deserialize;
use serde_json::Value;
use std::{env, net::Ipv4Addr, path::PathBuf, time::Duration};

fn executable(name: &str) -> Result<String> {
    let mut dirs = Vec::<PathBuf>::new();
    if name == "netbird" {
        if cfg!(windows) {
            dirs.push(
                PathBuf::from(
                    env::var_os("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into()),
                )
                .join("NetBird"),
            );
        } else if cfg!(target_os = "macos") {
            dirs.push("/Applications/NetBird.app/Contents/MacOS".into());
            dirs.push("/opt/homebrew/bin".into());
            dirs.push("/usr/local/bin".into());
        }
    } else if name == "tailscale" {
        if cfg!(windows) {
            dirs.push(
                PathBuf::from(
                    env::var_os("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into()),
                )
                .join("Tailscale"),
            );
        } else if cfg!(target_os = "macos") {
            dirs.push("/Applications/Tailscale.app/Contents/MacOS".into());
        }
    }
    crate::proc::find_executable(name, dirs)
}

pub(super) struct Target {
    pub node: String,
    pub url: String,
    pub network: Value,
    pub(super) ip: Ipv4Addr,
}

fn identity_from_snapshot(
    hub: &str,
    snapshot: &DiscoverySnapshot,
    cli: String,
    expected_node: Option<&str>,
    expected_management_url: Option<&str>,
) -> Result<Target> {
    let peer =
        identity::verify_enrollment_peer(snapshot, hub, expected_node, expected_management_url)?;
    let ip = snapshot
        .local
        .as_ref()
        .and_then(|l| l.ips.first().copied())
        .context(match snapshot.provider {
            Provider::Tailscale => "Missing local Tailscale IPv4",
            Provider::NetBird => "Missing local NetBird IPv4",
        })?;
    Ok(Target {
        node: peer.id.clone(),
        url: format!("http://{hub}:8787"),
        network: snapshot.settings(&cli)?,
        ip,
    })
}

#[cfg(test)]
fn identity(hub: &str, status: &Value, tailscale: String) -> Result<Target> {
    let snapshot = identity::tailscale::parse_status(status);
    identity_from_snapshot(hub, &snapshot, tailscale, None, None)
}

pub(super) fn address(input: &str) -> Result<&str> {
    let raw = input
        .strip_prefix("http://")
        .and_then(|s| s.trim_end_matches('/').strip_suffix(":8787"))
        .unwrap_or(input);
    raw.parse::<Ipv4Addr>()
        .context("Provide the hub’s private IPv4 address")?;
    Ok(raw)
}

pub(super) fn connect(hub: &str, previous: &Value) -> Result<Target> {
    let hub = address(hub)?;
    let provider = identity::provider_kind(previous)?;
    let cli = match identity::configured_cli(previous, provider)? {
        Some(path) => path,
        None => executable(provider.as_str())?,
    };
    match provider {
        Provider::Tailscale => {
            let cfg = ProviderConfig::tailscale(cli.clone());
            let snapshot =
                identity::read_snapshot(&cfg, 15).context("Check the Tailscale CLI and sign in")?;
            let expected_node = previous["node"].as_str().filter(|s| !s.is_empty());
            identity_from_snapshot(hub, &snapshot, cli, expected_node, None)
        }
        Provider::NetBird => {
            let management_url = identity::configured_management_url(previous)?;
            let expected_node = previous["node"]
                .as_str()
                .filter(|s| !s.is_empty())
                .context("Existing NetBird client configuration is missing a pinned hub key")?;
            let cfg = ProviderConfig::netbird(cli.clone(), management_url.clone());
            let snapshot = identity::read_snapshot(&cfg, 15)
                .context("Check the NetBird CLI and management connection")?;
            identity_from_snapshot(
                hub,
                &snapshot,
                cli,
                Some(expected_node),
                management_url.as_deref(),
            )
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Enrollment {
    pub device: Value,
    pub busy: bool,
}

pub(super) fn enrollment(t: &Target) -> Result<Enrollment> {
    let response = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(5))
        .build()?
        .get(format!("{}/api/client", t.url))
        .header("X-Hydra", "1")
        .send()
        .context("Check the private hub and VPN connection")?;
    if response.status() == 403 {
        let key = if t.network["network"]["provider"] == "netbird" {
            " --key DEVICE_PUBLIC_KEY"
        } else {
            ""
        };
        bail!("On the hub verify this device, run hydra setup allow {}{key}, review its budget and restart the hub", t.ip)
    }
    ensure!(
        response.status().is_success(),
        "Device check returned HTTP {}",
        response.status()
    );
    let info: Enrollment = response.json()?;
    ensure!(
        info.device["id"].as_str().is_some_and(|s| !s.is_empty()),
        "The hub did not identify this device"
    );
    Ok(info)
}

// The Linux service bridge runs inside Docker. On Linux the worker binary
// doubles as the bridge. Other hosts stage the build for the local engine.
pub(super) fn stage_relay(
    target: &Target,
    engine: &Engine,
    folder: &std::path::Path,
) -> Result<()> {
    if cfg!(target_os = "linux") {
        return Ok(());
    }
    download_relay(&target.url, engine.arch, folder)
}
fn download_relay(hub: &str, arch: &str, folder: &std::path::Path) -> Result<()> {
    let url = format!("{hub}/hydra-client/linux-{arch}");
    let mut binary = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(120))
        .build()?
        .get(url)
        .header("X-Hydra", "1")
        .send()?;
    ensure!(
        binary.status().is_success(),
        "Provide linux-{} on the hub for Docker services",
        arch
    );
    let path = folder.join("hydra-relay-linux");
    let mut out = std::fs::File::create_new(&path)?;
    let size = binary.copy_to(&mut out)?;
    drop(out);
    use std::io::Read;
    let mut header = [0; 64];
    std::fs::File::open(path)?.read_exact(&mut header)?;
    ensure!(
        crate::accelerator::transport::valid_relay(&header, arch, size),
        "Unexpected Linux relay architecture"
    );
    Ok(())
}
pub(super) fn prepare(engine: &Engine, call: &Invoke) -> Result<()> {
    let run = |args: &[&str], seconds| {
        let mut cmd = engine.args.iter().map(String::as_str).collect::<Vec<_>>();
        cmd.extend(args);
        call(&engine.docker, &cmd, seconds)
    };
    if run(&["image", "inspect", "--format", "{{.Id}}", IMAGE], 15).is_err() {
        println!("Pulling the Hydra job image…");
        run(&["pull", IMAGE], 600).context("Check Docker registry access and disk space")?;
    }
    run(
        &[
            "run",
            "--rm",
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--user",
            "1000:1000",
            IMAGE,
            "/bin/true",
        ],
        60,
    )
    .context("Docker could not run the isolated job image")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    #[test]
    fn relay_download_checks_the_engine_arch_before_switching() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let hub = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for machine in [62, 183] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = String::new();
                let mut reader = BufReader::new(&stream);
                reader.read_line(&mut request).unwrap();
                assert!(request.starts_with("GET /hydra-client/linux-arm64 "));
                for line in reader.lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                let mut header = [0; 64];
                header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
                header[18] = machine;
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 64\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                stream.write_all(&header).unwrap();
            }
        });
        for ok in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            assert_eq!(download_relay(&hub, "arm64", dir.path()).is_ok(), ok);
        }
        server.join().unwrap()
    }
    #[test]
    fn only_running_untagged_and_exact_same_owner() {
        let status = json!({"Self":{"ID":"local","UserID":5,"TailscaleIPs":["100.64.0.1"]},
            "Peer":{"p":{"ID":"hub","UserID":5,"TailscaleIPs":["100.64.0.2"]}},"BackendState":"Running"});
        let check = |v: &Value| identity("100.64.0.2", v, "tailscale".into());
        assert_eq!(check(&status).unwrap().node, "hub");
        assert_eq!(
            identity("100.64.0.1", &status, String::new()).unwrap().node,
            "local"
        );
        for (path, value) in [
            ("/BackendState", json!("Stopped")),
            ("/Self", Value::Null),
            ("/Peer/p/UserID", json!(8)),
            ("/Peer/p/ID", json!("")),
            ("/Peer/p/TailscaleIPs", json!(["100.64.0.20"])),
        ] {
            let mut altered = status.clone();
            *altered.pointer_mut(path).unwrap() = value;
            assert!(check(&altered).is_err())
        }
        for field in ["/Self", "/Peer/p"] {
            let mut tagged = status.clone();
            tagged.pointer_mut(field).unwrap()["Tags"] = json!(["tag:test"]);
            assert!(check(&tagged).is_err())
        }
        assert_eq!(address("http://100.64.0.2:8787/").unwrap(), "100.64.0.2");
        for bad in [
            "other",
            "http://100.64.0.2:9999",
            "http://user@100.64.0.2:8787",
            "http://100.64.0.2:8787/a",
        ] {
            assert!(address(bad).is_err());
        }
    }
    #[test]
    fn netbird_client_identity_requires_pinned_key_and_fails_closed() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let key = |b: u8| STANDARD.encode([b; 32]);
        let hub_key = key(21);
        let local_key = key(22);
        let status = json!({
            "daemonStatus": "Connected",
            "management": {
                "url": "https://api.netbird.io:443",
                "connected": true,
                "error": ""
            },
            "netbirdIp": "100.70.0.10/16",
            "publicKey": local_key,
            "fqdn": "client.netbird.cloud",
            "peers": {
                "total": 1,
                "connected": 1,
                "details": [
                    {
                        "fqdn": "hub.netbird.cloud",
                        "netbirdIp": "100.70.0.1",
                        "publicKey": hub_key,
                        "status": "Connected"
                    }
                ]
            }
        });
        let snap = identity::parse_status(Provider::NetBird, &status);

        // Remote hub without pinned key MUST fail closed (no IP-only trust).
        assert!(identity_from_snapshot(
            "100.70.0.1",
            &snap,
            "netbird".into(),
            None,
            Some("https://api.netbird.io:443")
        )
        .is_err());

        // Remote hub with matching pinned key succeeds.
        let target = identity_from_snapshot(
            "100.70.0.1",
            &snap,
            "netbird".into(),
            Some(&hub_key),
            Some("https://api.netbird.io:443"),
        )
        .unwrap();
        assert_eq!(target.node, hub_key);
        assert_eq!(target.ip, "100.70.0.10".parse::<Ipv4Addr>().unwrap());
        assert_eq!(target.url, "http://100.70.0.1:8787");

        // Wrong key, management disconnect, or management URL drift fail closed.
        assert!(identity_from_snapshot(
            "100.70.0.1",
            &snap,
            "netbird".into(),
            Some(&key(99)),
            Some("https://api.netbird.io:443")
        )
        .is_err());
        assert!(identity_from_snapshot(
            "100.70.0.1",
            &snap,
            "netbird".into(),
            Some(&hub_key),
            Some("https://other.example:443")
        )
        .is_err());
        let mut down = status.clone();
        down["management"]["connected"] = json!(false);
        assert!(identity_from_snapshot(
            "100.70.0.1",
            &identity::parse_status(Provider::NetBird, &down),
            "netbird".into(),
            Some(&hub_key),
            Some("https://api.netbird.io:443")
        )
        .is_err());

        // Self-hosted hub on the same machine succeeds with local key.
        let local_target = identity_from_snapshot(
            "100.70.0.10",
            &snap,
            "netbird".into(),
            Some(&local_key),
            Some("https://api.netbird.io:443"),
        )
        .unwrap();
        assert_eq!(local_target.node, local_key);
    }

    #[test]
    fn prepare_pulls_missing_image_and_smoke_tests_with_the_selected_engine() {
        let engine = Engine {
            docker: "wsl".into(),
            args: vec!["--exec".into(), "docker".into()],
            arch: "x64",
            cores: 4,
            bytes: 1 << 32,
        };
        let calls = RefCell::new(vec![]);
        prepare(&engine, &|exe, args, _| {
            assert_eq!(exe, "wsl");
            assert_eq!(&args[..2], ["--exec", "docker"]);
            calls.borrow_mut().push(args[2..].join(" "));
            ensure!(!args.contains(&"inspect"), "Missing");
            Ok(String::new())
        })
        .unwrap();
        let calls = calls.into_inner();
        assert_eq!(calls[1], format!("pull {IMAGE}"));
        assert!(calls[2].contains("--network=none --read-only --cap-drop=ALL --user 1000:1000"));
    }
}
