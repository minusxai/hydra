// Only a read-only checkpoint and bounded inference settings come from a job.
// The monitor owns the model server and its authenticated, route-limited proxy.
use super::*;
use crate::services::mounts;
use bytes::Bytes;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full};
use hyper::{
    body::Incoming,
    header::{AUTHORIZATION, CONTENT_TYPE},
    Request, Response,
};
use hyper_util::rt::TokioIo;
use std::{collections::HashSet, io::BufRead, net::IpAddr, sync::mpsc};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

struct Options {
    volume: String,
    file: String,
    args: Vec<String>,
    server: Vec<String>,
}

fn validate(cfg: &Value, spec: &Value) -> Result<Options> {
    ensure!(
        spec["image"] == "native://llama"
            && (spec["env"].is_null() || spec["env"].as_object().is_some_and(|o| o.is_empty())),
        "Invalid native service"
    );
    let volumes = mounts(cfg, &spec["volumes"], false)?;
    ensure!(
        volumes.len() == 1 && volumes[0].ends_with(":ro"),
        "Expected one read-only volume"
    );
    let mut mount = volumes[0].split(':');
    let volume = mount.next().unwrap().to_owned();
    let prefix = format!("{}/", mount.next().context("Missing model mount")?);
    let options = string(&spec["options"])?;
    ensure!(options.len() <= 2_048, "Invalid llama arguments");
    let mut parts = options.split_whitespace();
    let mut seen = HashSet::new();
    let mut args = vec![
        "--parallel".into(),
        "1".into(),
        "--ctx-size".into(),
        "4096".into(),
    ];
    let mut server = vec![
        "--ctx-checkpoints".into(),
        "2".into(),
        "--alias".into(),
        "model".into(),
    ];
    let mut model = None;
    while let Some(part) = parts.next() {
        let (key, value) = if let Some(pair) = part.split_once('=') {
            pair
        } else {
            (part, parts.next().context("Missing llama value")?)
        };
        ensure!(seen.insert(key), "Duplicate llama option");
        let bounded = |limit: u64| {
            !value.starts_with('0')
                && value.bytes().all(|b| b.is_ascii_digit())
                && value.parse::<u64>().is_ok_and(|n| n <= limit)
        };
        let allowed = match key {
            "--model" => {
                let file = value.strip_prefix(&prefix).context("Model outside mount")?;
                ensure!(
                    inventory::gguf(file) && file.split('/').all(inventory::valid_name),
                    "Invalid checkpoint"
                );
                model = Some(file.to_owned());
                continue;
            }
            "--ctx-size" => bounded(262144),
            "--parallel" => bounded(16),
            "--batch-size" | "--ubatch-size" => bounded(8192),
            "--ctx-checkpoints" => bounded(32),
            "--alias" => matches(r"^[a-zA-Z0-9_][a-zA-Z0-9._-]{0,63}$", value),
            "--flash-attn" => matches!(value, "on" | "off" | "auto"),
            "--cache-type-k" | "--cache-type-v" => matches!(
                value,
                "f16" | "bf16" | "q8_0" | "q4_0" | "q4_1" | "q5_0" | "q5_1"
            ),
            _ => false,
        };
        ensure!(allowed, "Unsupported llama option");
        let target = if matches!(key, "--alias" | "--ctx-checkpoints") {
            &mut server
        } else {
            &mut args
        };
        if let Some(pair) = target
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .find(|pair| pair[0] == key)
        {
            pair[1] = value.to_owned()
        } else {
            target.extend([key.to_owned(), value.to_owned()])
        }
    }
    Ok(Options {
        volume,
        file: model.context("Missing model")?,
        args,
        server,
    })
}
fn fit(text: &str, memory: u64) -> Result<()> {
    let projected =
        Regex::new(r"projected to use ([0-9]+) MiB of device memory vs\. ([0-9]+) MiB")?;
    let caps = projected
        .captures(text)
        .context("Missing memory projection")?;
    let used = caps[1].parse::<u64>()?;
    let device_mib = caps[2].parse::<u64>()?;
    ensure!(
        scheduler::worker::llama_fit_ok(used, memory, device_mib),
        "Model exceeds memory budget"
    );
    Ok(())
}
fn preflight(cfg: &Value, spec: &Value) -> Result<Vec<String>> {
    let opts = validate(cfg, spec)?;
    let req = &spec["requires"];
    let cpu = req
        .get("cpu")
        .map_or(Some(1), Value::as_u64)
        .context("Invalid CPU")?;
    ensure!(
        (1..=scheduler::persistence::MAX_SAFE_INT).contains(&cpu),
        "Invalid CPU"
    );
    let memory = req["gpuMemory"].as_u64().context("Invalid GPU budget")?;
    let d = inventory::device(cfg)?;
    ensure!(
        d["llama"] == true
            && (req["gpu"].is_null() || req["gpu"] == d["gpu"])
            && memory > 0
            && memory <= d["freeGpuMemory"].as_u64().unwrap_or(0),
        "Unavailable accelerator"
    );
    let file = inventory::root(cfg, &opts.volume)?.join(opts.file);
    ensure!(
        file.is_file() && file.canonicalize()? == file,
        "Invalid checkpoint"
    );
    let path = file.to_str().context("Invalid model path")?;
    let mut args = vec![
        "--offline".into(),
        "--model".into(),
        path.into(),
        "--device".into(),
        string(&d["id"])?.into(),
        "--threads".into(),
        cpu.to_string(),
        "--threads-batch".into(),
        cpu.to_string(),
    ];
    args.extend(opts.args);
    let out = command(
        inventory::clean(inventory::fit_tool(string(&cfg["llama"])?))
            .args(&args)
            .arg("-v"),
        None,
        30,
    )?;
    ensure!(out.status.success(), "Model preflight failed");
    fit(
        &format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        ),
        memory,
    )?;
    args.extend(opts.server);
    args.extend(
        [
            "--gpu-layers",
            "all",
            "--no-webui",
            "--no-mmproj",
            "--no-slots",
            "--jinja",
            "--no-context-shift",
            "--cache-ram",
            "0",
        ]
        .map(String::from),
    );
    Ok(args)
}

