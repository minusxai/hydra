// The temporary watch endpoint can only nudge the metadata observer. It never
// shares a router or a bind address with the hub, dashboard or job APIs.
use crate::github::{api, verify_signature};
use anyhow::{ensure, Context, Result};
use bytes::Bytes;
use http::{Request, Response};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, time::timeout};

struct Listener {
    repo: String,
    secret: String,
    refresh: PathBuf,
    seen: VecDeque<String>,
}
impl Listener {
    fn new(repo: &str, refresh: &Path) -> Self {
        Self {
            repo: repo.into(),
            secret: hex::encode(rand::random::<[u8; 32]>()),
            refresh: refresh.into(),
            seen: VecDeque::new(),
        }
    }
    fn receive(&mut self, headers: &HashMap<String, String>, raw: &[u8]) -> u16 {
        let sig_ok = verify_signature(&json!(self.secret), headers, raw).is_ok();
        let id = headers.get("x-github-delivery").filter(|s| !s.is_empty());
        let kind = headers
            .get("x-github-event")
            .map(String::as_str)
            .filter(|k| matches!(*k, "ping" | "workflow_run"));
        let event = if sig_ok && id.is_some() && kind.is_some() {
            serde_json::from_slice::<Value>(raw).ok()
        } else {
            None
        };
        let repo_ok = event.as_ref().is_some_and(|event| {
            event["repository"]["full_name"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(&self.repo))
        });
        let seen = id.is_some_and(|id| self.seen.contains(id));
        match scheduler::network::watch_receive_decide(scheduler::network::WatchReceiveInput {
            sig_ok,
            delivery_nonempty: id.is_some(),
            event_ok: kind.is_some(),
            json_ok: event.is_some(),
            repo_ok,
            seen,
        }) {
            scheduler::network::WatchReceive::Deny403 => 403,
            scheduler::network::WatchReceive::BadJson400 => 400,
            scheduler::network::WatchReceive::Dup202 => 202,
            scheduler::network::WatchReceive::RefreshAndRecord => {
                if fs::write(&self.refresh, crate::util::now_ms().to_string()).is_err() {
                    return 500;
                }
                let len_before = u32::try_from(self.seen.len()).unwrap_or(u32::MAX);
                let (_, evict) = scheduler::network::fifo_evict_after_push(len_before, 512);
                self.seen.push_back(id.unwrap().clone());
                if evict {
                    self.seen.pop_front();
                }
                println!("Verified GitHub {}. Requested refresh.", kind.unwrap());
                202
            }
        }
    }
}

async fn handle(req: Request<Incoming>, listener: Arc<Mutex<Listener>>) -> u16 {
    let keys = ["x-github-delivery", "x-github-event", "x-hub-signature-256"];
    let mut counts = [0u32; 3];
    let mut all_ascii = true;
    let mut headers = HashMap::new();
    for (i, key) in keys.iter().enumerate() {
        for val in req.headers().get_all(*key).iter() {
            counts[i] = counts[i].saturating_add(1);
            match val.to_str() {
                Ok(s) => {
                    headers.insert((*key).to_owned(), s.to_owned());
                }
                Err(_) => all_ascii = false,
            }
        }
    }
    match scheduler::network::watch_http_admit(scheduler::network::WatchHttpInput {
        is_post: req.method() == "POST",
        is_events: req.uri() == "/events",
        delivery_cnt: counts[0],
        event_cnt: counts[1],
        sig_cnt: counts[2],
        all_ascii,
    }) {
        scheduler::network::WatchHttp::NotFound404 => return 404,
        scheduler::network::WatchHttp::Deny403 => return 403,
        scheduler::network::WatchHttp::Proceed => {}
    }
    let Ok(body) = Limited::new(req.into_body(), 2_000_000).collect().await else {
        return 413;
    };
    listener.lock().unwrap().receive(&headers, &body.to_bytes())
}

async fn serve(socket: TcpListener, state: Listener) -> Result<()> {
    let listener = Arc::new(Mutex::new(state));
    let slots = Arc::new(tokio::sync::Semaphore::new(32));
    loop {
        let permit = slots.clone().acquire_owned().await?;
        let (stream, _) = socket.accept().await?;
        let listener = listener.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let handler = service_fn(move |req| {
                let listener = listener.clone();
                async move {
                    let code = handle(req, listener).await;
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(code)
                            .body(Empty::<Bytes>::new())
                            .unwrap(),
                    )
                }
            });
            let conn = http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), handler);
            let _ = timeout(Duration::from_secs(10), conn).await;
        });
    }
}

async fn shutdown() -> io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {
            res=tokio::signal::ctrl_c()=>res,
            _=term.recv()=>Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}

