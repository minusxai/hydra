// Tailscale `tailscale status --json` adapter for the narrow discovery boundary.
use super::{DiscoveredPeer, DiscoverySnapshot, PeerTrust, Provider};
use serde_json::Value;
use std::net::Ipv4Addr;

fn tagged(p: &Value) -> bool {
    !p["Tags"].is_null() && !p["Tags"].as_array().is_some_and(Vec::is_empty)
}

fn parse_peer(p: &Value, is_self: bool) -> Option<DiscoveredPeer> {
    if !p.is_object() {
        return None;
    }
    let raw_ips = p["TailscaleIPs"].as_array();
    let primary_ip = raw_ips
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<Ipv4Addr>().ok());
    let ips = raw_ips
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str()?.parse::<Ipv4Addr>().ok())
        .collect();
    let id = p["ID"].as_str().unwrap_or_default().to_owned();
    let hostname = p["HostName"].as_str().unwrap_or_default().to_owned();
    let dns_name = p["DNSName"]
        .as_str()
        .map(|s| s.trim_end_matches('.'))
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let user_id = p["UserID"].as_u64().unwrap_or(0);
    Some(DiscoveredPeer {
        id,
        primary_ip,
        ips,
        hostname,
        dns_name,
        is_self,
        trust: PeerTrust::Tailscale {
            user_id,
            tagged: tagged(p),
        },
    })
}

pub(crate) fn parse_status(status: &Value) -> DiscoverySnapshot {
    let healthy = status["BackendState"] == "Running";
    let local = parse_peer(&status["Self"], true);
    let peers = status["Peer"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .filter_map(|p| parse_peer(p, false))
        .collect();
    DiscoverySnapshot {
        interface: None,
        provider: Provider::Tailscale,
        healthy,
        management_url: None,
        local,
        peers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_tailscale_self_peers_tags_and_addresses() {
        let status = json!({
            "BackendState": "Running",
            "Self": {
                "ID": "n1",
                "UserID": 42,
                "HostName": "Hub",
                "DNSName": "hub.tailnet.ts.net.",
                "TailscaleIPs": ["100.64.0.1", "fd7a:115c:a1e0::1"]
            },
            "Peer": {
                "k1": {
                    "ID": "n2",
                    "UserID": 42,
                    "HostName": "Worker",
                    "DNSName": "worker.tailnet.ts.net.",
                    "TailscaleIPs": ["100.64.0.2"],
                    "Tags": ["tag:ci"]
                }
            }
        });
        let snap = parse_status(&status);
        assert_eq!(snap.provider, Provider::Tailscale);
        assert!(snap.healthy);
        let local = snap.local.unwrap();
        assert_eq!(local.id, "n1");
        assert_eq!(local.primary_ip, Some("100.64.0.1".parse().unwrap()));
        assert_eq!(local.dns_name.as_deref(), Some("hub.tailnet.ts.net"));
        assert_eq!(
            local.trust,
            PeerTrust::Tailscale {
                user_id: 42,
                tagged: false
            }
        );
        assert_eq!(snap.peers.len(), 1);
        assert_eq!(
            snap.peers[0].trust,
            PeerTrust::Tailscale {
                user_id: 42,
                tagged: true
            }
        );
    }
}
