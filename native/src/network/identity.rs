// Provider-specific discovery stays behind this boundary. Callers only use verified snapshots.
pub(crate) mod netbird;
pub(crate) mod tailscale;
mod wireguard;
#[cfg(test)]
pub(crate) use wireguard::wireguard_fixture;
pub(crate) use wireguard::{interface_name, private as private_address};

use crate::proc::read_stdout;
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::net::Ipv4Addr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Provider {
    Tailscale,
    NetBird,
    WireGuard,
}

impl Provider {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Tailscale => "tailscale",
            Self::NetBird => "netbird",
            Self::WireGuard => "wireguard",
        }
    }

    pub(crate) fn default_cli(self) -> &'static str {
        match self {
            Self::WireGuard => "wg",
            _ => self.as_str(),
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self> {
        match raw {
            "tailscale" => Ok(Self::Tailscale),
            "netbird" => Ok(Self::NetBird),
            "wireguard" => Ok(Self::WireGuard),
            _ => bail!("Unsupported network provider '{raw}' (expected 'tailscale', 'netbird' or 'wireguard')"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProviderConfig {
    pub provider: Provider,
    pub cli: String,
    pub management_url: Option<String>,
    pub interface: Option<String>,
}

impl ProviderConfig {
    pub(crate) fn tailscale(cli: impl Into<String>) -> Self {
        Self {
            provider: Provider::Tailscale,
            cli: cli.into(),
            management_url: None,
            interface: None,
        }
    }

    pub(crate) fn netbird(cli: impl Into<String>, management_url: Option<String>) -> Self {
        Self {
            provider: Provider::NetBird,
            cli: cli.into(),
            management_url,
            interface: None,
        }
    }

    pub(crate) fn wireguard(cli: impl Into<String>, interface: String) -> Self {
        Self {
            provider: Provider::WireGuard,
            cli: cli.into(),
            management_url: None,
            interface: Some(interface),
        }
    }
}

/// Provider-authentic trust attributes. Tailscale exposes account ownership and
/// tags; NetBird exposes cryptographic WireGuard peer state and never invents a
/// synthetic numeric owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PeerTrust {
    Tailscale {
        user_id: u64,
        tagged: bool,
    },
    NetBird {
        connected: bool,
    },
    /// Exact AllowedIPs binding verified on the selected interface.
    WireGuard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscoveredPeer {
    /// Canonical pinned peer identity:
    /// - Tailscale: non-empty node `ID`
    /// - NetBird or direct WireGuard: validated 32-byte base64 WireGuard `publicKey`
    pub id: String,
    /// Primary overlay IPv4 address (Tailscale `TailscaleIPs[0]` or NetBird `netbirdIp`).
    pub primary_ip: Option<Ipv4Addr>,
    /// All verified overlay IPv4 addresses reported for this peer.
    pub ips: Vec<Ipv4Addr>,
    /// Display hostname (`HostName` for Tailscale, host label of `fqdn` for NetBird).
    pub hostname: String,
    /// Optional canonical FQDN without trailing dot.
    pub dns_name: Option<String>,
    /// True for the local node running the status CLI.
    pub is_self: bool,
    pub trust: PeerTrust,
}

impl DiscoveredPeer {
    pub(crate) fn has_ip(&self, addr: Ipv4Addr) -> bool {
        self.ips.contains(&addr)
    }

    pub(crate) fn display_name(&self) -> &str {
        if !self.hostname.is_empty() {
            &self.hostname
        } else if let Some(dns) = self.dns_name.as_deref() {
            dns
        } else {
            &self.id
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscoverySnapshot {
    pub provider: Provider,
    pub healthy: bool,
    pub management_url: Option<String>,
    pub interface: Option<String>,
    pub local: Option<DiscoveredPeer>,
    pub peers: Vec<DiscoveredPeer>,
}

impl DiscoverySnapshot {
    /// Manual setup and the packaged client persist identical identity pins.
    pub(crate) fn settings(&self, cli: &str) -> Result<Value> {
        match self.provider {
            Provider::Tailscale => Ok(serde_json::json!({"tailscale":cli})),
            Provider::WireGuard => {
                let interface = self
                    .interface
                    .as_deref()
                    .context("Missing WireGuard interface")?;
                Ok(
                    serde_json::json!({"network":{"provider":"wireguard","cli":cli,"interface":interface}}),
                )
            }
            Provider::NetBird => {
                let url = self
                    .management_url
                    .as_deref()
                    .context("Missing NetBird management URL")?;
                Ok(
                    serde_json::json!({"network":{"provider":"netbird","cli":cli,"managementUrl":url}}),
                )
            }
        }
    }

    pub(crate) fn all_peers(&self) -> impl Iterator<Item = &DiscoveredPeer> {
        self.local.iter().chain(self.peers.iter())
    }
}

/// Validate a canonical WireGuard Curve25519 public key (32 non-zero bytes
/// encoded with standard base64, 44 ASCII characters).
pub(crate) fn valid_wg_pubkey(key: &str) -> bool {
    key.len() == 44
        && key.is_ascii()
        && !key.bytes().any(|b| b.is_ascii_whitespace())
        && STANDARD
            .decode(key.as_bytes())
            .is_ok_and(|bytes| bytes.len() == 32 && bytes.iter().any(|&b| b != 0))
}

fn non_empty_str(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

fn validate_management_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim_end_matches('/');
    ensure!(
        !trimmed.is_empty()
            && !trimmed
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
            && (trimmed.starts_with("https://") || trimmed.starts_with("http://")),
        "Invalid NetBird managementUrl"
    );
    Ok(trimmed.to_owned())
}

/// Determine the configured provider kind without requiring a CLI path yet.
/// Defaults to Tailscale when `network` is absent; fails closed on ambiguous or
/// unknown settings.
pub(crate) fn provider_kind(cfg: &Value) -> Result<Provider> {
    if cfg.is_null() {
        return Ok(Provider::Tailscale);
    }
    ensure!(cfg.is_object(), "Invalid configuration");
    let network = cfg.get("network").filter(|v| !v.is_null());
    ensure!(
        cfg.get("wireguard").is_none_or(Value::is_null),
        "Set network.provider and network.interface for WireGuard"
    );
    let has_netbird = cfg.get("netbird").is_some_and(|v| !v.is_null());
    let has_tailscale = cfg.get("tailscale").is_some_and(|v| !v.is_null());
    match network {
        None => {
            ensure!(
                !has_netbird,
                "Set network.provider to \"netbird\" explicitly instead of relying on implicit provider detection"
            );
            Ok(Provider::Tailscale)
        }
        Some(net) => {
            let obj = net
                .as_object()
                .context("network configuration must be an object")?;
            let raw = obj
                .get("provider")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .context("network.provider is required")?;
            let provider = Provider::parse(raw)?;
            ensure!(
                provider == Provider::WireGuard || obj.get("interface").is_none_or(Value::is_null),
                "network.interface is only valid for WireGuard"
            );
            match provider {
                Provider::WireGuard => {
                    ensure!(
                        !has_tailscale
                            && !has_netbird
                            && obj.get("managementUrl").is_none_or(Value::is_null),
                        "Conflicting WireGuard network settings"
                    );
                    interface_name(obj.get("interface").and_then(Value::as_str))?;
                }
                Provider::Tailscale => {
                    ensure!(
                        !has_netbird,
                        "Conflicting netbird setting on Tailscale configuration"
                    );
                    ensure!(
                        obj.get("managementUrl").is_none_or(Value::is_null),
                        "managementUrl is only valid for NetBird"
                    );
                }
                Provider::NetBird => {
                    ensure!(
                        !has_tailscale,
                        "Conflicting tailscale setting on NetBird configuration"
                    );
                }
            }
            Ok(provider)
        }
    }
}

/// Parse provider kind, executable path and optional control-plane pin from
/// a hub or worker config object.
pub(crate) fn provider_config(cfg: &Value) -> Result<ProviderConfig> {
    let provider = provider_kind(cfg)?;
    let net = cfg.get("network").filter(|v| !v.is_null());
    let explicit_cli = match net.and_then(|n| n.get("cli")).filter(|v| !v.is_null()) {
        Some(v) => Some(non_empty_str(v).context("Invalid network.cli")?),
        None => None,
    };
    match provider {
        Provider::WireGuard => Ok(ProviderConfig::wireguard(
            explicit_cli.context("Missing WireGuard CLI configuration")?,
            interface_name(cfg["network"]["interface"].as_str())?.to_owned(),
        )),
        Provider::Tailscale => {
            let cli = explicit_cli
                .or_else(|| non_empty_str(&cfg["tailscale"]))
                .context("Missing Tailscale CLI configuration")?;
            Ok(ProviderConfig::tailscale(cli))
        }
        Provider::NetBird => {
            let cli = explicit_cli
                .or_else(|| non_empty_str(&cfg["netbird"]))
                .context("Missing NetBird CLI configuration")?;
            let management_url = match net
                .and_then(|n| n.get("managementUrl"))
                .filter(|v| !v.is_null())
            {
                Some(v) => {
                    let raw = non_empty_str(v).context("Invalid network.managementUrl")?;
                    Some(validate_management_url(raw)?)
                }
                None => None,
            };
            Ok(ProviderConfig::netbird(cli, management_url))
        }
    }
}

/// Extract the optional pinned NetBird `managementUrl` from a config object.
pub(crate) fn configured_management_url(cfg: &Value) -> Result<Option<String>> {
    let Some(v) = cfg
        .get("network")
        .and_then(|n| n.get("managementUrl"))
        .filter(|v| !v.is_null())
    else {
        return Ok(None);
    };
    let raw = non_empty_str(v).context("Invalid network.managementUrl")?;
    Ok(Some(validate_management_url(raw)?))
}

/// Extract the optional configured CLI path from a config object without
/// failing if a caller intends to fall back to PATH lookup (e.g. client checks).
pub(crate) fn configured_cli(cfg: &Value, provider: Provider) -> Result<Option<String>> {
    if let Some(v) = cfg
        .get("network")
        .and_then(|n| n.get("cli"))
        .filter(|v| !v.is_null())
    {
        return Ok(Some(
            non_empty_str(v).context("Invalid network.cli")?.to_owned(),
        ));
    }
    let key = match provider {
        Provider::Tailscale => "tailscale",
        Provider::NetBird => "netbird",
        Provider::WireGuard => return Ok(None),
    };
    match cfg.get(key).filter(|v| !v.is_null()) {
        Some(v) => Ok(Some(
            non_empty_str(v)
                .with_context(|| format!("Invalid {key} CLI configuration"))?
                .to_owned(),
        )),
        None => Ok(None),
    }
}

pub(crate) fn read_snapshot(config: &ProviderConfig, seconds: u64) -> Result<DiscoverySnapshot> {
    let parse = match config.provider {
        Provider::WireGuard => return wireguard::read(config, seconds),
        Provider::Tailscale => tailscale::parse_status,
        Provider::NetBird => netbird::parse_status,
    };
    let raw = read_stdout(&config.cli, &["status", "--json"], seconds)
        .with_context(|| format!("Check {} CLI access", config.provider.as_str()))?;
    let parsed: Value = serde_json::from_str(&raw)
        .with_context(|| format!("Parse {} status JSON", config.provider.as_str()))?;
    Ok(parse(&parsed))
}

pub(crate) fn management_url_matches(expected: Option<&str>, actual: Option<&str>) -> bool {
    match expected {
        None => true,
        Some(exp) => actual.is_some_and(|act| {
            !act.is_empty() && act.trim_end_matches('/') == exp.trim_end_matches('/')
        }),
    }
}

/// Deterministic, URL/log-safe device map key derived from a WireGuard
/// public key while the full key stays pinned in `device["node"]`.
pub(crate) fn device_key(provider: Provider, pubkey: &str) -> String {
    let digest = Sha256::digest(pubkey.as_bytes());
    let prefix = if provider == Provider::WireGuard {
        "wg"
    } else {
        "nb"
    };
    format!("{prefix}-{}", &hex::encode(digest)[..12])
}

/// Setup pins the hub's own key just as it pins each remote peer.
pub(crate) fn pinned_hub_matches(cfg: &Value, snapshot: &DiscoverySnapshot) -> bool {
    snapshot.local.as_ref().is_some_and(|local| {
        cfg["devices"]["local"]["node"] == local.id
            && local
                .primary_ip
                .is_some_and(|ip| cfg["ip"] == ip.to_string())
    })
}

/// Validate role flags before an invalid restriction can grant operator access.
pub(crate) fn validate_hub_config(cfg: &Value) -> Result<ProviderConfig> {
    let provider = provider_config(cfg)?;
    if let Some(devices) = cfg["devices"].as_object() {
        for (id, device) in devices {
            for flag in ["workerOnly", "inferenceOnly"] {
                ensure!(
                    device.get(flag).is_none_or(Value::is_boolean),
                    "Expected a boolean for device '{id}' field '{flag}'"
                );
            }
        }
    }
    if provider.provider != Provider::Tailscale {
        let name = provider.provider.as_str();
        ensure!(
            cfg.get("owner").is_none_or(Value::is_null),
            "{name} hubs must not set a Tailscale numeric owner; pin verified peer keys instead"
        );
        let devices = cfg["devices"].as_object().context("Missing hub devices")?;
        ensure!(
            devices.contains_key("local"),
            "{name} requires the hub's own public key at devices.local.node even when the hub runs no worker"
        );
        let mut keys = std::collections::HashSet::new();
        for (id, spec) in devices {
            ensure!(
                spec.get("workerOwner").is_none_or(Value::is_null)
                    && spec.get("inferenceOwner").is_none_or(Value::is_null),
                "{name} device '{id}' must not use Tailscale numeric workerOwner/inferenceOwner; use workerOnly or inferenceOnly"
            );
            let node = spec["node"]
                .as_str()
                .with_context(|| format!("{name} device '{id}' is missing pinned publicKey"))?;
            ensure!(
                keys.insert(node),
                "Duplicate pinned public key for device {id}"
            );
            ensure!(
                valid_wg_pubkey(node),
                "{name} device '{id}' has an invalid pinned WireGuard publicKey"
            );
        }
    }
    Ok(provider)
}

/// Verify a peer during enrollment (`setup hub`/`allow`/`join`, `client`).
///
/// - Tailscale: preserves exact `scheduler::network::peer_trusted` same-account
///   untagged verification, plus optional exact node ID pin check.
/// - NetBird: requires healthy management connection, optional pinned
///   `managementUrl` match, valid WireGuard `publicKey`, and an EXPLICIT
///   `expected_peer_id` for any remote peer (never IP-only trust, never a
///   synthetic owner).
/// - WireGuard: the same explicit peer key requirement on a dedicated interface.
pub(crate) fn verify_enrollment_peer<'a>(
    snapshot: &'a DiscoverySnapshot,
    addr: &str,
    expected_peer_id: Option<&str>,
    expected_management_url: Option<&str>,
) -> Result<&'a DiscoveredPeer> {
    let ip: Ipv4Addr = addr.parse().context("Provide a valid IPv4 address")?;
    match snapshot.provider {
        Provider::Tailscale => {
            ensure!(
                expected_management_url.is_none(),
                "managementUrl is not applicable to Tailscale"
            );
            let local = snapshot.local.as_ref().context(
                "Sign in to Tailscale on an untagged device and use the IPv4 address of an untagged device on the same account",
            )?;
            let PeerTrust::Tailscale {
                user_id: local_uid,
                tagged: local_tagged,
            } = local.trust
            else {
                bail!("Invalid Tailscale local identity");
            };
            let peer = snapshot
                .all_peers()
                .find(|p| {
                    let PeerTrust::Tailscale { user_id, tagged } = p.trust else {
                        return false;
                    };
                    scheduler::network::peer_trusted(scheduler::network::PeerTrustInput {
                        backend_running: snapshot.healthy,
                        address_ok: p.primary_ip == Some(ip),
                        known: !p.id.is_empty(),
                        expected_owner: local_uid,
                        peer_uid: user_id,
                        is_tagged: local_tagged || tagged,
                    })
                })
                .context(
                    "Sign in to Tailscale on an untagged device and use the IPv4 address of an untagged device on the same account",
                )?;
            if let Some(expected) = expected_peer_id {
                ensure!(
                    peer.id == expected,
                    "Peer identity at {addr} does not match expected node ID"
                );
            }
            Ok(peer)
        }
        Provider::NetBird | Provider::WireGuard => {
            let name = snapshot.provider.as_str();
            ensure!(snapshot.healthy, "Check {name} before enrolling peers");
            ensure!(
                snapshot.provider != Provider::WireGuard || expected_management_url.is_none(),
                "managementUrl is not applicable to WireGuard"
            );
            ensure!(
                management_url_matches(expected_management_url, snapshot.management_url.as_deref()),
                "NetBird management server does not match the pinned managementUrl"
            );
            let _local = snapshot
                .local
                .as_ref()
                .with_context(|| format!("Missing local {name} peer identity"))?;
            let peer = snapshot
                .all_peers()
                .find(|p| p.primary_ip == Some(ip))
                .with_context(|| format!("No verified {name} peer at {addr}. Check the public key, address and route"))?;
            ensure!(
                valid_wg_pubkey(&peer.id),
                "{name} peer at {addr} has an invalid WireGuard publicKey"
            );
            match expected_peer_id {
                Some(expected) => {
                    ensure!(
                        valid_wg_pubkey(expected),
                        "Expected {name} peer key must be a valid WireGuard publicKey"
                    );
                    ensure!(
                        peer.id == expected,
                        "{name} peer publicKey at {addr} does not match the pinned key"
                    );
                }
                None => {
                    ensure!(
                        peer.is_self,
                        "{name} remote peer enrollment requires an explicit verified --key <PUBLIC_KEY> (no IP-only trust)"
                    );
                }
            }
            Ok(peer)
        }
    }
}

/// Pure hub-identity verification for workers (`worker.rs`).
/// Returns the verified local IPv4 address string on success, failing closed
/// if the provider daemon is unhealthy, the control plane changed, or the hub
/// IP no longer maps to the pinned peer identity (`cfg["node"]`).
pub(crate) fn verify_hub_peer(cfg: &Value, snapshot: &DiscoverySnapshot) -> Result<String> {
    let provider = provider_config(cfg)?;
    ensure!(
        provider.provider == snapshot.provider && provider.interface == snapshot.interface,
        "Network provider mismatch"
    );
    let pinned_node = non_empty_str(&cfg["node"]).unwrap_or("");
    let host_ip = reqwest::Url::parse(non_empty_str(&cfg["url"]).unwrap_or(""))
        .ok()
        .and_then(|url| {
            url.host_str()
                .and_then(|h| h.trim_matches(['[', ']']).parse::<Ipv4Addr>().ok())
        });
    let local_ip = snapshot.local.as_ref().and_then(|l| l.primary_ip);

    let (running, node_ok, peer_match) = match snapshot.provider {
        Provider::Tailscale => {
            let node_ok = !pinned_node.is_empty();
            let peer_match = host_ip.is_some_and(|ip| {
                snapshot
                    .all_peers()
                    .any(|p| p.id == pinned_node && p.has_ip(ip))
            });
            (snapshot.healthy, node_ok, peer_match)
        }
        Provider::NetBird | Provider::WireGuard => {
            let mgmt_ok = management_url_matches(
                provider.management_url.as_deref(),
                snapshot.management_url.as_deref(),
            );
            let node_ok = valid_wg_pubkey(pinned_node);
            let peer_match = node_ok
                && host_ip.is_some_and(|ip| {
                    snapshot
                        .all_peers()
                        .any(|p| p.id == pinned_node && p.has_ip(ip))
                });
            (snapshot.healthy && mgmt_ok, node_ok, peer_match)
        }
    };

    ensure!(
        scheduler::worker::verify_hub_identity(running, node_ok, peer_match, local_ip.is_some()),
        if !running || !node_ok {
            match snapshot.provider {
                Provider::Tailscale => "Tailnet unavailable",
                Provider::NetBird => "NetBird unavailable",
                Provider::WireGuard => "WireGuard unavailable",
            }
        } else if !peer_match {
            "Hub identity changed"
        } else {
            "No private address"
        }
    );
    Ok(local_ip.unwrap().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde_json::json;

    fn key(byte: u8) -> String {
        STANDARD.encode([byte; 32])
    }

    fn netbird_status(hub_key: &str, worker_key: &str) -> Value {
        json!({
            "daemonStatus": "Connected",
            "management": {
                "url": "https://api.netbird.io:443",
                "connected": true,
                "error": ""
            },
            "signal": {
                "url": "https://signal.netbird.io:443",
                "connected": true,
                "error": ""
            },
            "netbirdIp": "100.70.0.10/16",
            "publicKey": worker_key,
            "fqdn": "worker-1.netbird.cloud",
            "peers": {
                "total": 1,
                "connected": 1,
                "details": [
                    {
                        "fqdn": "hub-1.netbird.cloud",
                        "netbirdIp": "100.70.0.1",
                        "publicKey": hub_key,
                        "status": "Connected"
                    }
                ]
            }
        })
    }

    #[test]
    fn provider_config_preserves_tailscale_default_and_rejects_ambiguity() {
        let ts = json!({"tailscale": "tailscale"});
        let parsed = provider_config(&ts).unwrap();
        assert_eq!(parsed, ProviderConfig::tailscale("tailscale"));

        let nb = json!({
            "network": {
                "provider": "netbird",
                "cli": "/usr/local/bin/netbird",
                "managementUrl": "https://api.netbird.io:443/"
            }
        });
        let parsed = provider_config(&nb).unwrap();
        assert_eq!(
            parsed,
            ProviderConfig::netbird(
                "/usr/local/bin/netbird",
                Some("https://api.netbird.io:443".into())
            )
        );

        for bad in [
            json!({"netbird": "netbird"}),
            json!({"network": {"provider": "wireguard", "cli": "wg"}}),
            json!({"network": "netbird"}),
            json!({"tailscale": "tailscale", "network": {"provider": "netbird", "cli": "netbird"}}),
            json!({"netbird": "netbird", "network": {"provider": "tailscale", "cli": "tailscale"}}),
            json!({"network": {"provider": "tailscale", "cli": "tailscale", "managementUrl": "https://x"}}),
            json!({"network": {"provider": "netbird", "cli": "netbird", "managementUrl": "not-a-url"}}),
            json!({"network": {"provider": "netbird"}}),
        ] {
            assert!(provider_config(&bad).is_err(), "expected failure for {bad}");
        }
    }

    #[test]
    fn worker_verify_hub_peer_supports_netbird_and_fails_closed() {
        let hub_key = key(7);
        let worker_key = key(9);
        let cfg = json!({
            "url": "http://100.70.0.1:8787",
            "node": hub_key,
            "network": {
                "provider": "netbird",
                "cli": "netbird",
                "managementUrl": "https://api.netbird.io:443"
            }
        });
        let snap = netbird::parse_status(&netbird_status(&hub_key, &worker_key));
        assert_eq!(verify_hub_peer(&cfg, &snap).unwrap(), "100.70.0.10");

        // Lazy-connection Idle hub peer still passes worker verification when key+IP match.
        let mut idle = netbird_status(&hub_key, &worker_key);
        idle["peers"]["details"][0]["status"] = json!("Idle");
        let idle_snap = netbird::parse_status(&idle);
        assert_eq!(verify_hub_peer(&cfg, &idle_snap).unwrap(), "100.70.0.10");

        // Changed hub key, management disconnect, management URL drift, or wrong IP fail closed.
        let mut swapped = netbird_status(&key(8), &worker_key);
        assert!(verify_hub_peer(&cfg, &netbird::parse_status(&swapped)).is_err());

        swapped = netbird_status(&hub_key, &worker_key);
        swapped["management"]["connected"] = json!(false);
        assert!(verify_hub_peer(&cfg, &netbird::parse_status(&swapped)).is_err());

        swapped = netbird_status(&hub_key, &worker_key);
        swapped["management"]["url"] = json!("https://other.example:443");
        assert!(verify_hub_peer(&cfg, &netbird::parse_status(&swapped)).is_err());

        swapped = netbird_status(&hub_key, &worker_key);
        swapped["peers"]["details"][0]["netbirdIp"] = json!("100.70.0.99");
        assert!(verify_hub_peer(&cfg, &netbird::parse_status(&swapped)).is_err());

        // Tailscale worker verification parity: preserves default config format.
        let ts_cfg = json!({
            "url": "http://100.64.0.2:8787",
            "node": "hub-node",
            "tailscale": "tailscale"
        });
        let ts_status = json!({
            "BackendState": "Running",
            "Self": {"ID": "worker-node", "UserID": 5, "TailscaleIPs": ["100.64.0.1"]},
            "Peer": {"p": {"ID": "hub-node", "UserID": 5, "TailscaleIPs": ["100.64.0.2"]}}
        });
        assert_eq!(
            verify_hub_peer(&ts_cfg, &tailscale::parse_status(&ts_status)).unwrap(),
            "100.64.0.1"
        );
        let mut ts_wrong = ts_status.clone();
        ts_wrong["Peer"]["p"]["ID"] = json!("other-node");
        assert!(verify_hub_peer(&ts_cfg, &tailscale::parse_status(&ts_wrong)).is_err());
    }

    #[test]
    fn enrollment_rejects_ip_only_trust_for_remote_netbird_peers() {
        let hub_key = key(11);
        let worker_key = key(12);
        let snap = netbird::parse_status(&netbird_status(&hub_key, &worker_key));

        // Self enrollment succeeds without --key (verified directly by local daemon),
        // and also verifies --key when provided.
        assert_eq!(
            verify_enrollment_peer(
                &snap,
                "100.70.0.10",
                None,
                Some("https://api.netbird.io:443")
            )
            .unwrap()
            .id,
            worker_key
        );
        assert!(verify_enrollment_peer(
            &snap,
            "100.70.0.10",
            Some(&hub_key),
            Some("https://api.netbird.io:443")
        )
        .is_err());

        // Remote peer MUST fail closed without explicit --key.
        assert!(verify_enrollment_peer(
            &snap,
            "100.70.0.1",
            None,
            Some("https://api.netbird.io:443")
        )
        .is_err());
        // Remote peer with wrong key fails closed.
        assert!(verify_enrollment_peer(
            &snap,
            "100.70.0.1",
            Some(&key(99)),
            Some("https://api.netbird.io:443")
        )
        .is_err());
        // Remote peer with matching key succeeds.
        assert_eq!(
            verify_enrollment_peer(
                &snap,
                "100.70.0.1",
                Some(&hub_key),
                Some("https://api.netbird.io:443")
            )
            .unwrap()
            .id,
            hub_key
        );
    }
}
