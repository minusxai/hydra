//! Discover a dedicated, already configured tunnel. Never request `wg showconf`
//! or `dump`, which would put private and preshared keys in this process.
use super::{
    valid_wg_pubkey, DiscoveredPeer, DiscoverySnapshot, PeerTrust, Provider, ProviderConfig,
};
use crate::proc::run_stdout;
use anyhow::{ensure, Context, Result};
use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, UdpSocket},
};
use std::{
    process::Command,
    time::{Duration, Instant},
};

pub(crate) fn interface_name(value: Option<&str>) -> Result<&str> {
    let name = value.context("Direct WireGuard requires --interface NAME")?;
    ensure!(
        name.len() <= 63
            && name
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && !matches!(name, "all" | "interfaces"),
        "Invalid WireGuard interface name"
    );
    Ok(name)
}

pub(crate) fn private(ip: Ipv4Addr) -> bool {
    ip.is_private() || (ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]))
}

fn peer(key: &str, ip: Ipv4Addr, is_self: bool) -> Result<DiscoveredPeer> {
    ensure!(valid_wg_pubkey(key), "Invalid WireGuard public key");
    ensure!(
        private(ip),
        "WireGuard requires private or CGNAT IPv4 addresses"
    );
    Ok(DiscoveredPeer {
        id: key.to_owned(),
        primary_ip: Some(ip),
        ips: vec![ip],
        hostname: format!("wg-{}", ip.to_string().replace('.', "-")),
        dns_name: None,
        is_self,
        trust: PeerTrust::WireGuard,
    })
}

// AllowedIPs can describe arbitrary routed networks. A subnet or a second
// address must never turn into a Hydra device with the router's privileges.
fn parse(name: &str, ip: Ipv4Addr, key: &str, allowed: &str) -> Result<DiscoverySnapshot> {
    interface_name(Some(name))?;
    let local = peer(key, ip, true)?;
    let mut keys = HashSet::from([key]);
    let mut addresses = HashSet::from([ip]);
    let mut peers = Vec::new();
    for line in allowed.lines() {
        let (key, route) = line
            .split_once('\t')
            .context("Invalid WireGuard allowed-ips output")?;
        let addr = route
            .strip_suffix("/32")
            .and_then(|s| s.parse::<Ipv4Addr>().ok())
            .context("Each WireGuard peer must have exactly one IPv4 /32 in AllowedIPs")?;
        ensure!(
            keys.insert(key) && addresses.insert(addr),
            "Ambiguous WireGuard peer or address"
        );
        peers.push(peer(key, addr, false)?);
    }
    Ok(DiscoverySnapshot {
        provider: Provider::WireGuard,
        healthy: true,
        management_url: None,
        interface: Some(name.to_owned()),
        local: Some(local),
        peers,
    })
}

