// Only this isolated helper runs inside the pinned container. HTTP/2 carries
// concurrent streams over stdio. The endpoint credential stays on the worker.
use super::*;
use bytes::Bytes;
use sha2::{Digest, Sha256};
use std::{
    io::Seek,
    net::{IpAddr, SocketAddr},
    sync::mpsc,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};

// For a Linux worker the current executable also runs in the job's Linux
// container. Other hosts install the matching Linux binary alongside Hydra.
pub(crate) fn valid_relay(header: &[u8], arch: &str, size: u64) -> bool {
    let arch_is_arm64 = match arch {
        "arm64" => true,
        "x64" => false,
        _ => return false,
    };
    let Some(machine_bytes) = header.get(18..20) else {
        return false;
    };
    let machine = u16::from_le_bytes([machine_bytes[0], machine_bytes[1]]);
    scheduler::worker::valid_elf_relay(scheduler::worker::ElfRelayInput {
        magic_ok: header.starts_with(b"\x7fELF"),
        class64: header.get(4) == Some(&2),
        little_endian: header.get(5) == Some(&1),
        version1: header.get(6) == Some(&1),
        machine,
        arch_is_arm64,
        size,
    })
}

fn relay_file() -> Result<fs::File> {
    let exe = std::env::current_exe()?;
    let file = if cfg!(target_os = "linux") {
        exe
    } else {
        exe.with_file_name("hydra-relay-linux")
    };
    let mut file = fs::File::open(file).context("Missing Linux relay executable")?;
    let mut header = [0; 20];
    file.read_exact(&mut header)?;
    file.rewind()?;
    let size = file.metadata()?.len();
    ensure!(
        ["arm64", "x64"]
            .iter()
            .any(|arch| valid_relay(&header, arch, size)),
        "Invalid Linux relay executable"
    );
    Ok(file)
}

pub(super) fn available() -> bool {
    relay_file().is_ok()
}

// The sidecar is an HTTP/2 client on stdio, never a client of the actual
// model server. Its binary and streams are the only input from the worker.
pub fn sidecar() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let pipe = tokio::io::join(tokio::io::stdin(), tokio::io::stdout());
        let listener = tokio::net::TcpListener::bind("0.0.0.0:8080").await?;
        serve(pipe, listener).await
    });
    // A blocking stdin read must not keep a disconnected sidecar alive.
    runtime.shutdown_background();
    result
}

async fn serve<T>(pipe: T, listener: tokio::net::TcpListener) -> Result<()>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (client, connection) = h2::client::handshake(pipe).await?;
    let accept = async {
        let mut client = client.ready().await?;
        let (ready, _) =
            client.send_request(http::Request::get("http://worker/ready").body(())?, true)?;
        ensure!(ready.await?.status().is_success(), "Worker rejected relay");
        let mut children = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                Some(_) = children.join_next(), if !children.is_empty() => {}
                accepted = listener.accept(), if scheduler::worker::relay_can_accept(children.len() as u32) => {
                    let (socket, _) = accepted?;
                    let sender = client.clone();
                    children.spawn(async move {
                        let req = http::Request::post("http://worker/tcp").body(())?;
                        let (reply, send) = sender.ready().await?.send_request(req, false)?;
                        let reply = reply.await?;
                        ensure!(reply.status().is_success(), "Worker rejected stream");
                        bridge(socket, reply.into_body(), send).await
                    });
                }
            }
        }
    };
    tokio::select! {
        status = connection => Ok(status?),
        result = accept => result,
    }
}

pub(super) fn tailnet(host: IpAddr) -> bool {
    matches!(host,IpAddr::V4(v) if matches!(v.octets(),[100,64..=127,_,_]))
}
#[derive(Clone, Copy)]
struct Endpoint {
    addr: SocketAddr,
    token: [u8; 32],
}
impl Endpoint {
    fn parse(v: &Value) -> Result<Self> {
        let ip = string(&v["host"])?.parse()?;
        let port = u16::try_from(v["port"].as_u64().context("Missing service port")?)?;
        let key = string(&v["token"])?;
        ensure!(
            tailnet(ip) && port > 0 && matches("^[a-f0-9]{64}$", key),
            "Invalid private service"
        );
        let mut token = [0; 32];
        hex::decode_to_slice(key, &mut token)?;
        Ok(Self {
            addr: SocketAddr::new(ip, port),
            token,
        })
    }
    async fn open(self, probe: bool) -> Result<TcpStream> {
        timeout(Duration::from_secs(10), async {
            let mut socket = TcpStream::connect(self.addr).await?;
            let mut frame = [0u8; 33];
            frame[0] = u8::from(!probe);
            frame[1..].copy_from_slice(&self.token);
            socket.write_all(&frame).await?;
            ensure!(socket.read_u8().await? == 1, "Invalid service reply");
            Ok(socket)
        })
        .await?
    }
}

