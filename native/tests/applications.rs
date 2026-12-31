// Validate persistent application recipes and on-demand database lifetimes.
// Offline contract tests run by default; live Docker validation is opt-in via HYDRA_TEST_DOCKER.
mod common;

use anyhow::{bail, ensure, Context, Result};
use common::{free_port, hydra_service, Fixture};
use serde_json::{json, Value};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use uuid::Uuid;

fn dev_path(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    root.join("apps/dev").join(name)
}

fn read_dev(name: &str) -> String {
    fs::read_to_string(dev_path(name)).unwrap_or_else(|e| panic!("read apps/dev/{name}: {e}"))
}

fn pin<'a>(df: &'a str, prefix: &str) -> Option<&'a str> {
    df.split(prefix).nth(1)?.split_whitespace().next()
}

#[test]
fn application_recipes_are_consistent_and_private() -> Result<()> {
    let t3: Value = serde_saphyr::from_str(&read_dev("t3.yaml"))?;
    let pi: Value = serde_saphyr::from_str(&read_dev("pi.yaml"))?;
    let pg: Value = serde_saphyr::from_str(&read_dev("postgres.yaml"))?;
    let t3_df = read_dev("Dockerfile");
    let start_sh = read_dev("start.sh");

    assert!(t3["name"] == "t3" && t3["image"] == "hydra-dev:pilot" && t3["port"] == 37070);
    assert!(t3["home"] == "/home/node" && t3["homeVolume"] == "hydra-dev-home");
    assert!(start_sh.contains("hydra-dev:pilot") && start_sh.contains("t3.yaml"));
    #[cfg(unix)]
    {
        let start = dev_path("start.sh");
        assert_ne!(fs::metadata(&start)?.permissions().mode() & 0o111, 0);
        let mut sh = Command::new("/bin/sh");
        assert!(sh.arg("-n").arg(&start).status()?.success());
    }
    assert!(pin(&t3_df, "t3@").is_some(), "Missing t3@ pin");
    let cmd = t3["command"].as_array().context("Missing t3 command")?;
    let bin = cmd[0].as_str().context("Missing t3 binary")?;
    assert!(bin == "t3" || bin.ends_with("/t3"), "Unexpected cmd: {bin}");
    assert!(cmd.iter().any(|a| a == "serve") && cmd.iter().any(|a| a == "37070"));

    assert!(pi["name"] == "pi" && pi["image"] == "hydra-pi:local" && pi["stdin"] == true);
    assert!(pi["home"] == "/home/node" && pi.get("port").is_none());
    assert!(read_dev("Pi.Dockerfile").contains("@earendil-works/pi-coding-agent@"));

    assert!(pg["name"] == "postgres" && pg["image"] == "hydra-postgres:local");
    assert!(pg["home"] == "/var/lib/postgresql/data" && pg.get("port").is_none());
    let pg_df = read_dev("Postgres.Dockerfile");
    assert!(pg_df.contains("listen_addresses=") && pg_df.contains("USER postgres"));

    let files = "t3.yaml pi.yaml postgres.yaml Dockerfile Pi.Dockerfile Postgres.Dockerfile";
    for file in files.split_whitespace() {
        let scrubbed = read_dev(file).replace("/home/node", "");
        for bad in ["API_KEY", "SECRET", "TOKEN", "/Users/", "/home/"] {
            assert!(!scrubbed.contains(bad), "Bad token {bad} in {file}");
        }
    }
    Ok(())
}

struct Docker {
    ctx: String,
    cleanup: Vec<(&'static [&'static str], String)>,
}

