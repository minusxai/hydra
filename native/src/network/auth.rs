// Peer identity verification (Tailscale, NetBird or WireGuard),
// tailnet member refresh and hub access ACLs.
use super::{
    identity::{self, DiscoverySnapshot, PeerTrust, Provider},
    text, Input,
};
use anyhow::Result;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    net::Ipv4Addr,
    sync::{Arc, RwLock},
    thread,
    time::{Duration, Instant},
};

pub(super) type Snapshot<T> = Arc<RwLock<(Instant, T)>>;

pub(super) fn refresh<T: Send + Sync + 'static>(
    seconds: u64,
    read: impl Fn() -> Result<T> + Send + 'static,
) -> Result<Snapshot<T>> {
    let data = Arc::new(RwLock::new((Instant::now(), read()?)));
    let copy = data.clone();
    thread::spawn(move || loop {
        thread::sleep(Duration::from_secs(seconds));
        // One failed reading keeps the last answer. Its age still ends access if none succeeds.
        if let Ok(next) = read() {
            *copy.write().unwrap() = (Instant::now(), next);
        }
    });
    Ok(data)
}

/// A directly administered WireGuard address can change owners immediately.
/// Read its binding for each request and never reuse a stale map after failure.
/// Managed networks retain their existing bounded-age daemon snapshots.
pub(super) fn authorizer(
    cfg: Value,
    provider: identity::ProviderConfig,
) -> Result<impl Fn(&Input) -> Result<Option<String>>> {
    let direct = provider.provider == Provider::WireGuard;
    let read = {
        let cfg = cfg.clone();
        move || {
            let snapshot = identity::read_snapshot(&provider, 4)?;
            if direct && !identity::pinned_hub_matches(&cfg, &snapshot) {
                anyhow::bail!("WireGuard hub address or public key changed");
            }
            Ok(peers_from_snapshot(&cfg, &snapshot))
        }
    };
    let cached = if direct {
        read()?;
        None
    } else {
        Some(refresh(15, read.clone())?)
    };
    // Serialize CLI calls. Concurrent requests may share a check only if
    // it started after they arrived. A failed read never extends access.
    let latest = std::sync::Mutex::new(None);
    Ok(move |req: &Input| {
        let Some(cache) = &cached else {
            if !host_allowed(&cfg, req)
                || !req.origin_ok()
                || !req.remote.parse().is_ok_and(identity::private_address)
            {
                return Ok(None);
            }
            let arrived = Instant::now();
            let mut guard = latest
                .lock()
                .map_err(|_| anyhow::anyhow!("Identity unavailable"))?;
            let (started, allowed) = guard.get_or_insert_with(|| (arrived, HashMap::new()));
            if *started <= arrived {
                let now = Instant::now();
                allowed.clear();
                *allowed = read()?;
                *started = now;
            }
            return Ok(access_at(&cfg, allowed, req, 0).map(str::to_owned));
        };
        let guard = cache
            .read()
            .map_err(|_| anyhow::anyhow!("Identity unavailable"))?;
        let elapsed = guard.0.elapsed();
        let age_ms = u64::try_from(elapsed.as_millis())
            .unwrap_or(u64::MAX)
            .saturating_add(u64::from(elapsed.subsec_nanos() % 1_000_000 > 0));
        Ok(access_at(&cfg, &guard.1, req, age_ms).map(str::to_owned))
    })
}

fn tagged(p: &Value) -> bool {
    !p["Tags"].is_null() && !p["Tags"].as_array().is_some_and(Vec::is_empty)
}

