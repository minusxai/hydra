// Public webhook relay, Tailnet dashboard alias proxy and owner-only dev proxy.
use super::{auth, denied, error, listen, reply, response, text, Input};
use crate::proc::read_stdout;
use anyhow::{anyhow, ensure, Result};
use bytes::Bytes;
use http::{Request, Response};
use http_body_util::BodyExt;
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use std::{collections::HashSet, convert::Infallible, sync::Arc, thread, time::Duration};

fn client(seconds: u64) -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(seconds))
        .build()?)
}

pub fn relay(cfg: Value, route: &str) -> Result<()> {
    let path = route.trim().to_owned();
    ensure!(
        regex::Regex::new("^/[a-f0-9]{64}$")?.is_match(&path),
        "Missing webhook route"
    );
    let url = format!("{}/api/events", text(&cfg["hub"])?);
    let upstream = client(6)?;
    listen("127.0.0.1:9876".parse()?, move |req| {
        match scheduler::network::relay_admit(
            req.path == path,
            req.method == "POST",
            !req.header("x-github-event").is_empty(),
            !req.header("x-hub-signature-256").is_empty(),
            !req.header("x-github-delivery").is_empty(),
        ) {
            scheduler::network::RelayDecision::NotFound => return Ok(reply(404, json!({}))),
            scheduler::network::RelayDecision::Deny => return Ok(denied()),
            scheduler::network::RelayDecision::Forward => {}
        }
        let mut request = upstream
            .post(&url)
            .header("x-hydra", "1")
            .header("content-type", "application/json");
        for key in ["x-github-event", "x-hub-signature-256", "x-github-delivery"] {
            request = request.header(key, req.header(key))
        }
        let status = request.body(req.body).send()?.status().as_u16();
        Ok(reply(status, json!({})))
    })
}

fn named(cfg: &Value, host: &str) -> bool {
    cfg["names"]
        .as_array()
        .is_some_and(|n| n.iter().any(|h| h == host))
}

fn dashboard_at(cfg: &Value, users: &HashSet<String>, req: &Input, cache_age_ms: u64) -> bool {
    let login = req.header("tailscale-user-login");
    let clean_api_path = req
        .path
        .strip_prefix("/api/")
        .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase()));
    let is_private_route = matches!(req.path.as_str(), "/api/report" | "/api/events");
    scheduler::network::dashboard_access(scheduler::network::DashboardAccessInput {
        login_nonempty: !login.is_empty(),
        is_owner: cfg["owner"] == login,
        cache_age_ms,
        in_members: users.contains(login),
        host_named: named(cfg, req.header("host")),
        origin_ok: req.origin_ok(),
        is_root: req.path == "/",
        clean_api_path,
        is_pair: req.path == "/api/pair",
        is_private_route,
    })
}

pub fn alias(cfg: Value) -> Result<()> {
    let tail = cfg["dashboardTailnet"].clone();
    let users = auth::refresh(10, move || {
        if tail.is_null() {
            return Ok(HashSet::new());
        }
        let status = read_stdout(
            text(&tail["cli"])?,
            &[
                &format!("--socket={}", text(&tail["socket"])?),
                "status",
                "--json",
            ],
            4,
        )?;
        Ok(auth::members(&serde_json::from_str(&status)?))
    })?;
    if let Ok(port) = std::env::var("HYDRA_DEV_PORT") {
        development(cfg.clone(), port.parse()?)?;
    }
    let client = client(12)?;
    listen("127.0.0.1:18787".parse()?, move |req| {
        let fresh = users.read().map_err(|_| anyhow!("No membership"))?;
        let age_ms = u64::try_from(fresh.0.elapsed().as_millis()).unwrap_or(u64::MAX);
        if !dashboard_at(&cfg, &fresh.1, &req, age_ms) {
            return Ok(denied());
        }
        drop(fresh);
        let hub = text(&cfg["hub"])?;
        let mut outgoing = client.request(req.method.parse()?, format!("{hub}{}", req.path));
        for k in ["content-type", "x-hydra"] {
            if let Some(v) = req.headers.get(k) {
                outgoing = outgoing.header(k, v)
            }
        }
        if req.path == "/api/pair" && req.headers.contains_key("origin") {
            outgoing = outgoing.header("origin", hub)
        }
        let r = outgoing.body(req.body).send()?;
        let mime = if req.path == "/" && r.status().is_success() {
            "text/html; charset=utf-8"
        } else {
            "application/json"
        };
        Ok(response(r.status().as_u16(), mime, r.bytes()?))
    })
}