impl Docker {
    fn out(&self, args: &[&str]) -> Result<Output> {
        let mut cmd = Command::new("docker");
        Ok(cmd.args(["--context", &self.ctx]).args(args).output()?)
    }
    fn ok(&self, args: &[&str]) -> Result<String> {
        let o = self.out(args)?;
        ensure!(
            o.status.success(),
            "docker {args:?}: {} {}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_owned())
    }
    fn inspect(&self, c: &str, fmt: &str) -> Result<String> {
        self.ok(&["inspect", "-f", fmt, c])
    }
    fn exec(&self, c: &str, cmd: &[&str]) -> Result<String> {
        let mut a = vec!["exec", c];
        a.extend_from_slice(cmd);
        self.ok(&a)
    }
    fn psql(&self, c: &str, sql: &str) -> Result<String> {
        let cmd = [
            "psql",
            "-U",
            "postgres",
            "-v",
            "ON_ERROR_STOP=1",
            "-tAc",
            sql,
        ];
        self.exec(c, &cmd)
    }
    fn attach_rpc(&self, c: &str, line: &str) -> Result<String> {
        let args = ["--context", &self.ctx, "attach", "--sig-proxy=false", c];
        let mut ch = Command::new("docker")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (mut stdin, stdout) = (ch.stdin.take().unwrap(), ch.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let found = BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
                .find(|l| l.trim_start().starts_with('{'));
            if let Some(l) = found {
                let _ = tx.send(l);
            }
        });
        std::thread::sleep(Duration::from_millis(500));
        stdin.write_all(line.as_bytes())?;
        stdin.flush()?;
        let res = rx.recv_timeout(Duration::from_secs(10));
        let _ = (ch.kill(), ch.wait(), drop(stdin), reader.join());
        res.context("Timed out waiting for Pi PID 1 JSON-RPC response")
    }
    fn stage(&mut self, dir: &Path, vol: &str, f: &str, spec: Value) -> Result<(PathBuf, String)> {
        let svc = spec["name"].as_str().context("Missing name")?;
        let ctr = format!("hydra-{svc}");
        let home = spec["homeVolume"]
            .as_str()
            .map_or_else(|| format!("hydra-{svc}-home-{vol}"), str::to_owned);
        self.cleanup.push((&["volume", "rm", "-f"], home));
        self.cleanup.push((&["rm", "-f"], ctr.clone()));
        let path = dir.join(f);
        fs::write(&path, serde_json::to_string(&spec)?)?;
        Ok((path, ctr))
    }
}

impl Drop for Docker {
    fn drop(&mut self) {
        for (verb, id) in self.cleanup.iter().rev() {
            let mut a = verb.to_vec();
            a.push(id);
            let _ = self.out(&a);
        }
    }
}

fn recipe(file: &str, svc: &str, img: &str) -> Result<Value> {
    let mut spec: Value = serde_saphyr::from_str(&read_dev(file))?;
    (spec["name"], spec["image"]) = (json!(svc), json!(img));
    Ok(spec)
}

fn start_app(f: &Fixture, ctx: &str, m: &Path, vol: &str, ctr: &str) -> Result<Value> {
    hydra_service(ctx, "start", m, vol)?;
    f.wait_state(ctr, 90, |s| {
        s["services"]
            .as_array()
            .is_some_and(|v| v.iter().any(|x| x["name"] == ctr && x["status"] == "ready"))
    })?;
    let info: Value = serde_json::from_str(&hydra_service(ctx, "inspect", m, vol)?)?;
    assert_eq!(info["running"], true);
    Ok(info)
}

fn stop_app(f: &Fixture, ctx: &str, m: &Path, vol: &str) -> Result<()> {
    hydra_service(ctx, "stop", m, vol)?;
    f.wait_state("removed", 60, |s| s["services"] == json!([]))?;
    assert_eq!(f.available()?, json!({"cpu":4,"ram":4,"disk":1}));
    Ok(())
}

fn wait_until<T>(label: &str, secs: u64, mut f: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    let end = Instant::now() + Duration::from_secs(secs);
    let mut err = None;
    loop {
        match f() {
            Ok(Some(v)) => return Ok(v),
            Ok(None) => {}
            Err(e) => err = Some(e),
        }
        ensure!(Instant::now() < end, "Timeout: {label} ({err:?})");
        std::thread::sleep(Duration::from_millis(300));
    }
}

