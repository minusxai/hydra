// NetBird `netbird status --json` adapter for the narrow discovery boundary.
// Validates WireGuard public keys, management control-plane health, IPv4
// addresses, and fails closed on duplicate or colliding peer identities.
use super::{DiscoveredPeer, DiscoverySnapshot, PeerTrust, Provider};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
use std::{collections::HashMap, net::Ipv4Addr};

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

/// Strictly parse NetBird's `netbirdIp` string (either `a.b.c.d` or
/// `a.b.c.d/prefix` with `1 <= prefix <= 32`). Rejects IPv6, unspecified,
/// broadcast, multicast, whitespace, and malformed CIDR suffixes.
pub(crate) fn parse_netbird_ipv4(raw: &str) -> Option<Ipv4Addr> {
    if raw.is_empty() || raw.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let ip_part = match raw.split_once('/') {
        Some((ip, prefix)) => {
            let bits: u8 = prefix.parse().ok()?;
            if !(1..=32).contains(&bits) {
                return None;
            }
            ip
        }
        None => raw,
    };
    let ip: Ipv4Addr = ip_part.parse().ok()?;
    if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
        return None;
    }
    Some(ip)
}

fn fqdn_parts(raw: Option<&str>) -> (String, Option<String>) {
    let Some(fqdn) = raw.map(|s| s.trim_end_matches('.')).filter(|s| {
        !s.is_empty()
            && !s
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    }) else {
        return (String::new(), None);
    };
    let host = fqdn
        .split('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(fqdn)
        .to_owned();
    (host, Some(fqdn.to_owned()))
}

fn parse_optional_connected_field(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s == "Connected",
        Some(_) => false,
    }
}