async fn pipe(
    endpoint: Endpoint,
    body: h2::RecvStream,
    mut reply: h2::server::SendResponse<Bytes>,
) -> Result<()> {
    let socket = endpoint.open(false).await?;
    let send = reply.send_response(http::Response::new(()), false)?;
    bridge(socket, body, send).await
}

// Used in opposite directions on the worker and inside the container.
async fn bridge(
    mut socket: TcpStream,
    mut body: h2::RecvStream,
    mut send: h2::SendStream<Bytes>,
) -> Result<()> {
    let (mut reader, mut writer) = socket.split();
    let upload = async {
        while let Some(data) = body.data().await {
            let data = data?;
            writer.write_all(&data).await?;
            body.flow_control().release_capacity(data.len())?;
        }
        writer.shutdown().await?;
        Ok::<_, anyhow::Error>(())
    };
    let download = async {
        let mut buf = [0; 16384];
        loop {
            let n = tokio::select! {
                n=reader.read(&mut buf)=>n?,
                _=std::future::poll_fn(|cx|send.poll_reset(cx))=>break,
            };
            if n == 0 {
                send.send_data(Bytes::new(), true)?;
                break;
            }
            let mut data = Bytes::copy_from_slice(&buf[..n]);
            while !data.is_empty() {
                send.reserve_capacity(data.len());
                let capacity = std::future::poll_fn(|cx| send.poll_capacity(cx))
                    .await
                    .context("Relay ended")??;
                send.send_data(data.split_to(capacity.min(data.len())), false)?;
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(upload, download)?;
    Ok(())
}
async fn relay(
    mut cmd: tokio::process::Command,
    binary: fs::File,
    endpoint: Endpoint,
    ready: mpsc::Sender<()>,
) -> Result<()> {
    drop(endpoint.open(true).await?);
    let mut child = cmd
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let mut binary = tokio::fs::File::from_std(binary);
    tokio::io::copy(&mut binary, &mut stdin).await?;
    let stream = tokio::io::join(child.stdout.take().unwrap(), stdin);
    channel(stream, endpoint, ready).await
}

async fn channel<T>(stream: T, endpoint: Endpoint, ready: mpsc::Sender<()>) -> Result<()>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut channel = h2::server::Builder::new()
        .max_concurrent_streams(64)
        .handshake(stream)
        .await?;
    let mut ready = Some(ready);
    while let Some(stream) = channel.accept().await {
        let (req, mut response) = stream?;
        let path = match req.uri().path() {
            "/ready" => scheduler::worker::RelayPath::Ready,
            "/tcp" => scheduler::worker::RelayPath::Tcp,
            _ => scheduler::worker::RelayPath::Other,
        };
        match scheduler::worker::relay_route(path, ready.is_some()) {
            scheduler::worker::RelayReply::SignalReady => {
                response.send_response(http::Response::new(()), true)?;
                if let Some(tx) = ready.take() {
                    tx.send(())?;
                }
            }
            scheduler::worker::RelayReply::ReadyDone => {
                response.send_response(http::Response::new(()), true)?;
            }
            scheduler::worker::RelayReply::OpenTunnel => {
                tokio::spawn(pipe(endpoint, req.into_body(), response));
            }
            scheduler::worker::RelayReply::Reject => {
                response.send_reset(h2::Reason::REFUSED_STREAM);
            }
        }
    }
    Ok(())
}

pub struct Relay {
    stop: Option<oneshot::Sender<()>>,
    handle: Option<thread::JoinHandle<()>>,
    cfg: Value,
    name: String,
}
impl Relay {
    pub fn alive(&mut self) -> bool {
        self.handle.as_ref().is_some_and(|h| !h.is_finished())
    }
}
impl Drop for Relay {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.handle.take() {
            let _ = thread.join();
        }
        let _ = docker(&self.cfg, &["rm", "-f", &self.name]);
    }
}

pub fn attach_service(
    cfg: &Value,
    network: &str,
    alias: &str,
    endpoint: &Value,
    label: &str,
) -> Result<Relay> {
    let net_ok = matches("^hydra-n-[a-f0-9-]{36}$", network);
    let alias_ok = matches("^[a-z0-9][a-z0-9-]{0,62}$", alias);
    ensure!(
        scheduler::worker::attach_admit(net_ok, alias_ok, alias == "localhost"),
        "Invalid private service assignment"
    );
    let endpoint = Endpoint::parse(endpoint)?;
    attach(cfg, network, alias, endpoint, label, relay_file()?)
}

fn attach(
    cfg: &Value,
    network: &str,
    alias: &str,
    endpoint: Endpoint,
    label: &str,
    binary: fs::File,
) -> Result<Relay> {
    let name = format!(
        "hydra-t-{}",
        hex::encode(Sha256::digest(serde_json::to_vec(&[network, alias])?))
    );
    let mut cmd = tokio::process::Command::new(string(&cfg["docker"])?);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    for arg in items(&cfg["args"]) {
        cmd.arg(string(arg)?);
    }
    // Do not bind mount the host: Colima and WSL may use entirely different
    // paths. Read exactly the ELF prefix, then hand stdin to HTTP/2.
    let size = binary.metadata()?.len();
    cmd.args([
        "run",
        "-i",
        "--pull=never",
        "--name",
        &name,
        "--label",
        label,
        "--network",
        network,
        "--network-alias",
        alias,
        "--user=1000:1000",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--memory=128m",
        "--pids-limit=32",
        "--log-driver=none",
        "--tmpfs",
        "/tmp:rw,exec,nosuid,nodev,size=96m,mode=0700,uid=1000,gid=1000",
        "--entrypoint",
        "/bin/sh",
        IMAGE,
        "-ec",
        "head -c \"$1\" > /tmp/hydra && chmod 500 /tmp/hydra && exec /tmp/hydra __service_relay",
        "relay",
        &size.to_string(),
    ]);
    let (ready, rx) = mpsc::channel();
    let (stop, cancel) = oneshot::channel();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let handle = thread::spawn(move || {
        runtime.block_on(async {
            tokio::select! {_=cancel=>{},_=relay(cmd,binary,endpoint,ready)=>{}}
        })
    });
    let result = Relay {
        stop: Some(stop),
        handle: Some(handle),
        cfg: cfg.clone(),
        name,
    };
    rx.recv_timeout(Duration::from_secs(30))
        .context("Private service relay unavailable")?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_endpoints_only() {
        let mut v = json!({"token":"a".repeat(64),"port":443});
        for ip in ["100.64.0.1", "100.127.255.254"] {
            v["host"] = json!(ip);
            assert!(Endpoint::parse(&v).is_ok())
        }
        for ip in ["localhost", "100.63.0.1", "100.128.0.1", "127.0.0.1", "::1"] {
            v["host"] = json!(ip);
            assert!(Endpoint::parse(&v).is_err())
        }
    }

    #[test]
    fn invalid_service_targets_fail_before_container_creation() {
        let network = format!("hydra-n-{}", uuid::Uuid::new_v4());
        let mut data = json!({"token":"e".repeat(64), "port":8080, "host":"100.64.0.1"});
        for (net, alias) in [
            ("host", "model"),
            (&network, "localhost"),
            (&network, "--host"),
        ] {
            let error = attach_service(&Value::Null, net, alias, &data, "test")
                .err()
                .unwrap();
            assert_eq!(error.to_string(), "Invalid private service assignment");
        }
        data["port"] = json!(65536);
        assert!(Endpoint::parse(&data).is_err());
        data["port"] = json!(8080);
        data["token"] = json!("bad");
        assert!(Endpoint::parse(&data).is_err());
    }

    #[test]
    fn only_supported_linux_elf_headers_are_accepted() {
        let mut header = [0; 20];
        header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        header[18] = 183;
        assert!(valid_relay(&header, "arm64", 64));
        assert!(!valid_relay(&header, "x64", 64));
        assert!(!valid_relay(&header[..19], "arm64", 64));
        header[18] = 62;
        assert!(valid_relay(&header, "x64", 64));
        header[5] = 2;
        assert!(!valid_relay(&header, "x64", 64));
    }

    async fn echo() -> Endpoint {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = Endpoint {
            addr: listener.local_addr().unwrap(),
            token: [0x93; 32],
        };
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let kind = stream.read_u8().await?;
                    let mut token = [0; 32];
                    stream.read_exact(&mut token).await?;
                    if token == endpoint.token {
                        stream.write_u8(1).await?;
                        if kind == 1 {
                            let (mut reader, mut writer) = stream.split();
                            tokio::io::copy(&mut reader, &mut writer).await?;
                        }
                    }
                    Ok::<_, std::io::Error>(())
                });
            }
        });
        endpoint
    }

    #[tokio::test]
    async fn concurrent_binary_streams_half_close_and_reject_invalid_credentials() -> Result<()> {
        timeout(Duration::from_secs(10), async {
            let endpoint = echo().await;
            let invalid = Endpoint {
                token: [0; 32],
                ..endpoint
            };
            assert!(invalid.open(true).await.is_err());
            endpoint.open(true).await?;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?;
            let (client, worker) = tokio::io::duplex(8192);
            let (ready, rx) = mpsc::channel();
            let hub = tokio::spawn(channel(worker, endpoint, ready));
            let relay = tokio::spawn(serve(client, listener));
            tokio::task::spawn_blocking(move || rx.recv()).await??;
            let mut clients = tokio::task::JoinSet::new();
            for index in 0..4 {
                clients.spawn(async move {
                    let mut conn = TcpStream::connect(addr).await?;
                    let body: Vec<_> = (0..524_288).map(|i| (i + index) as u8).collect();
                    let (mut reader, mut writer) = conn.split();
                    let mut response = Vec::new();
                    tokio::try_join!(
                        async {
                            writer.write_all(&body).await?;
                            writer.shutdown().await
                        },
                        reader.read_to_end(&mut response)
                    )?;
                    assert_eq!(response.len(), body.len());
                    assert!(response == body);
                    Ok::<_, anyhow::Error>(())
                });
            }
            while let Some(result) = clients.join_next().await {
                result??;
            }
            hub.abort();
            let _ = relay.await?;
            Ok::<_, anyhow::Error>(())
        })
        .await?
    }

    #[test]
    #[ignore = "requires HYDRA_TEST_DOCKER and HYDRA_TEST_RELAY pointing at a Linux Hydra executable"]
    fn docker_relay_is_scoped_to_the_job_and_is_removed() -> Result<()> {
        let cfg =
            json!({"docker":"docker","args":["--context",std::env::var("HYDRA_TEST_DOCKER")?]});
        let binary = fs::File::open(std::env::var("HYDRA_TEST_RELAY")?)?;
        let runtime = tokio::runtime::Runtime::new()?;
        let endpoint = runtime.block_on(echo());
        struct Network<'a>(&'a Value, String);
        impl Drop for Network<'_> {
            fn drop(&mut self) {
                let _ = docker(self.0, &["network", "rm", &self.1]);
            }
        }
        let create = || -> Result<_> {
            let name = format!("hydra-n-{}", uuid::Uuid::new_v4());
            docker(
                &cfg,
                &[
                    "network",
                    "create",
                    "--internal",
                    "--opt",
                    "com.docker.network.bridge.gateway_mode_ipv4=isolated",
                    &name,
                ],
            )?;
            Ok(Network(&cfg, name))
        };
        let net = create()?;
        let other = create()?;
        let relay = attach(&cfg, &net.1, "model", endpoint, "hydra.test=relay", binary)?;
        assert!(docker(&cfg, &["port", &relay.name])?.is_empty());
        let meta = docker(&cfg, &["inspect", &relay.name])?;
        assert!(!meta.contains(&hex::encode(endpoint.token)));
        let ip = docker(
            &cfg,
            &[
                "inspect",
                "-f",
                "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}",
                &relay.name,
            ],
        )?;
        let probe = |net: &Network, host: &str| {
            docker(
                &cfg,
                &[
                    "run",
                    "--rm",
                    "--network",
                    &net.1,
                    "--entrypoint",
                    "timeout",
                    IMAGE,
                    "6",
                    "/bin/bash",
                    "-ec",
                    r#"exec 3<>/dev/tcp/"$1"/8080
               head -c 524288 /dev/urandom >/tmp/request
               cat /tmp/request >&3 &
               head -c 524288 <&3 >/tmp/response
               wait
               cmp /tmp/request /tmp/response"#,
                    "probe",
                    host,
                ],
            )
        };
        probe(&net, "model")?;
        assert!(probe(&other, "model").is_err());
        assert!(probe(&other, &ip).is_err());
        let name = relay.name.clone();
        drop(relay);
        assert!(docker(&cfg, &["inspect", &name]).is_err());
        Ok(())
    }
}
