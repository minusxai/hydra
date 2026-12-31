// Shared loopback hub/worker harness for integration tests.
use anyhow::{ensure, Context, Result};
use reqwest::blocking::{Client, RequestBuilder};
use serde_json::{json, Value};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    fs,
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tempfile::TempDir;

pub struct Service(pub Child);
impl Drop for Service {
    fn drop(&mut self) {
        let _ = (self.0.kill(), self.0.wait());
    }
}

impl Fixture {
    pub fn start_service(&self, args: &[&str], port: u16) -> Result<Service> {
        let mut cmd = Command::new(&self.binary);
        cmd.args(args)
            .env_clear()
            .current_dir(self.dir.path())
            .stdin(Stdio::null());
        // The live service test invokes Docker through the hub. Give it the
        // same CLI and context directory as the worker, without copying secrets.
        if args == ["hub"] && self.config.get("pair").is_some() {
            for key in ["PATH", "HOME", "USERPROFILE", "DOCKER_CONFIG"] {
                if let Some(value) = std::env::var_os(key) {
                    cmd.env(key, value);
                }
            }
        }
        #[cfg(windows)]
        cmd.env(
            "SystemRoot",
            std::env::var_os("SystemRoot").context("Missing SystemRoot")?,
        );
        let mut child = Service(cmd.spawn()?);
        let deadline = Instant::now() + Duration::from_secs(60);
        while TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err() {
            ensure!(child.0.try_wait()?.is_none(), "Service exited: {}", args[0]);
            ensure!(Instant::now() < deadline, "Service timed out: {}", args[0]);
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(child)
    }
}

pub fn free_port() -> Result<u16> {
    Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port())
}

pub struct Fixture {
    pub dir: TempDir,
    pub binary: PathBuf,
    pub client: Client,
    pub config: Value,
    pub identity: Value,
}

#[allow(dead_code)]
impl Fixture {
    pub fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        #[cfg(unix)]
        let identity = {
            let path = dir.path().join("identity");
            fs::write(&path, "#!/bin/sh\nexec /bin/cat status.json\n")?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
            path
        };
        #[cfg(windows)]
        let identity = {
            let path = dir.path().join("identity.cmd");
            fs::write(&path, "@type status.json\r\n")?;
            path
        };
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            dir,
            binary: env!("CARGO_BIN_EXE_hydra").into(),
            client,
            config: json!({"ip":"127.0.0.1","hosts":["127.0.0.1"],"owner":1,"db":"state.db","tailscale":identity,
                "devices":{"pc":{"node":"local","cpu":4,"ram":4,"disk":5}}}),
            identity: json!({"BackendState":"Running","Self":{"ID":"local","UserID":1,"TailscaleIPs":["127.0.0.1"]},"Peer":{}}),
        })
    }
    /// Opt-in release rehearsals can run an unpacked candidate through the same checks.
    pub fn candidate() -> Result<Self> {
        let mut f = Self::new()?;
        if let Some(path) = std::env::var_os("HYDRA_TEST_CANDIDATE") {
            f.binary = PathBuf::from(path).canonicalize()?;
        }
        Ok(f)
    }
    pub fn netbird() -> Result<Self> {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let key = STANDARD.encode([7u8; 32]);
        let mut f = Self::new()?;
        let mgmt = "https://controller.example";
        let net = json!({"provider":"netbird","managementUrl":mgmt,"cli":f.config["tailscale"]});
        f.config = json!({"ip":"127.0.0.1","hosts":["127.0.0.1"],"db":"state.db","network":net,
            "devices":{"local":{"node":key,"cpu":4,"ram":4,"disk":5}}});
        f.identity = json!({"netbirdIp":"127.0.0.1/32","publicKey":key,"fqdn":"hub.example",
            "management":{"url":mgmt,"connected":true},"peers":{"details":[]}});
        Ok(f)
    }
    pub fn start(&mut self) -> Result<Service> {
        // free_port drops its listener before the child binds. Keep other
        // fixtures from picking the same port until this hub is listening.
        // The tests themselves and their running hubs stay concurrent.
        static STARTING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = STARTING.lock().unwrap();
        let port = free_port()?;
        self.config["port"] = json!(port);
        self.write("status.json", &self.identity)?;
        self.write("config-hub.json", &self.config)?;
        self.start_service(&["hub"], port)
    }
    pub fn start_worker(&self, context: &str) -> Result<Service> {
        self.start_worker_with(self.worker_config(context))
    }
    pub fn worker_config(&self, context: &str) -> Value {
        json!({"root":"data","url":self.url(),"node":"local",
            "docker":"docker","args":["--context",context],"tailscale":self.config["tailscale"]})
    }
    pub fn start_worker_with(&self, config: Value) -> Result<Service> {
        self.write("config-worker.json", &config)?;
        let mut cmd = Command::new(&self.binary);
        Ok(Service(
            cmd.arg("worker")
                .current_dir(self.dir.path())
                .stdin(Stdio::null())
                .spawn()?,
        ))
    }
    pub fn write(&self, name: &str, data: &Value) -> Result<()> {
        Ok(fs::write(
            self.dir.path().join(name),
            serde_json::to_vec(data)?,
        )?)
    }
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.config["port"])
    }
    pub fn get(&self, path: &str) -> RequestBuilder {
        self.client.get(format!("{}{path}", self.url()))
    }
    pub fn post(&self, path: &str) -> RequestBuilder {
        self.client
            .post(format!("{}{path}", self.url()))
            .header("X-Hydra", "1")
    }
    pub fn api(&self, route: &str, body: Value) -> Result<Value> {
        let path = format!("/api/{route}");
        let req = if body.is_null() {
            self.get(&path).header("X-Hydra", "1")
        } else {
            self.post(&path).json(&body)
        };
        Ok(req
            .send()?
            .error_for_status()
            .with_context(|| format!("Calling {route}"))?
            .json()?)
    }
    pub fn report(&self, runs: Value) -> Result<Value> {
        self.api("report", json!({"workflowVersion":1,"runs":runs}))
    }
    pub fn available(&self) -> Result<Value> {
        Ok(self.api("resources", Value::Null)?["nodes"][0]["available"].clone())
    }
    pub fn wait_state(
        &self,
        label: &str,
        secs: u64,
        pred: impl Fn(&Value) -> bool,
    ) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let state = self.api("state", Value::Null)?;
            if pred(&state) {
                return Ok(state);
            }
            ensure!(Instant::now() < deadline, "Timeout waiting for {label}");
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

#[allow(dead_code)]
pub fn hydra_service(ctx: &str, action: &str, manifest: &Path, vol: &str) -> Result<String> {
    let out = Command::new(env!("CARGO_BIN_EXE_hydra"))
        .env("DOCKER_CONTEXT", ctx)
        .args(["service", action])
        .args([manifest.as_os_str(), vol.as_ref()])
        .output()
        .with_context(|| format!("hydra service {action}"))?;
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    ensure!(out.status.success(), "service {action}: {stdout} {stderr}");
    Ok(stdout.trim().to_owned())
}