pub(super) fn peers_from_snapshot(
    cfg: &Value,
    snapshot: &DiscoverySnapshot,
) -> HashMap<String, String> {
    let mut allowed = HashMap::new();
    let Ok(provider) = identity::provider_kind(cfg) else {
        return allowed;
    };
    if provider != snapshot.provider {
        return allowed;
    }
    let Some(hub_ip) = cfg["ip"].as_str().and_then(|s| s.parse::<Ipv4Addr>().ok()) else {
        return allowed;
    };
    let self_has_hub_ip = snapshot.local.as_ref().is_some_and(|l| l.has_ip(hub_ip));
    match snapshot.provider {
        Provider::Tailscale => {
            let backend_running = snapshot.healthy;
            for peer in snapshot.all_peers() {
                let node = (!peer.id.is_empty()).then_some(peer.id.as_str());
                let found = node.and_then(|node| {
                    cfg["devices"]
                        .as_object()
                        .and_then(|devices| devices.iter().find(|(_, d)| d["node"] == node))
                });
                let expected_owner = found
                    .map(|(_, spec)| {
                        spec.get("inferenceOwner")
                            .or_else(|| spec.get("workerOwner"))
                            .unwrap_or(&cfg["owner"])
                            .as_u64()
                            .unwrap_or(0)
                    })
                    .unwrap_or(0);
                let PeerTrust::Tailscale { user_id, tagged } = peer.trust else {
                    continue;
                };
                if scheduler::network::peer_trusted(scheduler::network::PeerTrustInput {
                    backend_running,
                    address_ok: self_has_hub_ip && peer.primary_ip.is_some(),
                    known: found.is_some(),
                    expected_owner,
                    peer_uid: user_id,
                    is_tagged: tagged,
                }) {
                    allowed.insert(
                        peer.primary_ip.unwrap().to_string(),
                        found.unwrap().0.clone(),
                    );
                }
            }
        }
        Provider::NetBird | Provider::WireGuard => {
            if provider == Provider::WireGuard
                && cfg["network"]["interface"].as_str() != snapshot.interface.as_deref()
            {
                return allowed;
            }
            if !snapshot.healthy
                || !identity::pinned_hub_matches(cfg, snapshot)
                || cfg.get("owner").is_some_and(|v| !v.is_null())
            {
                return allowed;
            }
            let Ok(expected_mgmt) = identity::configured_management_url(cfg) else {
                return allowed;
            };
            if !identity::management_url_matches(
                expected_mgmt.as_deref(),
                snapshot.management_url.as_deref(),
            ) {
                return allowed;
            }
            let Some(devices) = cfg["devices"].as_object() else {
                return allowed;
            };
            // Reject duplicate pinned keys across device entries (fail closed on ambiguity).
            let mut key_counts: HashMap<&str, usize> = HashMap::new();
            for spec in devices.values() {
                if let Some(node) = spec["node"].as_str() {
                    *key_counts.entry(node).or_default() += 1;
                }
            }
            for peer in snapshot.all_peers() {
                let Some(ip) = peer.primary_ip else {
                    continue;
                };
                if !identity::valid_wg_pubkey(&peer.id) {
                    continue;
                }
                match (&peer.trust, provider) {
                    (PeerTrust::NetBird { connected }, Provider::NetBird)
                        if peer.is_self || *connected => {}
                    (PeerTrust::WireGuard, Provider::WireGuard) => (),
                    _ => continue,
                }
                if key_counts.get(peer.id.as_str()).copied().unwrap_or(0) != 1 {
                    continue;
                }
                let Some((dev_id, spec)) = devices
                    .iter()
                    .find(|(_, d)| d["node"].as_str() == Some(peer.id.as_str()))
                else {
                    continue;
                };
                // Never interpret Tailscale numeric owner fields on NetBird devices.
                if spec.get("workerOwner").is_some_and(|v| !v.is_null())
                    || spec.get("inferenceOwner").is_some_and(|v| !v.is_null())
                {
                    continue;
                }
                allowed.insert(ip.to_string(), dev_id.clone());
            }
        }
    }
    allowed
}

#[cfg(test)]
pub(super) fn peers(cfg: &Value, status: &Value) -> HashMap<String, String> {
    let snapshot = identity::tailscale::parse_status(status);
    peers_from_snapshot(cfg, &snapshot)
}