pub(super) fn serve(
    cfg: &Value,
    spec: &Value,
    host: &str,
    report: &Shared,
    expired: impl Fn() -> bool,
) -> Result<()> {
    ensure!(
        !expired() && transport::tailnet(host.parse()?),
        "Service unavailable"
    );
    let args = preflight(cfg, spec)?;
    ensure!(!expired(), "Cancelled");
    let mut monitor = Process(
        inventory::clean(std::env::current_exe()?)
            .arg("__llama_monitor")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let mut control = monitor.0.stdin.take().unwrap();
    writeln!(
        control,
        "{}",
        json!({"binary":cfg["llama"],"args":args,"host":host})
    )?;
    let stdout = monitor.0.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        if std::io::BufReader::new(stdout).read_line(&mut line).is_ok() {
            if let Ok(endpoint) = serde_json::from_str::<Value>(&line) {
                let _ = tx.send(endpoint);
            }
        }
    });
    let start = Instant::now();
    let mut ready = false;
    while !expired() && monitor.0.try_wait()?.is_none() {
        if !ready {
            if let Ok(endpoint) = rx.try_recv() {
                *report.lock().unwrap() = json!({"endpoint":endpoint});
                ready = true;
            } else if start.elapsed() > Duration::from_secs(190) {
                break;
            }
        }
        thread::sleep(Duration::from_millis(100))
    }
    drop(control);
    use wait_timeout::ChildExt;
    let _ = monitor.0.wait_timeout(Duration::from_secs(5))?;
    Ok(())
}

