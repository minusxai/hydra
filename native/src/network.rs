// Bind each listener independently. The public relay has no dashboard routes.
// Never use forwarding headers to identify a worker.
mod alias;
mod auth;
pub(crate) mod identity;
mod routes;

pub use alias::{alias, relay};

use crate::{github, Hub};
use anyhow::{anyhow, Context, Result};
use bytes::Bytes;
use http::{header, Request, Response};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    convert::Infallible,
    net::SocketAddr,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio::time::timeout;

pub(super) type Reply = Response<Full<Bytes>>;
pub(super) type Headers = HashMap<String, String>;
const LIMIT: usize = 2_000_000;

pub(super) fn response(status: u16, mime: &str, bytes: impl Into<Bytes>) -> Reply {
    Response::builder().status(status).header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "no-store").header("X-Content-Type-Options", "nosniff")
        .header("Referrer-Policy", "no-referrer")
        .header("Content-Security-Policy", "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src data:; base-uri 'none'; frame-ancestors 'none'; form-action 'none'")
        .body(Full::new(bytes.into())).unwrap()
}

pub(super) fn reply(status: u16, data: Value) -> Reply {
    response(status, "application/json", data.to_string())
}

pub(super) fn error(status: u16, msg: &str) -> Reply {
    reply(status, json!({"error": msg}))
}

pub(super) fn denied() -> Reply {
    error(403, "Access denied")
}

pub(super) fn text(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .context("Missing configuration")
}

pub(super) struct Input {
    pub path: String,
    pub method: String,
    pub headers: Headers,
    pub remote: String,
    pub body: Bytes,
}

impl Input {
    pub(super) fn header(&self, k: &str) -> &str {
        self.headers.get(k).map(String::as_str).unwrap_or("")
    }
    pub(super) fn origin_ok(&self) -> bool {
        !self.headers.contains_key("origin")
            || self.header("origin") == format!("http://{}", self.header("host"))
    }
}

pub(super) fn listen(
    addr: SocketAddr,
    handler: impl Fn(Input) -> Result<Reply> + Send + Sync + 'static,
) -> Result<()> {
    let server = std::net::TcpListener::bind(addr)?;
    server.set_nonblocking(true)?;
    let handler = Arc::new(handler);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(async move {
            let listener = tokio::net::TcpListener::from_std(server)?;
            let slots = Arc::new(tokio::sync::Semaphore::new(128));
            loop {
                let permit = slots.clone().acquire_owned().await?;
                let (stream, peer) = listener.accept().await?;
                let handler = handler.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let service = service_fn(move |req: Request<Incoming>| {
                        let handler = handler.clone();
                        async move {
                            let (parts, body) = req.into_parts();
                            let mut headers = Headers::new();
                            for (k, v) in &parts.headers {
                                let val = v.to_str().ok();
                                let already_seen = headers.contains_key(k.as_str());
                                let is_sensitive = matches!(
                                    k.as_str(),
                                    "host"
                                        | "origin"
                                        | "x-hydra"
                                        | "tailscale-user-login"
                                        | "x-hub-signature-256"
                                        | "x-github-event"
                                        | "x-github-delivery"
                                );
                                if !scheduler::network::http_header_admit(
                                    val.is_some(),
                                    already_seen,
                                    is_sensitive,
                                ) {
                                    return Ok::<_, Infallible>(denied());
                                }
                                headers.insert(k.to_string(), val.unwrap().into());
                            }
                            let Ok(Ok(body)) = timeout(
                                Duration::from_secs(10),
                                Limited::new(body, LIMIT).collect(),
                            )
                            .await
                            else {
                                return Ok(error(413, "Invalid request body"));
                            };
                            let input = Input {
                                path: parts.uri.to_string(),
                                method: parts.method.to_string(),
                                headers,
                                remote: peer.ip().to_string(),
                                body: body.to_bytes(),
                            };
                            let result = tokio::task::spawn_blocking(move || handler(input)).await;
                            Ok(match result {
                                Ok(Ok(r)) => r,
                                Ok(Err(e)) => {
                                    eprintln!("Request failed: {e:#}");
                                    error(503, "Service unavailable")
                                }
                                Err(e) => {
                                    eprintln!("Request failed: {e}");
                                    error(503, "Service unavailable")
                                }
                            })
                        }
                    });
                    let _ = timeout(
                        Duration::from_secs(45),
                        http1::Builder::new()
                            .keep_alive(false)
                            .serve_connection(TokioIo::new(stream), service),
                    )
                    .await;
                });
            }
        })
}

pub fn hub(cfg: Value) -> Result<()> {
    let addr: SocketAddr = format!("{}:{}", text(&cfg["ip"])?, cfg["port"]).parse()?;
    let provider = identity::validate_hub_config(&cfg)?;
    let hub_cfg = cfg.clone();
    let auth_map = auth::refresh(15, move || {
        let snapshot = identity::read_snapshot(&provider, 4)?;
        Ok(auth::peers_from_snapshot(&hub_cfg, &snapshot))
    })?;
    let shared = Arc::new(Mutex::new(Hub::open(cfg.clone())?));
    github::start(shared.clone())?;
    let tick = shared.clone();
    thread::spawn(move || {
        let mut last = String::new();
        loop {
            thread::sleep(Duration::from_secs(1));
            let Ok(mut hub) = tick.lock() else { break };
            let now = hub
                .apply("expire", json!({}))
                .err()
                .map(|e| format!("{e:#}"))
                .unwrap_or_default();
            if now != last && !now.is_empty() {
                eprintln!("Could not expire jobs: {now}")
            }
            last = now
        }
    });
    listen(addr, move |req| {
        let id = {
            let guard = auth_map
                .read()
                .map_err(|_| anyhow!("Identity unavailable"))?;
            let elapsed = guard.0.elapsed();
            let age_ms = u64::try_from(elapsed.as_millis())
                .unwrap_or(u64::MAX)
                .saturating_add(u64::from(elapsed.subsec_nanos() % 1_000_000 > 0));
            let Some(id) = auth::access_at(&cfg, &guard.1, &req, age_ms) else {
                return Ok(denied());
            };
            id.to_owned()
        };
        routes::handle(&shared, &cfg, &id, req)
    })
}