#[test]
#[ignore = "requires dedicated HYDRA_TEST_DOCKER context with outbound network to build published T3, Pi and PostgreSQL images"]
fn persistent_t3_pi_and_postgres_end_to_end() -> Result<()> {
    let ctx = std::env::var("HYDRA_TEST_DOCKER").context("Set HYDRA_TEST_DOCKER")?;
    ensure!(!ctx.trim().is_empty(), "Empty HYDRA_TEST_DOCKER");
    let run = &Uuid::new_v4().simple().to_string()[..8];
    let dev = dev_path("");
    let dev_s = dev.to_str().context("Non-UTF8 apps/dev")?;
    let mut d = Docker {
        ctx: ctx.clone(),
        cleanup: vec![],
    };
    let keep = std::env::var("HYDRA_TEST_KEEP_IMAGES").is_ok();
    let imgs = [
        ("Postgres.Dockerfile", format!("hydra-qa-pg:{run}")),
        ("Pi.Dockerfile", format!("hydra-qa-pi:{run}")),
        ("Dockerfile", format!("hydra-qa-t3:{run}")),
    ];
    for (df, tag) in &imgs {
        if !keep {
            d.cleanup.push((&["rmi", "-f"], tag.clone()));
        }
        let p = dev.join(df);
        d.ok(&["build", "-t", tag, "-f", p.to_str().unwrap(), dev_s])?;
    }

    // Sequential validation stays within 4 cores / 4 GiB RAM / 2 GiB disk.
    let mut f = Fixture::candidate()?;
    let t3_svc = format!("qa-t3-{run}");
    let t3_ctr = format!("hydra-{t3_svc}");
    f.config["devices"]["pc"]["disk"] = json!(2);
    f.config["pair"] = json!([
        "docker",
        "--context",
        ctx,
        "exec",
        t3_ctr,
        "t3",
        "pair",
        "--ttl",
        "5m"
    ]);
    f.config["pairDisplay"] = json!({"name": "T3", "port": 3030, "aliasHost": "hydra"});
    let _hub = f.start()?;
    let _worker = f.start_worker(&ctx)?;
    f.wait_state("worker", 60, |s| s["devices"][0]["online"] == true)?;
    let v = f.api(
        "volumes",
        json!({"name":format!("qa-apps-{run}"),"device":"pc","disk":1}),
    )?;
    let vol = v["id"].as_str().context("No volume ID")?.to_owned();
    d.cleanup
        .push((&["volume", "rm", "-f"], format!("hydra-w-{vol}")));
    f.wait_state("volume", 90, |s| {
        s["volumes"]
            .as_array()
            .is_some_and(|v| v.iter().any(|r| r["id"] == vol && r["status"] == "ready"))
    })?;

    // 1. PostgreSQL: start, idempotency, Unix-socket-only, write, restart persistence, stop.
    {
        let spec = recipe("postgres.yaml", &format!("qa-pg-{run}"), &imgs[0].1)?;
        let (m, c) = d.stage(f.dir.path(), &vol, "postgres.yaml", spec)?;
        let first = start_app(&f, &ctx, &m, &vol, &c)?;
        hydra_service(&ctx, "start", &m, &vol)?;
        assert!(f.api("delete", json!({"id":vol})).is_err());
        assert_eq!(f.available()?, json!({"cpu":3,"ram":3,"disk":1}));
        let ports = d.inspect(&c, "{{json .NetworkSettings.Ports}}")?;
        assert!(ports == "{}" || !ports.contains("HostPort"), "{ports}");

        wait_until("postgres socket", 60, || {
            Ok(d.psql(&c, "SELECT 1").ok().filter(|s| s == "1"))
        })?;
        assert_eq!(d.psql(&c, "SHOW listen_addresses")?, "");

        let marker = format!("persisted-{run}");
        let sql = format!("CREATE TABLE hydra_qa (val TEXT NOT NULL); INSERT INTO hydra_qa (val) VALUES ('{marker}');");
        d.psql(&c, &sql)?;

        stop_app(&f, &ctx, &m, &vol)?;
        hydra_service(&ctx, "stop", &m, &vol)?;
        assert!(hydra_service(&ctx, "inspect", &m, &vol).is_err());

        let second = start_app(&f, &ctx, &m, &vol, &c)?;
        assert_ne!(first["id"], second["id"], "Restart must replace container");
        let got = wait_until("postgres persisted row", 60, || {
            let out = d.psql(&c, "SELECT val FROM hydra_qa").ok();
            Ok(out.filter(|t| !t.is_empty()))
        })?;
        assert_eq!(got, marker);
        stop_app(&f, &ctx, &m, &vol)?;
    }

    // 2. Pi: start, PID 1 RPC readiness over live stdin, detach recovery, /work write, stop.
    {
        let spec = recipe("pi.yaml", &format!("qa-pi-{run}"), &imgs[1].1)?;
        let (m, c) = d.stage(f.dir.path(), &vol, "pi.yaml", spec)?;
        start_app(&f, &ctx, &m, &vol, &c)?;
        assert_eq!(f.available()?, json!({"cpu":2,"ram":2,"disk":1}));

        std::thread::sleep(Duration::from_secs(2));
        let st = "{{.State.Status}}|{{.RestartCount}}|{{.Config.OpenStdin}}";
        assert_eq!(d.inspect(&c, st)?, "running|0|true");
        assert!(!d.exec(&c, &["pi", "--version"])?.is_empty());

        let line = wait_until("Pi PID 1 RPC", 30, || {
            Ok(d.attach_rpc(&c, "{\"type\":\"get_state\"}\n").ok())
        })?;
        let rpc: Value = serde_json::from_str(&line)?;
        assert!(
            rpc["type"] == "response" && rpc["command"] == "get_state" && rpc["success"] == true
        );
        let sess = rpc["data"]["sessionFile"].as_str().unwrap_or("");
        assert!(sess.starts_with("/home/node/.pi/agent/sessions/--work--/"));

        // docker create -i sets StdinOnce=true; disconnecting restarts PID 1 via restart policy.
        wait_until("Pi after detach", 15, || {
            let s = d.inspect(&c, "{{.State.Status}}|{{.Config.OpenStdin}}")?;
            Ok((s == "running|true").then_some(()))
        })?;
        let sh = "echo pi-ok > /work/pi-check && rm /work/pi-check";
        d.exec(&c, &["sh", "-c", sh])?;
        stop_app(&f, &ctx, &m, &vol)?;
    }

    // 3. T3: start, loopback-only port, HTTP readiness, CLI/pairing, shared /work, stop.
    {
        let port = free_port()?;
        let port_s = port.to_string();
        let mut spec = recipe("t3.yaml", &t3_svc, &imgs[2].1)?;
        let orig = spec["port"].as_u64().context("Missing port")?.to_string();
        spec["port"] = json!(port);
        spec["homeVolume"] = json!(format!("hydra-qa-t3-home-{run}"));
        for a in spec["command"].as_array_mut().context("Missing command")? {
            if a.as_str() == Some(orig.as_str()) {
                *a = json!(port_s);
            }
        }
        let (m, c) = d.stage(f.dir.path(), &vol, "t3.yaml", spec)?;
        assert_eq!(c, t3_ctr);
        start_app(&f, &ctx, &m, &vol, &c)?;
        assert_eq!(f.available()?, json!({"cpu":1,"ram":0,"disk":1}));

        let pfmt = format!("{{{{(index (index .NetworkSettings.Ports \"{port}/tcp\") 0).HostIp}}}}:{{{{(index (index .NetworkSettings.Ports \"{port}/tcp\") 0).HostPort}}}}");
        assert_eq!(d.inspect(&c, &pfmt)?, format!("127.0.0.1:{port}"));

        let url = format!("http://127.0.0.1:{port}/");
        let body = wait_until("T3 HTTP", 60, || {
            match f.client.get(&url).timeout(Duration::from_secs(5)).send() {
                Ok(r) if r.status().is_success() => Ok(Some(r.text().unwrap_or_default())),
                Ok(r) => bail!("Unexpected T3 HTTP status {}", r.status()),
                Err(_) => Ok(None),
            }
        })?;
        let low = body.to_ascii_lowercase();
        assert!(low.contains("<html") || low.contains("<!doctype html"));

        let t3_df = read_dev("Dockerfile");
        for (bin, pfx) in [("t3", "t3@"), ("codex", "@openai/codex@")] {
            let ver = d.exec(&c, &[bin, "--version"])?;
            assert!(!ver.is_empty(), "Empty {bin} --version");
            if let Some(exp) = pin(&t3_df, pfx) {
                assert!(ver.contains(exp), "Unexpected {bin} version: {ver}");
            }
        }
        // Never include the pairing command's output or token in a failure message.
        let issued = d.out(&["exec", &c, "t3", "pair", "--ttl", "5m"])?;
        let text = String::from_utf8_lossy(&issued.stdout);
        ensure!(
            issued.status.success() && text.contains("Token:") && text.contains("Expires:"),
            "Unexpected pairing output"
        );

        let pair = || f.post("/api/pair").header("Origin", f.url()).send();
        for request in [
            f.client
                .post(format!("{}/api/pair", f.url()))
                .header("Origin", f.url()),
            f.post("/api/pair"),
            f.post("/api/pair")
                .header("Origin", "http://untrusted.example"),
        ] {
            assert_eq!(request.send()?.status(), 403);
        }
        let response = pair()?;
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["cache-control"], "no-store");
        let body: Value = response.json()?;
        let token = body["code"]
            .as_str()
            .filter(|s| !s.is_empty() && !s.chars().any(|ch| ch.is_whitespace() || ch.is_control()))
            .context("Missing or invalid pairing token")?;
        let overview = f.api("overview", Value::Null)?;
        let action = &overview["serviceAction"];
        assert_eq!(action["label"], "Pair T3");
        assert_eq!(action["open"]["port"], 3030);
        assert_eq!(action["open"]["aliasHost"], "hydra");
        ensure!(
            !overview.to_string().contains(token),
            "Token leaked in overview"
        );

        let st = "{{.State.Status}}|{{.RestartCount}}";
        assert_eq!(d.inspect(&c, st)?, "running|0");

        let marker = format!("t3-work-{run}");
        let cmd = format!("printf '%s' '{marker}' > /work/qa-marker");
        d.exec(&c, &["sh", "-c", &cmd])?;
        stop_app(&f, &ctx, &m, &vol)?;

        let stopped = pair()?;
        assert_eq!(stopped.status(), 503);
        let error: Value = stopped.json()?;
        ensure!(
            error["error"].is_string()
                && error.get("code").is_none()
                && !error.to_string().contains(token),
            "Unexpected pairing error after service stop"
        );

        let grep = format!("grep -qx '{marker}' /work/qa-marker");
        let job = f.api("jobs", json!({"volume":vol,"command":grep}))?;
        let jid = job["id"].as_str().context("No job ID")?;
        let done = f.wait_state("volume job", 60, |s| {
            s["jobs"]
                .as_array()
                .is_some_and(|js| js.iter().any(|j| j["id"] == jid && j["ended"].is_number()))
        })?;
        let jobs = done["jobs"].as_array().unwrap();
        let row = jobs.iter().find(|j| j["id"] == jid).unwrap();
        assert_eq!(row["status"], "succeeded", "Volume sharing failed: {row}");
    }

    f.api("delete", json!({"id":vol}))?;
    f.wait_state("volume deleted", 60, |s| s["volumes"] == json!([]))?;
    Ok(())
}