pub(super) fn members(status: &Value) -> HashSet<String> {
    let mut users = HashSet::new();
    let running = status["BackendState"] == "Running";
    let suffix = text(&status["CurrentTailnet"]["MagicDNSSuffix"]).ok();
    for p in status["Peer"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
    {
        let dns_ok = suffix.is_some_and(|suffix| {
            p["DNSName"]
                .as_str()
                .is_some_and(|s| s.ends_with(&format!(".{suffix}.")))
        });
        let uid = p["UserID"].as_u64();
        let login = uid.and_then(|id| text(&status["User"][id.to_string()]["LoginName"]).ok());
        if scheduler::network::tailnet_member_trusted(scheduler::network::TailnetMemberInput {
            running,
            has_suffix: suffix.is_some(),
            sharee: p["ShareeNode"] == true,
            tagged: tagged(p),
            dns_ok,
            has_uid: uid.is_some(),
            has_login: login.is_some(),
        }) {
            users.insert(login.unwrap().to_owned());
        }
    }
    users
}

fn host_allowed(cfg: &Value, req: &Input) -> bool {
    cfg["hosts"].as_array().is_some_and(|hosts| {
        hosts.iter().any(|h| {
            h.as_str()
                .is_some_and(|s| format!("{s}:{}", cfg["port"]) == req.header("host"))
        })
    })
}

pub(super) fn access_at<'a>(
    cfg: &Value,
    allowed: &'a HashMap<String, String>,
    req: &Input,
    age_ms: u64,
) -> Option<&'a str> {
    let id = allowed.get(&req.remote);
    let host_ok = host_allowed(cfg, req);
    let has_origin = req.headers.contains_key("origin");
    let origin_matches = req.header("origin") == format!("http://{}", req.header("host"));
    let is_restricted = id.is_some_and(|id| {
        let device = &cfg["devices"][id];
        !device["inferenceOwner"].is_null()
            || !device["workerOwner"].is_null()
            || device["workerOnly"] == true
            || device["inferenceOnly"] == true
    });
    if scheduler::network::hub_access_allowed(scheduler::network::HubAccessInput {
        age_ms,
        peer_known: id.is_some(),
        host_ok,
        has_origin,
        origin_matches,
        is_restricted,
        is_report: req.path == "/api/report",
        is_post: req.method == "POST",
    }) {
        id.map(String::as_str)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use bytes::Bytes;
    use serde_json::json;

    #[test]
    fn a_failed_refresh_keeps_the_last_answer_and_its_age() {
        let calls = std::sync::atomic::AtomicU32::new(0);
        let data = refresh(0, move || {
            thread::sleep(Duration::from_millis(5));
            match calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => Ok(HashSet::from(["a"])),
                _ => anyhow::bail!("busy"),
            }
        })
        .unwrap();
        let first = data.read().unwrap().0;
        thread::sleep(Duration::from_millis(60));
        let now = data.read().unwrap();
        assert!(now.1.contains("a") && now.0 == first);
    }

    fn input(path: &str) -> Input {
        Input {
            path: path.into(),
            method: "POST".into(),
            headers: HashMap::from([
                ("host".into(), "hub:1234".into()),
                ("tailscale-user-login".into(), "member".into()),
            ]),
            remote: "100.64.1.1".into(),
            body: Bytes::new(),
        }
    }

    #[test]
    fn membership_is_local_and_untagged() {
        let mut status = json!({"BackendState":"Running","CurrentTailnet":{"MagicDNSSuffix":"example.test"},
            "Self":{"TailscaleIPs":["100.64.1.2"]},"Peer":{"one":{"UserID":1,"ID":"abc","DNSName":"host.example.test.","TailscaleIPs":["100.64.1.1"]}},"User":{"1":{"LoginName":"member"}}});
        let cfg = json!({"ip":"100.64.1.2","owner":2,"devices":{"a":{"node":"abc","workerOwner":1}},"hosts":["hub"],"port":1234});
        assert!(members(&status).contains("member"));
        let allowed = peers(&cfg, &status);
        assert_eq!(
            access_at(&cfg, &allowed, &input("/api/report"), 0),
            Some("a")
        );
        assert!(access_at(&cfg, &allowed, &input("/api/jobs"), 0).is_none());
        status["Peer"]["one"]["ShareeNode"] = json!(true);
        assert!(members(&status).is_empty());
        status["Peer"]["one"]["Tags"] = json!(["tag:ci"]);
        assert!(peers(&cfg, &status).is_empty());
        status["Peer"]["one"]["Tags"] = json!([]);
        status["Peer"]["one"]["UserID"] = json!(2);
        assert!(peers(&cfg, &status).is_empty());
    }

    fn wg_key(byte: u8) -> String {
        STANDARD.encode([byte; 32])
    }

    fn netbird_fixture() -> (Value, Value) {
        let status = json!({
            "daemonStatus": "Connected",
            "management": {
                "url": "https://api.netbird.io:443",
                "connected": true,
                "error": ""
            },
            "netbirdIp": "100.70.1.1/16",
            "publicKey": wg_key(1),
            "fqdn": "hub.netbird.cloud",
            "peers": {
                "total": 3,
                "connected": 2,
                "details": [
                    {
                        "fqdn": "op.netbird.cloud",
                        "netbirdIp": "100.70.1.2",
                        "publicKey": wg_key(2),
                        "status": "Connected"
                    },
                    {
                        "fqdn": "worker.netbird.cloud",
                        "netbirdIp": "100.70.1.3",
                        "publicKey": wg_key(3),
                        "status": "Connected"
                    },
                    {
                        "fqdn": "untrusted.netbird.cloud",
                        "netbirdIp": "100.70.1.4",
                        "publicKey": wg_key(4),
                        "status": "Connected"
                    }
                ]
            }
        });
        let cfg = json!({
            "ip": "100.70.1.1",
            "port": 8787,
            "hosts": ["100.70.1.1", "hub", "hub.netbird.cloud"],
            "network": {
                "provider": "netbird",
                "cli": "netbird",
                "managementUrl": "https://api.netbird.io:443"
            },
            "devices": {
                "local": {"node": wg_key(1), "name": "hub", "cpu": 2, "ram": 2, "disk": 4},
                "op": {"node": wg_key(2), "name": "op", "cpu": 2, "ram": 2, "disk": 4},
                "worker": {"node": wg_key(3), "name": "worker", "workerOnly": true, "cpu": 2, "ram": 2, "disk": 4}
            }
        });
        (cfg, status)
    }

    fn nb_req(remote: &str, method: &str, path: &str) -> Input {
        Input {
            path: path.into(),
            method: method.into(),
            headers: HashMap::from([("host".into(), "hub:8787".into())]),
            remote: remote.into(),
            body: Bytes::new(),
        }
    }

    #[test]
    fn netbird_pins_verified_keys_restricts_worker_only_and_fails_closed() {
        let (cfg, status) = netbird_fixture();
        identity::validate_hub_config(&cfg).unwrap();
        let mut missing = cfg.clone();
        missing["devices"].as_object_mut().unwrap().remove("local");
        assert!(identity::validate_hub_config(&missing)
            .err()
            .unwrap()
            .to_string()
            .contains("devices.local.node"));
        let snap = identity::netbird::parse_status(&status);
        let allowed = peers_from_snapshot(&cfg, &snap);

        assert_eq!(allowed.get("100.70.1.1").map(String::as_str), Some("local"));
        assert_eq!(allowed.get("100.70.1.2").map(String::as_str), Some("op"));
        assert_eq!(
            allowed.get("100.70.1.3").map(String::as_str),
            Some("worker")
        );
        // Unenrolled peer on the same NetBird network is denied.
        assert!(!allowed.contains_key("100.70.1.4"));

        // Operator peer can access control routes; workerOnly peer can only POST /api/report.
        assert_eq!(
            access_at(
                &cfg,
                &allowed,
                &nb_req("100.70.1.2", "POST", "/api/jobs"),
                0
            ),
            Some("op")
        );
        assert_eq!(
            access_at(
                &cfg,
                &allowed,
                &nb_req("100.70.1.3", "POST", "/api/report"),
                0
            ),
            Some("worker")
        );
        assert!(access_at(
            &cfg,
            &allowed,
            &nb_req("100.70.1.3", "POST", "/api/jobs"),
            0
        )
        .is_none());
        assert!(access_at(&cfg, &allowed, &nb_req("100.70.1.3", "GET", "/"), 0).is_none());
        // Stale snapshot > 30s fails closed.
        assert!(access_at(
            &cfg,
            &allowed,
            &nb_req("100.70.1.2", "POST", "/api/jobs"),
            30_001
        )
        .is_none());

        // A different local key at the same IP invalidates every enrollment.
        let mut changed = status.clone();
        changed["publicKey"] = json!(wg_key(98));
        assert!(peers_from_snapshot(&cfg, &identity::netbird::parse_status(&changed)).is_empty());

        for role in ["workerOnly", "inferenceOnly"] {
            let mut invalid = cfg.clone();
            invalid["devices"]["worker"][role] = json!("true");
            assert!(identity::validate_hub_config(&invalid).is_err());
        }

        // Key rotation / IP spoofing fails closed (no IP-only trust).
        let mut rotated = status.clone();
        rotated["peers"]["details"][0]["publicKey"] = json!(wg_key(99));
        let allowed = peers_from_snapshot(&cfg, &identity::netbird::parse_status(&rotated));
        assert!(!allowed.contains_key("100.70.1.2"));

        // Disconnected or Idle remote peer fails closed at hub runtime.
        for state in ["Disconnected", "Idle", "Connecting", ""] {
            let mut down = status.clone();
            down["peers"]["details"][0]["status"] = json!(state);
            let allowed = peers_from_snapshot(&cfg, &identity::netbird::parse_status(&down));
            assert!(
                !allowed.contains_key("100.70.1.2"),
                "expected deny for peer status {state}"
            );
        }

        // Management disconnect, management URL mismatch, or hub IP mismatch fail closed.
        let mut mgmt_down = status.clone();
        mgmt_down["management"]["connected"] = json!(false);
        assert!(peers_from_snapshot(&cfg, &identity::netbird::parse_status(&mgmt_down)).is_empty());

        let mut wrong_mgmt = status.clone();
        wrong_mgmt["management"]["url"] = json!("https://other.netbird.example:443");
        assert!(
            peers_from_snapshot(&cfg, &identity::netbird::parse_status(&wrong_mgmt)).is_empty()
        );

        let mut wrong_hub_ip = status.clone();
        wrong_hub_ip["netbirdIp"] = json!("100.70.9.9/16");
        assert!(
            peers_from_snapshot(&cfg, &identity::netbird::parse_status(&wrong_hub_ip)).is_empty()
        );

        // Synthetic Tailscale owner on NetBird hub fails closed completely.
        let mut synthetic_owner = cfg.clone();
        synthetic_owner["owner"] = json!(1);
        assert!(peers_from_snapshot(&synthetic_owner, &snap).is_empty());

        // Tailscale numeric workerOwner/inferenceOwner on NetBird device fails closed for that device.
        let mut numeric_worker = cfg.clone();
        numeric_worker["devices"]["worker"]["workerOwner"] = json!(1);
        let allowed = peers_from_snapshot(&numeric_worker, &snap);
        assert!(!allowed.contains_key("100.70.1.3"));
        assert!(allowed.contains_key("100.70.1.2"));

        // Duplicate pinned key across two enrolled devices fails closed for that key.
        let mut dup = cfg.clone();
        dup["devices"]["clone"] = json!({"node": wg_key(2), "name": "clone"});
        let allowed = peers_from_snapshot(&dup, &snap);
        assert!(!allowed.contains_key("100.70.1.2"));
        assert!(allowed.contains_key("100.70.1.3"));
    }
}