pub(super) fn run(repo: &str, dns: &str, refresh: &Path) -> Result<()> {
    let url = format!("https://{dns}:8443/events");
    let socket = std::net::TcpListener::bind(("127.0.0.1", 9876))?;
    socket.set_nonblocking(true)?;
    println!("Use a spare Funnel port. Publish only this event listener. Certificate names become public.");
    println!("In another terminal run tailscale funnel --https=8443 http://127.0.0.1:9876");
    println!("Check that the Funnel address matches {url}. Leave both processes running.");
    print!("Register this temporary workflow_run webhook on {repo}? Type yes to continue. ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if answer.trim_end_matches(['\r', '\n']) != "yes" {
        return Ok(());
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(register(socket, repo, url, refresh))
}

async fn register(
    socket: std::net::TcpListener,
    repo: &str,
    url: String,
    refresh: &Path,
) -> Result<()> {
    let socket = TcpListener::from_std(socket)?;
    let state = Listener::new(repo, refresh);
    let body = json!({"name":"web","active":true,"events":["workflow_run"],"config":{"url":url,"content_type":"json","secret":state.secret,"insecure_ssl":"0"}});
    let mut serving = tokio::spawn(serve(socket, state));
    let stop = tokio::spawn(shutdown());
    let target = json!({"repo":repo});
    let c = target.clone();
    // Allow the initial ping to be served while gh is registering the hook.
    let hook =
        tokio::task::spawn_blocking(move || api(&c, "hooks", Some(body), Some("POST"))).await??;
    let id = hook["id"]
        .as_u64()
        .context("Missing GitHub webhook ID. Remove the temporary hook in repository settings.")?;
    println!(
        "Waiting for signed deliveries. Press Ctrl+C to remove webhook {id} then stop Funnel."
    );
    let (tx, eof) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = io::copy(&mut io::stdin(), &mut io::sink());
        let _ = tx.send(());
    });
    let ended = tokio::select! {
        res = &mut serving => res,
        res = stop => res.map(|r|r.map_err(Into::into)),
        _ = eof => Ok(Ok(())),
    };
    serving.abort();
    ensure!(
        api(&target, &format!("hooks/{id}"), None, Some("DELETE")).is_ok(),
        "Remove webhook {id} in repository settings."
    );
    ended?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_watch_events_refresh_only_the_enrolled_repository_once() -> Result<()> {
        use hmac::{Hmac, Mac};
        use sha2::Sha256;
        let tmp = tempfile::tempdir()?;
        let file = tmp.path().join("refresh");
        let mut listener = Listener::new("org/repo", &file);
        let body = br#"{"repository":{"full_name":"ORG/REPO"}}"#;
        let mut mac = Hmac::<Sha256>::new_from_slice(listener.secret.as_bytes())?;
        mac.update(body);
        let mut headers = std::collections::HashMap::from([
            (
                "x-hub-signature-256".into(),
                format!("sha256={}", hex::encode(mac.finalize().into_bytes())),
            ),
            ("x-github-delivery".into(), "delivery".into()),
            ("x-github-event".into(), "workflow_run".into()),
        ]);
        assert_eq!(listener.receive(&headers, b"modified"), 403);
        headers.insert("x-github-event".into(), "push".into());
        assert_eq!(listener.receive(&headers, body), 403);
        headers.insert("x-github-event".into(), "workflow_run".into());
        listener.repo = "org/other".into();
        assert_eq!(listener.receive(&headers, body), 403);
        assert!(!file.exists());
        listener.repo = "org/repo".into();
        assert_eq!(listener.receive(&headers, body), 202);
        fs::remove_file(&file)?;
        assert_eq!(listener.receive(&headers, body), 202);
        assert!(!file.exists());
        Ok(())
    }

    #[tokio::test]
    async fn watch_listener_has_no_public_dashboard_or_hub_routes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let server = TcpListener::bind(("127.0.0.1", 0)).await?;
        let base = format!("http://{}", server.local_addr()?);
        let file = tmp.path().join("refresh");
        let serving = tokio::spawn(serve(server, Listener::new("org/repo", &file)));
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()?;
        assert_eq!(
            client
                .get(format!("{base}/api/state"))
                .send()
                .await?
                .status(),
            404
        );
        assert_eq!(
            client
                .post(format!("{base}/api/jobs"))
                .send()
                .await?
                .status(),
            404
        );
        assert_eq!(
            client.get(format!("{base}/events")).send().await?.status(),
            404
        );
        assert_eq!(
            client.post(format!("{base}/events")).send().await?.status(),
            403
        );
        assert!(!file.exists());
        serving.abort();
        Ok(())
    }
}