#[test]
#[ignore = "requires a dedicated HYDRA_TEST_DOCKER context with postgres:17-alpine and the Linux job image"]
fn docker_on_demand_postgres_survives_until_the_last_consumer_exits() -> Result<()> {
    let ctx = std::env::var("HYDRA_TEST_DOCKER")?;
    ensure!(!ctx.trim().is_empty(), "Empty HYDRA_TEST_DOCKER");
    let mut f = Fixture::new()?;
    let _hub = f.start()?;
    let _worker = f.start_worker(&ctx)?;
    let d = Docker {
        ctx,
        cleanup: vec![],
    };
    f.wait_state("worker", 60, |s| s["devices"][0]["online"] == true)?;
    let source = r#"jobs:
  test:
    runs-on: ubuntu-latest
    strategy:
      fail-fast: false
      matrix:
        shard: [1, 2]
    services:
      db:
        image: postgres:17-alpine
        reuse: true
        env:
          POSTGRES_PASSWORD: fixture
    steps:
      - run: sleep 120
"#;
    f.api("workflow", json!({"source":source}))?;
    let state = wait_until("two live consumers", 60, || {
        let state = f.api("resources", Value::Null)?;
        let jobs = state["jobs"].as_array().context("Missing jobs")?;
        let running = jobs.len() == 2 && jobs.iter().all(|j| j["observed"] == "running");
        Ok(running.then_some(state))
    })?;
    let id = |i: usize| state["jobs"][i]["id"].as_str().context("Missing job ID");
    let (first, second) = (id(0)?, id(1)?);
    // Use a psql client on each job's isolated network, never a host port.
    let sql = |job: &str, query: &str| {
        d.ok(&[
            "run",
            "--rm",
            &format!("--network=hydra-n-{job}"),
            "--env=PGPASSWORD=fixture",
            "postgres:17-alpine",
            "psql",
            "-hdb",
            "-Upostgres",
            "-vON_ERROR_STOP=1",
            "-tAc",
            query,
        ])
    };
    wait_until("PostgreSQL", 45, || {
        Ok((sql(first, "SELECT 1")? == "1").then_some(()))
    })?;
    let db = d.ok(&[
        "ps",
        "-q",
        "--filter",
        &format!("network=hydra-n-{first}"),
        "--filter",
        "ancestor=postgres:17-alpine",
    ])?;
    ensure!(db.lines().count() == 1, "Expected one shared database");
    sql(
        first,
        "CREATE TABLE marker (n int); INSERT INTO marker VALUES (42)",
    )?;
    let cancel = |job: &str| -> Result<()> {
        f.api("cancel", json!({"id":job}))?;
        f.wait_state("cancelled consumer", 60, |state| {
            state["jobs"].as_array().is_some_and(|jobs| {
                jobs.iter()
                    .any(|j| j["id"] == job && j["status"] == "cancelled")
            })
        })?;
        Ok(())
    };
    cancel(first)?;
    let remaining = f.available()?;
    let marker = sql(second, "SELECT n FROM marker");
    cancel(second)?;
    wait_until("database removal", 30, || {
        let found = d.ok(&["ps", "-aq", "--filter", &format!("id={db}")])?;
        Ok(found.is_empty().then_some(()))
    })?;
    // The remaining job reserves scratch disk plus CPU and RAM for itself and the sidecar.
    assert_eq!(remaining, json!({"cpu":2,"ram":2,"disk":4}));
    assert_eq!(marker?, "42");
    assert_eq!(f.available()?, json!({"cpu":4,"ram":4,"disk":5}));
    Ok(())
}