pub(super) fn read(config: &ProviderConfig, seconds: u64) -> Result<DiscoverySnapshot> {
    let name = interface_name(config.interface.as_deref())?;
    let interfaces = if_addrs::get_if_addrs().context("Read WireGuard interface addresses")?;
    let adapter = interfaces
        .iter()
        .find(|i| i.name == name && i.is_oper_up())
        .context("WireGuard interface is missing or down")?;
    // On Linux a secondary address may have an interface label like wg0:1.
    let mut ips = interfaces
        .iter()
        .filter(|i| {
            i.name == name
                || (adapter.index.is_some() && i.index == adapter.index)
                || i.name.split_once(':').is_some_and(|(base, _)| base == name)
        })
        .filter_map(|i| match i.ip() {
            IpAddr::V4(ip) => Some(ip),
            _ => None,
        });
    let ip = ips
        .next()
        .context("WireGuard interface has no IPv4 address")?;
    ensure!(
        ips.next().is_none() && interfaces.iter().all(|i| i.name == name || i.ip() != ip),
        "Ambiguous local WireGuard IPv4 address"
    );

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let show = |field: &str| -> Result<String> {
        let timeout = deadline
            .checked_duration_since(Instant::now())
            .context("WireGuard query timed out")?;
        let cmd = &mut Command::new(&config.cli);
        let output = run_stdout(cmd.args(["show", name, field]), None, timeout, 4_000_000)?;
        ensure!(
            output.status.success(),
            "Check permission to read wg show {name} {field}"
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let key = show("public-key")?;
    let mut snapshot = parse(name, ip, key.trim_end(), &show("allowed-ips")?)?;
    // A missing route removes just that peer. Connecting a UDP socket asks
    // the OS to select a source address without sending any packets.
    snapshot.peers.retain(|peer| {
        let Some(dest) = peer.primary_ip else {
            return false;
        };
        interfaces.iter().all(|i| i.ip() != dest)
            && UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
                .and_then(|probe| {
                    probe.connect((dest, 8787))?;
                    probe.local_addr()
                })
                .is_ok_and(|addr| addr.ip() == ip)
    });
    Ok(snapshot)
}

#[cfg(test)]
pub(crate) fn wireguard_fixture() -> DiscoverySnapshot {
    use base64::{engine::general_purpose::STANDARD, Engine};
    parse(
        "wg0",
        Ipv4Addr::new(10, 8, 0, 1),
        &STANDARD.encode([1; 32]),
        &format!("{}\t10.8.0.2/32", STANDARD.encode([2; 32])),
    )
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::{
        auth::peers_from_snapshot,
        identity::{provider_config, validate_hub_config, verify_enrollment_peer, verify_hub_peer},
    };
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde_json::json;

    fn key(byte: u8) -> String {
        STANDARD.encode([byte; 32])
    }

    const LOCAL: Ipv4Addr = Ipv4Addr::new(10, 8, 0, 1);

    #[test]
    fn dedicated_interface_requires_unambiguous_private_bindings() {
        for bad in [
            "",
            "all",
            "interfaces",
            "-h",
            "..",
            "wg0/1",
            "wg 1",
            "wg0\n",
        ] {
            assert!(interface_name(Some(bad)).is_err());
        }
        let k = key(2);
        let other = key(3);
        for route in [
            "(none)",
            "10.8.0.1/32",
            "10.8.0.2/24",
            "0.0.0.0/0",
            "10.8.0.2",
            "127.0.0.1/32",
            "192.0.2.1/32",
            "::1/128",
            "10.8.0.2/32 10.8.0.3/32",
        ] {
            assert!(
                parse("wg0", LOCAL, &key(1), &format!("{k}\t{route}")).is_err(),
                "{route}"
            );
        }
        for bad in [
            format!("{k}\t10.8.0.2/32\n{k}\t10.8.0.3/32"),
            format!("{k}\t10.8.0.2/32\n{other}\t10.8.0.2/32"),
            format!("{}\t10.8.0.2/32", key(1)),
            "invalid\t10.8.0.2/32".into(),
        ] {
            assert!(parse("wg0", LOCAL, &key(1), &bad).is_err());
        }
        assert!(parse("wg0", LOCAL, "(none)", "").is_err());
        assert!(parse("wg0", LOCAL, &key(1), "").is_ok());
    }

    #[test]
    fn enrollment_runtime_and_rotation_use_the_same_bindings() -> Result<()> {
        let addr = "10.8.0.2";
        let remote = key(2);
        let snap = parse("wg0", LOCAL, &key(1), &format!("{remote}\t{addr}/32\r\n"))?;
        let mut cfg = snap.settings("wg")?;
        assert_eq!(
            provider_config(&cfg)?,
            ProviderConfig::wireguard("wg", "wg0".into())
        );
        verify_enrollment_peer(&snap, &LOCAL.to_string(), None, None)?;
        assert!(verify_enrollment_peer(&snap, addr, None, None).is_err());
        assert!(verify_enrollment_peer(&snap, addr, Some(&key(3)), None).is_err());
        verify_enrollment_peer(&snap, addr, Some(&remote), None)?;
        cfg["ip"] = json!(LOCAL);
        cfg["devices"] =
            json!({"local":{"node":key(1)}, "peer":{"node":remote, "workerOnly":true}});
        validate_hub_config(&cfg)?;
        assert_eq!(peers_from_snapshot(&cfg, &snap)[addr], "peer");
        cfg["node"] = json!(remote);
        cfg["url"] = json!(format!("http://{addr}:8787"));
        assert_eq!(verify_hub_peer(&cfg, &snap)?, LOCAL.to_string());
        let rotated = parse("wg0", LOCAL, &key(1), &format!("{}\t{addr}/32", key(3)))?;
        assert!(!peers_from_snapshot(&cfg, &rotated).contains_key(addr));
        assert!(verify_hub_peer(&cfg, &rotated).is_err());
        cfg["network"]["interface"] = json!("wg1");
        assert!(peers_from_snapshot(&cfg, &snap).is_empty());
        assert!(verify_hub_peer(&cfg, &snap).is_err());
        cfg["devices"]["peer"]["workerOwner"] = json!(123);
        assert!(validate_hub_config(&cfg).is_err());
        Ok(())
    }

    #[test]
    fn wireguard_never_inherits_another_providers_settings() {
        for bad in [
            json!({"wireguard":"wg"}),
            json!({"network":{"provider":"wireguard","cli":"wg","interface":"all"}}),
            json!({"network":{"provider":"wireguard","cli":"wg","interface":"wg0","managementUrl":"https://example.com"}}),
            json!({"tailscale":"tailscale","network":{"provider":"wireguard","cli":"wg","interface":"wg0"}}),
            json!({"network":{"provider":"netbird","cli":"netbird","interface":"wg0"}}),
        ] {
            assert!(provider_config(&bad).is_err());
        }
    }
}