// Owner-only development endpoint. Forward upgrades in both directions,
// stripping Tailnet identity headers before the application sees the request.
fn development(cfg: Value, port: u16) -> Result<()> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 18788))?;
    listener.set_nonblocking(true)?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let cfg = Arc::new(cfg);
    thread::spawn(move || {
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            while let Ok((stream, _)) = listener.accept().await {
                let cfg = cfg.clone();
                tokio::spawn(async move {
                    let serve = service_fn(move |req| dev_request(req, port, cfg.clone()));
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), serve)
                        .with_upgrades()
                        .await;
                });
            }
        })
    });
    Ok(())
}

type ProxyBody = http_body_util::combinators::UnsyncBoxBody<Bytes, hyper::Error>;

async fn dev_request(
    mut req: Request<Incoming>,
    port: u16,
    cfg: Arc<Value>,
) -> Result<Response<ProxyBody>, Infallible> {
    let error = |code| {
        error(code, "Development proxy unavailable")
            .map(|b| b.map_err(|never| match never {}).boxed_unsync())
    };
    let h = req.headers();
    let single = |name: &str| {
        let mut it = h.get_all(name).iter();
        let first = it.next()?.to_str().ok()?;
        it.next().is_none().then_some(first)
    };
    let host_opt = single("host");
    let login_opt = single("tailscale-user-login");
    let host = host_opt.unwrap_or_default();
    let login = login_opt.unwrap_or_default();
    if !scheduler::network::dev_proxy_admit(scheduler::network::DevProxyInput {
        single_host: host_opt.is_some(),
        single_login: login_opt.is_some(),
        login_nonempty: !login.is_empty(),
        is_owner: cfg["owner"] == login,
        host_named: named(&cfg, host.strip_suffix(":3030").unwrap_or(host)),
        has_origin: h.contains_key("origin"),
        single_origin_ok: single("origin") == Some(&format!("http://{host}")),
        has_authority: req.uri().authority().is_some(),
    }) {
        return Ok(error(403));
    }
    let keys: Vec<_> = h
        .keys()
        .filter(|k| k.as_str().starts_with("tailscale-"))
        .cloned()
        .collect();
    for k in keys {
        req.headers_mut().remove(k);
    }
    let Ok(socket) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await else {
        return Ok(error(502));
    };
    let Ok((mut sender, connection)) =
        hyper::client::conn::http1::handshake(TokioIo::new(socket)).await
    else {
        return Ok(error(502));
    };
    tokio::spawn(async move {
        let _ = connection.with_upgrades().await;
    });
    let upgrade = hyper::upgrade::on(&mut req);
    let Ok(mut response) = sender.send_request(req).await else {
        return Ok(error(502));
    };
    if response.status() == http::StatusCode::SWITCHING_PROTOCOLS {
        let remote = hyper::upgrade::on(&mut response);
        tokio::spawn(async move {
            if let (Ok(a), Ok(b)) = tokio::join!(upgrade, remote) {
                let _ =
                    tokio::io::copy_bidirectional(&mut TokioIo::new(a), &mut TokioIo::new(b)).await;
            }
        });
    }
    Ok(response.map(BodyExt::boxed_unsync))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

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
    fn proxy_denies_private_routes_and_foreign_origins() {
        let cfg = json!({"owner":"owner","names":["hub:1234"]});
        let users = HashSet::from(["member".into()]);
        assert!(dashboard_at(&cfg, &users, &input("/api/jobs"), 0));
        for path in [
            "/api/events",
            "/api/report",
            "/api/pair",
            "/api/%65vents",
            "/api/jobs?x",
        ] {
            assert!(!dashboard_at(&cfg, &users, &input(path), 0));
        }
        let mut req = input("/api/volumes");
        req.headers.insert("origin".into(), "http://other".into());
        assert!(!dashboard_at(&cfg, &users, &req, 0));
    }
}