fn allowed(method: &str, path: &str) -> bool {
    matches!(
        (method, path),
        ("GET", "/health" | "/v1/models")
            | (
                "POST",
                "/v1/chat/completions" | "/v1/completions" | "/v1/embeddings"
            )
    )
}
type Body = UnsyncBoxBody<Bytes, hyper::Error>;
async fn forward(req: Request<Incoming>, port: u16, key: Arc<String>) -> Result<Response<Body>> {
    let path = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or_default();
    if !allowed(req.method().as_str(), path) {
        return Ok(Response::builder().status(404).body(
            Full::new(Bytes::new())
                .map_err(|never| match never {})
                .boxed_unsync(),
        )?);
    }
    let backend = TcpStream::connect(("127.0.0.1", port)).await?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(backend)).await?;
    tokio::spawn(conn);
    let request = Request::builder()
        .method(req.method())
        .uri(path)
        .header("Host", "127.0.0.1")
        .header(AUTHORIZATION, format!("Bearer {key}"))
        .header(CONTENT_TYPE, "application/json")
        .body(req.into_body())?;
    let response = sender.send_request(request).await?;
    let mut out = Response::builder().status(response.status());
    if let Some(ct) = response.headers().get(CONTENT_TYPE) {
        out = out.header(CONTENT_TYPE, ct)
    }
    Ok(out.body(response.into_body().boxed_unsync())?)
}
async fn accept(mut socket: TcpStream, token: [u8; 32], port: u16, key: Arc<String>) -> Result<()> {
    let mut auth = [0u8; 33];
    timeout(Duration::from_secs(10), socket.read_exact(&mut auth)).await??;
    match scheduler::worker::llama_handshake(bool::from(auth[1..].ct_eq(&token)), auth[0]) {
        scheduler::worker::Handshake::Reject => anyhow::bail!("Invalid handshake"),
        scheduler::worker::Handshake::Probe => {
            socket.write_u8(1).await?;
            return Ok(());
        }
        scheduler::worker::Handshake::Tunnel => {
            socket.write_u8(1).await?;
        }
    }
    hyper::server::conn::http1::Builder::new()
        .serve_connection(
            TokioIo::new(socket),
            hyper::service::service_fn(move |req| forward(req, port, key.clone())),
        )
        .await?;
    Ok(())
}
async fn expose(host: IpAddr, port: u16, key: String) -> Result<()> {
    let listener = TcpListener::bind((host, 0)).await?;
    let token = rand::random::<[u8; 32]>();
    let key = Arc::new(key);
    println!(
        "{}",
        json!({"host":host,"port":listener.local_addr()?.port(),"token":hex::encode(token)})
    );
    let limit = Arc::new(tokio::sync::Semaphore::new(128));
    loop {
        let (socket, peer) = listener.accept().await?;
        if !transport::tailnet(peer.ip()) {
            continue;
        }
        let Ok(permit) = limit.clone().try_acquire_owned() else {
            continue;
        };
        let key = key.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = accept(socket, token, port, key).await;
        });
    }
}
async fn monitor(config: Value, port: u16, key: String, path: &Path) -> Result<()> {
    let host = string(&config["host"])?.parse::<IpAddr>()?;
    ensure!(transport::tailnet(host), "Invalid host");
    let mut cmd = inventory::clean(string(&config["binary"])?);
    for arg in items(&config["args"]) {
        cmd.arg(string(arg)?);
    }
    cmd.args([
        "--host",
        "127.0.0.1",
        "--port",
        &port.to_string(),
        "--api-key-file",
    ])
    .arg(path)
    .current_dir(path.parent().unwrap())
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    let mut server = tokio::process::Command::from(cmd)
        .kill_on_drop(true)
        .spawn()?;
    let serve = async {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_millis(1500))
            .build()?;
        let url = format!("http://127.0.0.1:{port}/v1/models");
        timeout(Duration::from_secs(180), async {
            loop {
                if let Ok(response) = client.get(&url).bearer_auth(&key).send().await {
                    if response.status().is_success() {
                        if let Ok(body) = response.json::<Value>().await {
                            if !items(&body["data"]).is_empty() {
                                break;
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        })
        .await?;
        fs::remove_file(path)?;
        expose(host, port, key).await
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    thread::spawn(move || {
        let _ = std::io::stdin().read(&mut [0]);
        let _ = tx.send(());
    });
    let outcome = tokio::select! {
        _=rx=>Ok(()),
        _=server.wait()=>return Ok(()),
        r=serve=>r,
    };
    let _ = server.kill().await;
    outcome
}

pub fn llama_monitor() -> Result<()> {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let config: Value = serde_json::from_str(&line)?;
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))?
        .local_addr()?
        .port();
    let dir = tempfile::Builder::new().prefix("hydra-llama-").tempdir()?;
    let key = hex::encode(rand::random::<[u8; 32]>());
    let path = dir.path().join("key");
    let mut opts = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    writeln!(opts.write(true).create_new(true).open(&path)?, "{key}")?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(monitor(config, port, key, &path))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_options_only() {
        let root = tempfile::tempdir().unwrap();
        let cfg = json!({"volumes":{"weights":root.path()}});
        let mut spec = json!({"image":"native://llama","volumes":["weights:/models:ro"],"options":"--model /models/sub/a.gguf --parallel=1 --ctx-size 32768 --cache-type-k q8_0"});
        let opts = validate(&cfg, &spec).unwrap();
        assert_eq!(opts.file, "sub/a.gguf");
        assert_eq!(
            opts.args,
            [
                "--parallel",
                "1",
                "--ctx-size",
                "32768",
                "--cache-type-k",
                "q8_0"
            ]
        );
        for option in [
            "--alias $(id)",
            "--parallel 2",
            "--ctx-size 1000000",
            "--ctx-size 01",
            "--model /other.gguf",
            "--api-key-file /tmp/key",
            "--host 0.0.0.0",
            "--jinja",
            "--threads 99",
        ] {
            spec["options"] = json!(format!("--model /models/a.gguf --parallel=1 {option}"));
            assert!(validate(&cfg, &spec).is_err(), "{option}");
        }
        for file in [
            "/etc/a.gguf",
            "/models/../a.gguf",
            "/models/a-00001-of-00002.gguf",
            "/models/.a.gguf",
            "/models/a:stream.gguf",
            "/models/no.bin",
        ] {
            spec["options"] = json!(format!("--model {file}"));
            assert!(validate(&cfg, &spec).is_err(), "{file}");
        }
        spec["options"] = json!("--model /models/a.gguf");
        spec["env"] = json!({"LD_PRELOAD":"foo"});
        assert!(validate(&cfg, &spec).is_err());
    }
    #[test]
    fn fit_is_required() {
        let msg = "projected to use 1025 MiB of device memory vs. 4096 MiB";
        assert!(fit(msg, 2).is_ok());
        for bad in [
            "",
            "projected to use 0 MiB of device memory vs. 4096 MiB",
            "projected to use 6 MiB of device memory vs. 1 MiB",
            msg,
        ] {
            assert!(fit(bad, 1).is_err())
        }
    }
    #[tokio::test]
    async fn bridge_checks_token_and_filters_routes_and_headers() {
        let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = backend.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = backend.accept().await.unwrap();
            let mut raw = vec![];
            while !raw.ends_with(b"\r\n\r\n") {
                raw.push(socket.read_u8().await.unwrap())
            }
            let s = String::from_utf8(raw).unwrap().to_ascii_lowercase();
            assert!(s.contains("authorization: bearer sentinel"));
            assert!(!s.contains("untrusted"));
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\nX-Hidden: drop\r\n\r\nok").await.unwrap();
        });
        let front = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = front.local_addr().unwrap();
        for (kind, key, path, expected) in [
            (0, 7, "", ""),
            (1, 6, "", ""),
            (1, 7, "/slots", "404"),
            (1, 7, "/health", "200"),
        ] {
            let mut client = TcpStream::connect(addr).await.unwrap();
            let (socket, _) = front.accept().await.unwrap();
            let service = tokio::spawn(accept(socket, [7; 32], port, Arc::new("sentinel".into())));
            let mut header = [key; 33];
            header[0] = kind;
            client.write_all(&header).await.unwrap();
            if key == 6 {
                assert!(client.read_u8().await.is_err());
                assert!(service.await.unwrap().is_err());
                continue;
            }
            assert_eq!(client.read_u8().await.unwrap(), 1);
            if kind == 1 {
                let raw=format!("GET {path} HTTP/1.1\r\nHost: model\r\nConnection: close\r\nAuthorization: Bearer untrusted\r\n\r\n");
                client.write_all(raw.as_bytes()).await.unwrap();
                let mut result = String::new();
                client.read_to_string(&mut result).await.unwrap();
                assert!(result.starts_with(&format!("HTTP/1.1 {expected}")));
                assert!(!result.contains("drop"));
            }
            service.await.unwrap().unwrap();
        }
        server.await.unwrap()
    }
}