pub(crate) fn parse_status(status: &Value) -> DiscoverySnapshot {
    let empty = |healthy| DiscoverySnapshot {
        provider: Provider::NetBird,
        healthy,
        management_url: None,
        local: None,
        peers: Vec::new(),
    };
    let Some(root) = status.as_object() else {
        return empty(false);
    };

    // Control-plane health: management must be connected with no error and a
    // non-empty management URL. Optional daemonStatus / status fields must say
    // "Connected" when present.
    let Some(mgmt) = root.get("management").and_then(Value::as_object) else {
        return empty(false);
    };
    let mgmt_connected = mgmt.get("connected").and_then(Value::as_bool) == Some(true);
    let mgmt_error_ok = match mgmt.get("error") {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        Some(_) => false,
    };
    let management_url = mgmt
        .get("url")
        .and_then(Value::as_str)
        .and_then(|url| super::validate_management_url(url).ok());
    let daemon_ok = parse_optional_connected_field(root.get("daemonStatus"))
        && parse_optional_connected_field(root.get("status"));

    // Validate peers container shape: missing/null or object with null/array details.
    let (peers_shape_ok, raw_details) = match root.get("peers") {
        None | Some(Value::Null) => (true, None),
        Some(Value::Object(peers_obj)) => match peers_obj.get("details") {
            None | Some(Value::Null) => (true, None),
            Some(Value::Array(arr)) => (true, Some(arr.as_slice())),
            Some(_) => (false, None),
        },
        Some(_) => (false, None),
    };

    // Count each address and key before dropping incomplete records. If an
    // invalid peer also claims an enrolled address, that address is ambiguous.
    let mut key_counts = HashMap::new();
    let mut ip_counts = HashMap::new();
    let mut parse_peer = |item: &Value, is_self: bool| {
        let key = item["publicKey"].as_str().filter(|k| valid_wg_pubkey(k));
        let ip = item["netbirdIp"].as_str().and_then(parse_netbird_ipv4);
        if let Some(key) = key {
            *key_counts.entry(key.to_owned()).or_insert(0usize) += 1;
        }
        if let Some(ip) = ip {
            *ip_counts.entry(ip).or_insert(0usize) += 1;
        }
        let (key, ip) = (key?, ip?);
        let (hostname, dns_name) = fqdn_parts(item["fqdn"].as_str());
        let connected = if is_self {
            mgmt_connected && daemon_ok
        } else {
            item["status"] == "Connected"
        };
        Some(DiscoveredPeer {
            id: key.to_owned(),
            primary_ip: Some(ip),
            ips: vec![ip],
            hostname,
            dns_name,
            is_self,
            trust: PeerTrust::NetBird { connected },
        })
    };
    let local = parse_peer(status, true);
    let mut peers: Vec<_> = raw_details
        .into_iter()
        .flatten()
        .filter_map(|item| parse_peer(item, false))
        .collect();
    let unique = |p: &DiscoveredPeer| {
        key_counts.get(&p.id) == Some(&1)
            && p.primary_ip
                .is_some_and(|ip| ip_counts.get(&ip) == Some(&1))
    };
    let local = local.filter(unique);
    peers.retain(unique);

    let healthy = mgmt_connected
        && mgmt_error_ok
        && management_url.is_some()
        && daemon_ok
        && peers_shape_ok
        && local.is_some();

    DiscoverySnapshot {
        provider: Provider::NetBird,
        healthy,
        management_url,
        local,
        peers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(byte: u8) -> String {
        STANDARD.encode([byte; 32])
    }

    fn fixture() -> Value {
        json!({
            "cliVersion": "0.37.1",
            "daemonVersion": "0.37.1",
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
            "netbirdIp": "100.70.63.243/16",
            "publicKey": key(1),
            "fqdn": "hub.netbird.cloud",
            "peers": {
                "total": 2,
                "connected": 1,
                "details": [
                    {
                        "fqdn": "worker-a.netbird.cloud",
                        "netbirdIp": "100.70.14.71",
                        "publicKey": key(2),
                        "status": "Connected",
                        "connectionType": "P2P"
                    },
                    {
                        "fqdn": "worker-b.netbird.cloud",
                        "netbirdIp": "100.70.14.72/16",
                        "publicKey": key(3),
                        "status": "Idle"
                    }
                ]
            }
        })
    }

    #[test]
    fn validates_wireguard_pubkeys_and_netbird_ipv4s_strictly() {
        assert!(valid_wg_pubkey(&key(5)));
        for bad in [
            "",
            "short",
            "100.70.14.71",
            &STANDARD.encode([0u8; 32]),
            &STANDARD.encode([1u8; 31]),
            &format!("{} ", key(5)),
        ] {
            assert!(!valid_wg_pubkey(bad), "expected invalid pubkey: {bad}");
        }

        assert_eq!(
            parse_netbird_ipv4("100.70.63.243/16"),
            Some("100.70.63.243".parse().unwrap())
        );
        assert_eq!(
            parse_netbird_ipv4("100.70.14.71"),
            Some("100.70.14.71".parse().unwrap())
        );
        for bad in [
            "",
            "0.0.0.0/16",
            "255.255.255.255",
            "224.0.0.1",
            "100.70.14.71/0",
            "100.70.14.71/33",
            "100.70.14.71/16/8",
            "fd00::1/64",
            " 100.70.14.71",
        ] {
            assert!(
                parse_netbird_ipv4(bad).is_none(),
                "expected invalid ip: {bad}"
            );
        }
    }

    #[test]
    fn parses_official_netbird_status_json() {
        let snap = parse_status(&fixture());
        assert_eq!(snap.provider, Provider::NetBird);
        assert!(snap.healthy);
        assert_eq!(
            snap.management_url.as_deref(),
            Some("https://api.netbird.io:443")
        );
        let local = snap.local.unwrap();
        assert_eq!(local.id, key(1));
        assert_eq!(local.primary_ip, Some("100.70.63.243".parse().unwrap()));
        assert_eq!(local.hostname, "hub");
        assert_eq!(local.dns_name.as_deref(), Some("hub.netbird.cloud"));
        assert!(local.is_self);

        assert_eq!(snap.peers.len(), 2);
        assert_eq!(snap.peers[0].id, key(2));
        assert_eq!(
            snap.peers[0].primary_ip,
            Some("100.70.14.71".parse().unwrap())
        );
        assert_eq!(snap.peers[0].hostname, "worker-a");
        assert_eq!(snap.peers[0].trust, PeerTrust::NetBird { connected: true });
        assert_eq!(snap.peers[1].trust, PeerTrust::NetBird { connected: false });
    }

    #[test]
    fn fails_closed_on_unhealthy_management_bad_keys_and_collisions() {
        let mut s = fixture();
        s["management"]["connected"] = json!(false);
        assert!(!parse_status(&s).healthy);

        let mut s = fixture();
        s["management"]["error"] = json!("auth expired");
        assert!(!parse_status(&s).healthy);

        let mut s = fixture();
        s["daemonStatus"] = json!("NeedsLogin");
        assert!(!parse_status(&s).healthy);

        let mut s = fixture();
        s["publicKey"] = json!("not-a-wg-key");
        let parsed = parse_status(&s);
        assert!(!parsed.healthy);
        assert!(parsed.local.is_none());

        // Remote peer without a valid publicKey is dropped (no IP-only entry).
        let mut s = fixture();
        s["peers"]["details"][0]["publicKey"] = json!("");
        let parsed = parse_status(&s);
        assert_eq!(parsed.peers.len(), 1);
        assert_eq!(parsed.peers[0].id, key(3));

        // A malformed identity cannot hide a duplicate IP or key.
        let mut s = fixture();
        s["peers"]["details"][1]["publicKey"] = json!("invalid");
        s["peers"]["details"][1]["netbirdIp"] = json!("100.70.14.71");
        assert!(parse_status(&s).peers.is_empty());
        s["peers"]["details"][1]["publicKey"] = json!(key(2));
        s["peers"]["details"][1]["netbirdIp"] = json!("invalid");
        assert!(parse_status(&s).peers.is_empty());

        // Duplicate IP across two remote peers drops both.
        let mut s = fixture();
        s["peers"]["details"][1]["netbirdIp"] = json!("100.70.14.71");
        let parsed = parse_status(&s);
        assert!(parsed.peers.is_empty());

        // Duplicate publicKey across two remote peers drops both.
        let mut s = fixture();
        s["peers"]["details"][1]["publicKey"] = json!(key(2));
        let parsed = parse_status(&s);
        assert!(parsed.peers.is_empty());

        // Remote peer colliding with local IP invalidates local and fails closed.
        let mut s = fixture();
        s["peers"]["details"][0]["netbirdIp"] = json!("100.70.63.243");
        let parsed = parse_status(&s);
        assert!(!parsed.healthy);
        assert!(parsed.local.is_none());
    }

    #[test]
    fn parses_selfhosted_dual_stack_and_null_peer_details() {
        let mut status = json!({
            "cliVersion": "0.86.1",
            "daemonVersion": "0.86.1",
            "daemonStatus": "Connected",
            "management": {
                "url": "http://netbird.internal:8080",
                "connected": true,
                "error": ""
            },
            "signal": {
                "url": "http://netbird.internal:8080",
                "connected": true,
                "error": ""
            },
            "netbirdIp": "100.100.1.10/16",
            "netbirdIpv6": "fd00:1234::10/64",
            "publicKey": key(4),
            "fqdn": "hub.netbird.selfhosted",
            "lazyConnectionEnabled": true,
            "peers": {
                "total": 1,
                "connected": 1,
                "details": [
                    {
                        "fqdn": "worker.netbird.selfhosted",
                        "netbirdIp": "100.100.1.20",
                        "netbirdIpv6": "fd00:1234::20",
                        "publicKey": key(5),
                        "status": "Connected",
                        "connectionType": "P2P"
                    }
                ]
            }
        });
        let snap = parse_status(&status);
        assert!(snap.healthy);
        assert_eq!(
            snap.management_url.as_deref(),
            Some("http://netbird.internal:8080")
        );
        assert_eq!(
            snap.local.as_ref().and_then(|l| l.primary_ip),
            Some("100.100.1.10".parse().unwrap())
        );
        assert_eq!(snap.peers.len(), 1);
        assert_eq!(snap.peers[0].hostname, "worker");
        assert_eq!(snap.peers[0].trust, PeerTrust::NetBird { connected: true });

        // After ACL revocation NetBird 0.86 emits null peer details while keeping
        // the local management session healthy.
        status["peers"] = json!({"total": 0, "connected": 0, "details": null});
        let revoked = parse_status(&status);
        assert!(revoked.healthy);
        assert!(revoked.local.is_some());
        assert!(revoked.peers.is_empty());

        status["daemonStatus"] = json!("Disconnected");
        assert!(!parse_status(&status).healthy);
    }
}
