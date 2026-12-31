// Real native services, loopback-only VPN identities, isolated SQLite state.
// Only the opt-in Docker and Tart tests require external runtimes.
mod common;

use anyhow::{ensure, Context, Result};
use common::{hydra_service, Fixture};
use hmac::{Hmac, Mac};
use reqwest::blocking::RequestBuilder;
use serde_json::{json, Value};
use sha2::Sha256;
use std::{
    fs,
    net::{Ipv4Addr, TcpListener},
};
#[cfg(unix)]
use std::{os::unix::fs::PermissionsExt, process::Command};

#[test]
fn approved_native_profile_runs_when_the_container_engine_is_unavailable() -> Result<()> {
    let mut f = Fixture::new()?;
    let _hub = f.start()?;
    let dir = f.dir.path();
    fs::create_dir_all(dir.join("data"))?;
    f.write(
        "data/profiles.json",
        &json!([{
            "name":"version", "cwd":dir, "args":[env!("CARGO_BIN_EXE_hydra"),"--version"]
        }]),
    )?;
    let mut cfg = f.worker_config("unused");
    cfg["docker"] = json!(dir.join("absent-engine"));
    let _worker = f.start_worker_with(cfg)?;
    let state = f.wait_state("profile advertisement", 30, |s| {
        s["devices"][0]["profiles"][0]["id"].is_string()
    })?;
    let profile = &state["devices"][0]["profiles"][0];
    assert!(profile.get("args").is_none());
    assert!(f
        .api("profile", json!({"device":"pc","profile":"version"}))
        .is_err());
    let job = f.api("profile", json!({"device":"pc","profile":profile["id"]}))?;
    let state = f.wait_state("native exit", 30, |s| s["jobs"][0]["ended"].is_number())?;
    let result = &state["jobs"][0];
    assert_eq!(result["id"], job["id"]);
    assert_eq!(result["status"], "succeeded", "{}", result["error"]);
    assert_eq!(result["execution"]["finished"], true);
    assert_eq!(
        result["log"].as_str().unwrap_or_default().trim(),
        concat!("hydra ", env!("CARGO_PKG_VERSION"))
    );
    Ok(())
}

#[test]
fn enrollment_dispatch_restart_telemetry_and_cancellation() -> Result<()> {
    let mut f = Fixture::new()?;
    let hub = f.start()?;
    assert_eq!(f.get("/api/client").send()?.status(), 403);
    assert_eq!(f.api("client", Value::Null)?["device"]["id"], "pc");
    let source = json!({"source":"jobs:\n  check:\n    runs-on: ubuntu-latest\n    steps: [{run: echo ok}]"});
    f.report(json!({}))?;
    let run = f.api("workflow", source.clone())?;
    assert_eq!(f.api("client", Value::Null)?["busy"], true);
    let job = f.report(json!({}))?["jobs"][0].clone();
    assert_eq!(job["workflow"], run["id"]);
    let id = job["id"].as_str().context("No delivery")?;
    drop(hub);

    let hub = f.start()?;
    assert_eq!(f.report(json!({}))?["jobs"][0]["id"], id);
    f.report(json!({(id):{"exit":0,"telemetry":{"executionMs":51,"secret":"discard"}}}))?;
    f.api(
        "report",
        json!({"workflowVersion":1,"cleaned":{(id):8},"telemetry":{"cpuPct":20}}),
    )?;
    drop(hub);

    let _hub = f.start()?;
    let item = &f.api("history", json!({"kind":"jobs","id":id}))?["item"];
    assert_eq!(item["telemetry"], json!({"executionMs":51,"cleanupMs":8}));
    assert_eq!(item["samples"][0]["executionMs"], 51);
    assert_eq!(item["command"], job["command"]);
    assert_eq!(
        item["events"].as_array().unwrap().last().unwrap()["status"],
        "succeeded"
    );
    assert!(f.api("overview", Value::Null)?["jobs"][0]
        .get("command")
        .is_none());
    assert_eq!(
        f.api("state", Value::Null)?["jobs"][0]["command"],
        job["command"]
    );
    assert_eq!(
        f.api("history", json!({"kind":"devices","id":"pc"}))?["items"][0]["cpuPct"],
        20
    );
    assert_eq!(
        f.api("history", json!({"kind":"workflows","id":run["id"]}))?["jobs"][0]["id"],
        id
    );
    f.report(json!({}))?;
    assert_eq!(
        f.api("state", Value::Null)?["workflows"][0]["status"],
        "succeeded"
    );
    let second = f.api("workflow", source)?;
    f.api("cancelworkflow", json!({"id":second["id"]}))?;
    assert_eq!(
        f.api("state", Value::Null)?["workflows"][0]["status"],
        "cancelled"
    );
    assert_eq!(f.api("client", Value::Null)?["busy"], false);
    Ok(())
}

#[test]
fn private_client_download_requires_enrollment_and_an_exact_target() -> Result<()> {
    let mut f = Fixture::new()?;
    let _hub = f.start()?;
    let download = "/hydra-client/linux-x64";
    assert_eq!(f.get(download).send()?.status(), 404);
    let dir = f.dir.path().join("bin/linux-x64");
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("hydra"), "sample executable")?;
    assert_eq!(
        f.get(download).send()?.error_for_status()?.text()?,
        "sample executable"
    );
    assert_eq!(
        f.api("overview", Value::Null)?["clientTargets"],
        json!(["linux-x64"])
    );
    let windows = f.dir.path().join("bin/win32-x64");
    fs::create_dir_all(&windows)?;
    fs::write(windows.join("hydra.exe"), "windows executable")?;
    assert_eq!(
        f.get("/hydra-client/win32-x64")
            .send()?
            .error_for_status()?
            .text()?,
        "windows executable"
    );
    fs::remove_file(dir.join("hydra"))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(f.dir.path().join("config-hub.json"), dir.join("hydra"))?;
    assert_eq!(f.get(download).send()?.status(), 404);
    for path in [
        "/hydra-client/linux-x64/hydra",
        "/hydra-client/unknown",
        "/hydra-client/config-hub.json",
    ] {
        assert!(f.get(path).send()?.status().is_client_error());
    }
    assert_eq!(
        f.get(download)
            .header("Host", "untrusted.example")
            .send()?
            .status(),
        403
    );
    assert_eq!(
        f.get(download)
            .header("Origin", "https://untrusted.example")
            .send()?
            .status(),
        403
    );
    Ok(())
}

#[test]
fn operator_can_submit_and_observe_work_on_either_network() -> Result<()> {
    for (mut f, device) in [(Fixture::new()?, "pc"), (Fixture::netbird()?, "local")] {
        let _hub = f.start()?;
        f.report(json!({}))?;
        let job = f.api("jobs", json!({"command":"echo ok"}))?;
        assert_eq!(f.report(json!({}))?["jobs"][0]["id"], job["id"]);
        let inventory = f.api("resources", Value::Null)?;
        assert_eq!(inventory["nodes"][0]["id"], device);
        assert_eq!(inventory["jobs"][0]["node"], device);
        assert_eq!(inventory["jobs"][0]["id"], job["id"]);
    }
    Ok(())
}

#[test]
fn restricted_devices_can_report_but_cannot_manage_or_download() -> Result<()> {
    for (mut f, role) in [
        (Fixture::new()?, "inferenceOwner"),
        (Fixture::new()?, "workerOwner"),
        (Fixture::netbird()?, "inferenceOnly"),
        (Fixture::netbird()?, "workerOnly"),
    ] {
        if f.config["network"]["provider"] == "netbird" {
            f.config["devices"]["local"][role] = json!(true);
        } else {
            f.config["owner"] = json!(2);
            f.config["devices"]["pc"][role] = json!(1);
        }
        let _hub = f.start()?;
        assert_eq!(
            f.report(json!({}))?,
            json!({"jobs":[],"leases":[],"volumes":[],"persistent":[]})
        );
        for path in [
            "/",
            "/hydra-client/linux-x64",
            "/api/state",
            "/api/resources",
            "/api/client",
            "/api/overview",
        ] {
            assert_eq!(
                f.get(path).header("X-Hydra", "1").send()?.status(),
                403,
                "{role} {path}"
            );
        }
        for path in [
            "/api/jobs",
            "/api/workflow",
            "/api/pair",
            "/api/volumes",
            "/api/events",
        ] {
            assert_eq!(
                f.post(path).json(&json!({})).send()?.status(),
                403,
                "{role} {path}"
            );
        }
        assert_eq!(
            f.post("/api/report")
                .header("Origin", f.url())
                .body("{}")
                .send()?
                .status(),
            403
        );
    }
    Ok(())
}

#[test]
fn wrong_owner_unknown_device_tagged_and_stopped_identity_fail_closed() -> Result<()> {
    for changes in [
        json!({"UserID":2}),
        json!({"ID":"other"}),
        json!({"Tags":["tag:ci"]}),
        json!({"TailscaleIPs":["127.0.0.2"]}),
        Value::Null,
    ] {
        let mut f = Fixture::new()?;
        if let Some(map) = changes.as_object() {
            f.identity["Self"]
                .as_object_mut()
                .unwrap()
                .extend(map.clone());
        } else {
            f.identity["BackendState"] = json!("Stopped");
        }
        let _hub = f.start()?;
        assert_eq!(f.get("/").send()?.status(), 403);
        assert_eq!(f.post("/api/report").json(&json!({})).send()?.status(), 403);
    }
    Ok(())
}

// The production proxies bind fixed loopback ports. Never send test requests
// to an operator's existing service when running this suite on the hub.
fn available(port: u16) -> Result<bool> {
    match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            eprintln!("Port {port} already in use, leaving the operator's proxy alone");
            Ok(false)
        }
        Err(e) => Err(e.into()),
    }
}

#[test]
fn dashboard_alias_requires_local_membership_and_restricts_control_routes() -> Result<()> {
    if !available(18787)? {
        return Ok(());
    }
    let mut f = Fixture::new()?;
    f.identity["CurrentTailnet"] = json!({"MagicDNSSuffix":"example.test"});
    for (id, extra) in [
        (1, json!({})),
        (2, json!({"ShareeNode":true})),
        (3, json!({"Tags":["tag:ci"]})),
        (4, json!({"DNSName":"node.other.test."})),
        (5, json!({"DNSName":"node.notexample.test."})),
        (6, json!({"DNSName":""})),
    ] {
        let mut peer = json!({"UserID":id,"DNSName":"node.example.test."});
        peer.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        f.identity["Peer"][id.to_string()] = peer;
        f.identity["User"][id.to_string()] =
            json!({"LoginName":format!("member{id}@example.test")});
    }
    let _hub = f.start()?;
    f.write(
        "config-alias.json",
        &json!({"hub":f.url(),"names":["fleet"],"owner":"owner@example.test",
        "dashboardTailnet":{"cli":f.config["tailscale"],"socket":"test.sock"}}),
    )?;
    let _alias = f.start_service(&["alias"], 18787)?;
    let request = |path: &str| {
        f.client
            .get(format!("http://127.0.0.1:18787{path}"))
            .header("Host", "fleet")
            .header("X-Hydra", "1")
    };
    let member = |path: &str| request(path).header("Tailscale-User-Login", "member1@example.test");
    assert_eq!(request("/").send()?.status(), 403);
    assert_eq!(
        member("/").send()?.error_for_status()?.text()?,
        f.get("/").send()?.text()?
    );
    assert_eq!(member("/api/overview").send()?.status(), 200);
    assert_eq!(
        member("/api/state")
            .header("Origin", "http://other.example")
            .send()?
            .status(),
        403
    );
    for id in 2..=6 {
        assert_eq!(
            request("/")
                .header("Tailscale-User-Login", format!("member{id}@example.test"))
                .send()?
                .status(),
            403,
            "member {id}"
        );
    }
    for path in [
        "/api/events",
        "/api/report",
        "/api/pair",
        "/hydra-client/linux-x64",
    ] {
        assert_eq!(member(path).send()?.status(), 403, "{path}");
    }
    Ok(())
}

#[test]
fn signed_delivery_survives_restart_and_relay_only_accepts_its_event_route() -> Result<()> {
    let mut f = Fixture::new()?;
    let secret = hex::encode(rand::random::<[u8; 32]>());
    fs::create_dir(f.dir.path().join("data"))?;
    // Reconciliation must never use an operator's GitHub account.
    f.write("data/repositories.json",&json!([{"id":1,"repo":"org/project","workflow":".hydra/ci.yml","secret":secret,"gh":"/bin/false"}]))?;
    let event=json!({"repository":{"id":1,"full_name":"org/project","private":true},"ref":"refs/heads/main","before":"a".repeat(40),"after":"b".repeat(40),"sender":{"login":"member"}}).to_string();
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())?;
    mac.update(event.as_bytes());
    let sig = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
    let signed = |req: RequestBuilder| {
        req.header("X-Hub-Signature-256", &sig)
            .header("X-GitHub-Event", "push")
            .header("X-GitHub-Delivery", "one")
            .body(event.clone())
    };
    let hub = f.start()?;
    let direct = || signed(f.post("/api/events"));
    assert_eq!(direct().header("Origin", f.url()).send()?.status(), 403);
    assert_eq!(
        direct().header("X-GitHub-Event", "ping").send()?.status(),
        403
    );
    assert_eq!(direct().body(format!("{event} ")).send()?.status(), 403);
    assert_eq!(direct().send()?.status(), 202);
    drop(hub);
    let _hub = f.start()?;
    assert_eq!(signed(f.post("/api/events")).send()?.status(), 202);
    if available(9876)? {
        let route = format!("/{}", hex::encode(rand::random::<[u8; 32]>()));
        fs::write(f.dir.path().join("route"), &route)?;
        f.write("config-relay.json", &json!({"hub":f.url()}))?;
        let _relay = f.start_service(&["relay", "config-relay.json", "route"], 9876)?;
        let url = format!("http://127.0.0.1:9876{route}");
        assert_eq!(
            f.client
                .get("http://127.0.0.1:9876/api/state")
                .send()?
                .status(),
            404
        );
        assert_eq!(f.client.get(&url).send()?.status(), 404);
        assert_eq!(f.client.post(&url).send()?.status(), 403);
        assert_eq!(
            signed(f.client.post(&url))
                .body("modified")
                .send()?
                .status(),
            403
        );
        assert_eq!(signed(f.client.post(&url)).send()?.status(), 202);
    }
    let db = rusqlite::Connection::open_with_flags(
        f.dir.path().join("state.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let count: i64 = db.query_row("SELECT COUNT(*) FROM repository_events", [], |r| r.get(0))?;
    assert_eq!(count, 1);
    Ok(())
}

#[test]
fn ticket_and_terminal_state_survive_a_real_hub_restart() -> Result<()> {
    let mut f = Fixture::new()?;
    let hub = f.start()?;
    let report = |f: &Fixture, ticket: Value, id: &str, state: Value| {
        f.api(
            "report",
            json!({
                "executionVersion":1,"runs":{(id):state},"tickets":{(id):ticket}
            }),
        )
    };
    f.report(json!({}))?;
    let j = f.api("jobs", json!({"command":"echo protected-command"}))?;
    let id = j["id"].as_str().unwrap();
    let offer = report(&f, Value::Null, id, json!({}))?;
    let ticket = &offer["jobs"][0]["execution"]["ticket"];
    let next = report(
        &f,
        ticket.clone(),
        id,
        json!({"prepared":true,"running":true}),
    )?;
    assert_eq!(
        f.api("resources", Value::Null)?["jobs"][0]["observed"],
        "running"
    );
    let current = &next["jobs"][0]["execution"]["ticket"];
    assert_ne!(current, ticket);
    drop(hub);
    let _hub = f.start()?;
    report(
        &f,
        ticket.clone(),
        id,
        json!({"exit":1,"telemetry":{"executionMs":987}}),
    )?;
    let resources = f.api("resources", Value::Null)?;
    assert!(!resources.to_string().contains("protected-command"));
    assert_eq!(resources["jobs"][0]["observed"], "acknowledged");
    assert_eq!(resources["jobs"][0]["execution"]["id"], ticket["id"]);
    report(&f, current.clone(), id, json!({"exit":0}))?;
    let record = f.api("history", json!({"kind":"jobs","id":id}))?;
    assert!(!record["item"]["samples"]
        .to_string()
        .contains("executionMs"));
    assert_eq!(
        f.api("resources", Value::Null)?["jobs"][0]["status"],
        "succeeded"
    );
    Ok(())
}

#[test]
fn mounted_jobs_require_volume_support_even_after_hub_restart() -> Result<()> {
    let mut f = Fixture::new()?;
    let hub = f.start()?;
    let volume = json!({"name":"project","device":"pc","disk":2});
    f.report(json!({}))?;
    assert_eq!(f.post("/api/volumes").json(&volume).send()?.status(), 400);
    f.api("report", json!({"volumeVersion":1,"persistent":[]}))?;
    let v = f.api("volumes", volume)?;
    let id = v["id"].as_str().context("No volume ID")?;
    let ready = json!({"volumeVersion":1,"volumes":{(id):{"ready":true}},"persistent":[]});
    f.api("report", ready.clone())?;
    let state = f.api("state", Value::Null)?;
    assert!(state.get("workspaces").is_none());
    let storage = &state["volumes"][0];
    assert_eq!(storage["id"], id);
    for field in ["cpu", "ram", "commandUse", "used", "service"] {
        assert!(
            storage.get(field).is_none(),
            "Unexpected volume field {field}"
        );
    }
    // An old request must not silently execute in a temporary directory.
    assert_eq!(
        f.post("/api/jobs")
            .json(&json!({"workspace":id,"command":"true"}))
            .send()?
            .status(),
        400
    );
    let job = f.api(
        "jobs",
        json!({"volume":id,"command":"true","cpu":2,"ram":3}),
    )?;
    drop(hub);

    let _hub = f.start()?;
    let old_worker = f.report(json!({}))?;
    assert_eq!(old_worker["jobs"], json!([]));
    let offer = f.api("report", ready)?;
    let mounted = &offer["jobs"][0];
    assert_eq!(mounted["id"], job["id"]);
    assert_eq!(mounted["device"], "pc");
    assert_eq!(mounted["volume"], id);
    assert_eq!(mounted["cpu"], 2);
    assert_eq!(mounted["ram"], 3);
    assert!(mounted.get("workspace").is_none());
    Ok(())
}

#[test]
#[ignore = "requires a dedicated HYDRA_TEST_DOCKER context and Linux job image"]
fn docker_real_worker_writes_and_reads_volume_across_jobs() -> Result<()> {
    let context = std::env::var("HYDRA_TEST_DOCKER")?;
    let mut f = Fixture::new()?;
    let _hub = f.start()?;
    let _worker = f.start_worker(&context)?;
    let wait = |e: &str, ready: &dyn Fn(&Value) -> bool| f.wait_state(e, 120, ready);
    wait("worker registration", &|state| {
        state["devices"][0]["online"] == true
    })?;
    let v = f.api(
        "volumes",
        json!({"name":"volume-smoke","device":"pc","disk":1}),
    )?;
    let volume = v["id"].as_str().context("No volume ID")?;
    wait("volume creation", &|state| {
        state["volumes"][0]["status"] == "ready"
    })?;
    let available = json!({"cpu":4,"ram":4,"disk":4});
    assert_eq!(f.available()?, available);

    // A mounted job and a persistent application compete for real node
    // capacity. The application must stay stopped until the hub grants it.
    let live = f.api(
        "jobs",
        json!({"volume":volume,"cpu":2,"ram":3,"command":"sleep 180"}),
    )?;
    wait("live mounted job", &|s| {
        s["jobs"][0]["id"] == live["id"]
            && f.api("resources", Value::Null)
                .is_ok_and(|r| r["jobs"][0]["observed"] == "running")
    })?;
    let manifest = f.dir.path().join("service.yaml");
    fs::write(
        &manifest,
        format!(
            "name: test-{volume}\nimage: {}\ncpu: 1\nram: 2\ncommand: [sleep, '300']\n",
            hydra::worker::IMAGE
        ),
    )?;
    let service = |action: &str| hydra_service(&context, action, &manifest, volume);
    service("start")?;
    let pending = wait("capacity wait", &|s| {
        s["services"][0]["status"] == "pending"
    })?;
    let inspected: Value = serde_json::from_str(&service("inspect")?)?;
    assert_eq!(inspected["running"], false);
    assert_eq!(pending["services"][0]["id"], inspected["id"]);
    assert_eq!(pending["services"][0]["reserved"], false);

    f.api("cancel", json!({"id":live["id"]}))?;
    wait("job cancellation", &|s| {
        s["jobs"][0]["status"] == "cancelled"
            && f.api("resources", Value::Null)
                .is_ok_and(|r| r["jobs"][0]["observed"] == "exited")
    })?;
    wait("persistent service startup", &|s| {
        s["services"][0]["status"] == "ready"
    })?;
    let resources = f.api("resources", Value::Null)?;
    let app = &resources["services"][0];
    assert_eq!(app["id"], inspected["id"]);
    assert_eq!(app["lifetime"], "persistent");
    assert_eq!(app["volume"], volume);
    assert_eq!(app["reserved"], true);
    assert_eq!(
        resources["nodes"][0]["available"],
        json!({"cpu":3,"ram":2,"disk":4})
    );
    assert!(f.api("delete", json!({"id":volume})).is_err());

    let run = |command: &str| -> Result<()> {
        let j = f.api("jobs", json!({"volume":volume,"command":command}))?;
        let state = wait("mounted job completion", &|s| {
            s["jobs"][0]["id"] == j["id"] && s["jobs"][0]["ended"].is_number()
        })?;
        let done = &state["jobs"][0];
        assert_eq!(done["status"], "succeeded", "{}", done["error"]);
        assert_eq!(done["execution"]["finished"], true);
        assert_eq!(done["cpu"], 1);
        assert_eq!(done["ram"], 1);
        Ok(())
    };
    run("echo preserved > greeting")?;
    service("stop")?;
    wait("persistent service removal", &|s| {
        s["services"] == json!([])
    })?;
    assert_eq!(f.available()?, available);
    run("grep -qx preserved greeting")?;
    f.api("delete", json!({"id":volume}))?;
    wait("volume removal", &|s| s["volumes"] == json!([]))?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn private_changes_submit_only_explicit_local_workflows_on_either_network() -> Result<()> {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let workflow = "jobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo {{HYDRA_CHANGE_SHA}}\n";
    let wrong_key = STANDARD.encode([9u8; 32]);
    for (mut f, device, expected_provider) in [
        (Fixture::new()?, "pc", None),
        (Fixture::netbird()?, "local", Some("netbird")),
    ] {
        let _hub = f.start()?;
        let state = f.api("state", Value::Null)?;
        let (worker_cfg, bad_node) = match expected_provider {
            Some("netbird") => {
                let key = f.identity["publicKey"]
                    .as_str()
                    .context("Missing NetBird publicKey")?;
                assert_eq!(state["networkProvider"], "netbird");
                assert_eq!(state["hubKey"], key);
                (
                    json!({"url":f.url(),"node":key,"network":f.config["network"]}),
                    wrong_key.as_str(),
                )
            }
            _ => {
                assert!(state.get("networkProvider").is_none());
                assert_eq!(state["hubIP"], "127.0.0.1");
                (
                    json!({"url":f.url(),"node":"local","tailscale":f.config["tailscale"]}),
                    "wrong-node",
                )
            }
        };
        f.report(json!({}))?;
        f.write("config-worker.json", &worker_cfg)?;
        fs::write(f.dir.path().join("local.yml"), workflow)?;
        let gh_sha = "a".repeat(40);
        let gl_sha = "b".repeat(40);
        let changes = [
            (
                "github",
                "gh",
                "org/project",
                "repos/org/project",
                "pulls/5",
                "pulls/6",
                gh_sha.as_str(),
                json!({"id":1,"private":true,"full_name":"org/project"}),
                json!({"number":5,"state":"open","head":{"repo":{"id":1},"sha":gh_sha},"base":{"repo":{"id":1}}}),
                json!({"number":6,"state":"open","head":{"repo":{"id":2},"sha":"c".repeat(40)},"base":{"repo":{"id":1}}}),
            ),
            (
                "gitlab",
                "glab",
                "org/sub/project",
                "projects/org%2Fsub%2Fproject",
                "merge_requests/5",
                "merge_requests/6",
                gl_sha.as_str(),
                json!({"id":1,"visibility":"private","path_with_namespace":"org/sub/project"}),
                json!({"iid":5,"state":"opened","source_project_id":1,"target_project_id":1,"sha":gl_sha}),
                json!({"iid":6,"state":"opened","source_project_id":2,"target_project_id":1,"sha":"d".repeat(40)}),
            ),
        ];
        for (i, (provider, cli, repo, base, path, fork_path, sha, project, change, fork_change)) in
            changes.into_iter().enumerate()
        {
            let cmd = f.dir.path().join(cli);
            let script = format!(
                r#"#!/bin/sh
test "$1" = api || exit 1
case "$2" in
{base}) echo '{project}';;
{base}/{path}) echo '{change}';;
{base}/{fork_path}) echo '{fork_change}';;
*) exit 2;;
esac
"#
            );
            fs::write(&cmd, script)?;
            fs::set_permissions(&cmd, fs::Permissions::from_mode(0o700))?;
            let invoke = |args: &[&str]| {
                Command::new(env!("CARGO_BIN_EXE_hydra"))
                    .current_dir(f.dir.path())
                    .env_clear()
                    .env("PATH", f.dir.path())
                    .args(["integrate", provider, repo])
                    .args(args)
                    .output()
            };
            // Cross-project changes must fail closed without scheduling work.
            let rejected = invoke(&["6", "--run", "local.yml"])?;
            assert!(
                !rejected.status.success(),
                "{provider} accepted cross-project change on {device}"
            );
            assert!(
                String::from_utf8_lossy(&rejected.stderr).contains("same private project"),
                "{}",
                String::from_utf8_lossy(&rejected.stderr)
            );
            let state = f.api("state", Value::Null)?;
            assert_eq!(state["jobs"].as_array().unwrap().len(), i);
            assert_eq!(state["workflows"].as_array().unwrap().len(), i);
            for run in [false, true] {
                let result = if run {
                    invoke(&["5", "--run", "local.yml"])?
                } else {
                    invoke(&["5"])?
                };
                ensure!(
                    result.status.success(),
                    "{provider} ({device}, run={run}): {}",
                    String::from_utf8_lossy(&result.stderr)
                );
                let reply: Value = serde_json::from_slice(&result.stdout)?;
                assert_eq!(reply["provider"], provider);
                assert_eq!(reply["repo"], repo);
                assert_eq!(reply["number"], 5);
                assert_eq!(reply["revision"], sha);
                let state = f.api("state", Value::Null)?;
                assert_eq!(
                    state["jobs"].as_array().unwrap().len(),
                    i + usize::from(run)
                );
                assert_eq!(
                    state["workflows"].as_array().unwrap().len(),
                    i + usize::from(run)
                );
                let assignments = f.report(json!({}))?;
                let jobs = assignments["jobs"].as_array().context("No job list")?;
                assert_eq!(jobs.len(), usize::from(run));
                if run {
                    let workflow_id = reply["workflow"]["id"]
                        .as_str()
                        .context("Missing workflow ID")?;
                    let job = &jobs[0];
                    assert_eq!(job["workflow"], workflow_id);
                    assert_eq!(job["device"], device);
                    let command = job["command"].as_str().context("Missing job command")?;
                    assert!(command.contains(&format!("echo {sha}")));
                    assert!(!command.contains("{{HYDRA_CHANGE_SHA}}"));
                    let id = job["id"].as_str().context("Missing delivery ID")?;
                    assert_eq!(f.report(json!({(id):{"exit":0}}))?["jobs"], json!([]));
                    let done = f.api("state", Value::Null)?;
                    assert_eq!(done["jobs"][0]["id"], id);
                    assert_eq!(done["jobs"][0]["status"], "succeeded");
                    assert_eq!(done["jobs"][0]["exit"], 0);
                    assert_eq!(done["workflows"][0]["id"], workflow_id);
                    assert_eq!(done["workflows"][0]["status"], "succeeded");
                } else {
                    assert!(reply.get("workflow").is_none());
                }
            }
        }
        // Hub identity mismatch must fail closed on both Tailscale and NetBird.
        let mut bad_cfg = worker_cfg;
        bad_cfg["node"] = json!(bad_node);
        f.write("config-worker.json", &bad_cfg)?;
        for (provider, repo) in [("github", "org/project"), ("gitlab", "org/sub/project")] {
            let blocked = Command::new(env!("CARGO_BIN_EXE_hydra"))
                .current_dir(f.dir.path())
                .env_clear()
                .env("PATH", f.dir.path())
                .args(["integrate", provider, repo, "5", "--run", "local.yml"])
                .output()?;
            assert!(
                !blocked.status.success(),
                "{provider} submitted despite hub identity mismatch on {device}"
            );
            assert!(
                String::from_utf8_lossy(&blocked.stderr).contains("Hub identity changed"),
                "{}",
                String::from_utf8_lossy(&blocked.stderr)
            );
        }
        let state = f.api("state", Value::Null)?;
        assert_eq!(state["jobs"].as_array().unwrap().len(), 2);
        assert_eq!(state["workflows"].as_array().unwrap().len(), 2);
    }
    Ok(())
}

#[test]
#[ignore = "requires a dedicated HYDRA_TEST_DOCKER context and Linux job image"]
fn docker_lost_engine_cannot_free_a_live_container_after_worker_crash() -> Result<()> {
    let context = std::env::var("HYDRA_TEST_DOCKER")?;
    let mut f = Fixture::new()?;
    let _hub = f.start()?;
    let first = f.start_worker(&context)?;
    f.wait_state("worker", 60, |s| s["devices"][0]["online"] == true)?;
    let initial = f.available()?;
    let job = f.api("jobs", json!({"command":"sleep 180","cpu":2,"ram":2}))?;
    let id = job["id"].as_str().context("No job ID")?;
    let container = format!("hydra-j-{id}");
    let docker = |action: &[&str]| {
        std::process::Command::new("docker")
            .args(["--context", &context])
            .args(action)
            .arg(&container)
            .output()
    };
    let result = (|| -> Result<()> {
        f.wait_state("first execution", 60, |_| {
            f.api("resources", Value::Null)
                .is_ok_and(|r| r["jobs"][0]["observed"] == "running")
        })?;
        let charged = f.available()?;
        ensure!(charged["cpu"].as_f64() < initial["cpu"].as_f64());
        drop(first);
        // Use an absent context to lose contact without touching the daemon.
        let unavailable = f.start_worker(&format!("unavailable-{id}"))?;
        f.wait_state("loss of contact", 60, |s| {
            s["devices"][0]["engineDown"] == true
        })?;
        assert_eq!(f.available()?, charged);
        f.api("cancel", json!({"id":id}))?;
        assert_eq!(
            f.api("state", Value::Null)?["jobs"][0]["status"],
            "cancelling"
        );
        let live = docker(&["inspect", "--format", "{{.State.Running}}"])?;
        ensure!(live.status.success() && live.stdout.trim_ascii() == b"true");
        drop(unavailable);
        let _reconnected = f.start_worker(&context)?;
        f.wait_state("confirmed stop", 60, |s| {
            s["jobs"][0]["status"] == "cancelled"
        })?;
        assert_eq!(f.available()?, initial);
        Ok(())
    })();
    let _ = docker(&["rm", "-f"]);
    result
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
#[ignore = "requires Docker and HYDRA_TEST_TART pointing at dedicated tart-setup output"]
fn macos_job_runs_in_a_fresh_tart_guest() -> Result<()> {
    let mut f = Fixture::candidate()?;
    f.config["devices"]["pc"]["ram"] = json!(8);
    f.config["devices"]["pc"]["disk"] = json!(40);
    let _hub = f.start()?;
    let mut config = f.worker_config(&std::env::var("HYDRA_TEST_DOCKER")?);
    let setup: Value = serde_json::from_slice(&fs::read(std::env::var("HYDRA_TEST_TART")?)?)?;
    ensure!(setup["tart"].is_object(), "Missing Tart base");
    config["tart"] = setup["tart"].clone();
    let _worker = f.start_worker_with(config)?;
    f.wait_state("Tart capability", 60, |s| {
        s["devices"][0]["capabilities"]["tart"]["arch"] == "arm64"
    })?;
    let source = r#"jobs:
  check:
    runs-on: macos-latest
    requires: {cpu: 2, memory: 4GiB}
    steps:
      - run: test "$(uname -s)" = Darwin && sw_vers -productVersion && echo guest-complete
"#;
    f.api("workflow", json!({"source":source}))?;
    let state = f.wait_state("macOS assignment", 300, |s| {
        s["jobs"][0]["ended"].is_number()
    })?;
    let job = &state["jobs"][0];
    assert_eq!(job["status"], "succeeded", "{}", job["error"]);
    assert_eq!(job["execution"]["finished"], true);
    ensure!(job["log"]
        .as_str()
        .unwrap_or_default()
        .contains("guest-complete"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn setup_join_probes_the_selected_engine_before_persisting_it() -> Result<()> {
    let f = Fixture::new()?;
    let dir = f.dir.path();
    f.write(
        "status.json",
        &json!({
            "BackendState":"Running",
            "Self":{"UserID":1,"ID":"local","TailscaleIPs":["100.64.0.1"]},
            "Peer":{"hub":{"UserID":1,"ID":"hub","TailscaleIPs":["100.64.0.2"]}}
        }),
    )?;
    let docker = dir.join("docker");
    fs::write(
        &docker,
        r#"#!/bin/sh
echo "$*" >> calls
case "$*" in
  "--context test info --format {{json .}}")
    printf '{"OSType":"%s","Architecture":"arm64","NCPU":4,"MemTotal":4294967296}' "$OS" ;;
  "--context test image inspect "*) exit 1 ;;
  "--context test pull "*) exit 0 ;;
  *) exit 2 ;;
esac
"#,
    )?;
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700))?;
    let mut join = Command::new(env!("CARGO_BIN_EXE_hydra"));
    join.current_dir(dir)
        .args(["setup", "join", "100.64.0.2", "--cli"])
        .arg(dir.join("identity"))
        .env_clear()
        .env("PATH", dir)
        .env("DOCKER_HOST", "tcp://example.invalid:2375");
    let config = dir.join("config-worker.json");
    assert!(!join.output()?.status.success());
    assert!(!dir.join("calls").exists() && !config.exists());

    join.env("DOCKER_CONTEXT", "test");
    assert!(!join.env("OS", "windows").output()?.status.success());
    assert!(!config.exists());
    let result = join.env("OS", "linux").output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let saved: Value = serde_json::from_slice(&fs::read(config)?)?;
    assert_eq!(saved["docker"], docker.to_str().unwrap());
    assert_eq!(saved["args"], json!(["--context", "test"]));
    let calls = fs::read_to_string(dir.join("calls"))?;
    assert_eq!(calls.lines().filter(|s| s.contains("info")).count(), 2);
    assert!(calls.ends_with(&format!("--context test pull {}\n", hydra::worker::IMAGE)));
    Ok(())
}

#[test]
#[ignore = "requires HYDRA_TEST_PREVIOUS from before the volume migration and a dedicated HYDRA_TEST_DOCKER"]
fn restore_workspace_backup_as_volume() -> Result<()> {
    use rusqlite::{Connection, OpenFlags};

    let context = std::env::var("HYDRA_TEST_DOCKER")?;
    let mut f = Fixture::candidate()?;
    let previous = fs::canonicalize(std::env::var("HYDRA_TEST_PREVIOUS")?)?;
    let candidate = std::mem::replace(&mut f.binary, previous);
    let job = |f: &Fixture, target: Value| -> Result<()> {
        let id = f.api("jobs", target)?["id"].clone();
        let state = f.wait_state("job completion", 90, |s| {
            s["jobs"][0]["id"] == id && s["jobs"][0]["ended"].is_number()
        })?;
        let result = &state["jobs"][0];
        assert_eq!(result["status"], "succeeded", "{}", result["error"]);
        Ok(())
    };
    let volume = {
        let _hub = f.start()?;
        let _worker = f.start_worker(&context)?;
        f.wait_state("previous worker", 60, |s| s["devices"][0]["online"] == true)?;
        let row = f.api(
            "workspaces",
            json!({"device":"pc","name":"upgrade","cpu":2,"ram":2,"disk":1}),
        )?;
        let id = row["id"].as_str().context("Missing workspace ID")?;
        let old = f.wait_state("workspace creation", 90, |s| {
            s["workspaces"][0]["status"] == "ready"
        })?;
        assert_eq!(old["devices"][0]["reserved"], 2);
        assert_eq!(old["devices"][0]["ramFree"], 2);
        job(
            &f,
            json!({"workspace":id,"command":"echo persisted > greeting"}),
        )?;
        id.to_owned()
    };

    // Exercise the documented backup and restoration path. The new hub must
    // never see the old database or its journal in place of the restored copy.
    let open = |name: &str| {
        Connection::open_with_flags(f.dir.path().join(name), OpenFlags::SQLITE_OPEN_READ_ONLY)
    };
    let backup = f.dir.path().join("before.db");
    open("state.db")?.execute("VACUUM INTO ?1", [backup.to_str().context("Backup path")?])?;
    assert_eq!(
        open("before.db")?.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?,
        "ok"
    );
    fs::copy(backup, f.dir.path().join("restored.db"))?;
    f.config["db"] = json!("restored.db");
    f.binary = candidate;

    // Reproduce the exact crash window even when the old worker finished
    // its cleanup before we stopped it. A created job also pins storage.
    let name = format!("hydra-j-{}", uuid::Uuid::new_v4());
    let disk = format!("hydra-w-{volume}");
    let docker = |args: &[&str]| -> Result<String> {
        let result = std::process::Command::new("docker")
            .args(["--context", &context])
            .args(args)
            .output()?;
        ensure!(result.status.success(), "Docker {} failed", args[0]);
        Ok(String::from_utf8(result.stdout)?.trim().to_owned())
    };
    docker(&[
        "create",
        "--name",
        &name,
        "--label",
        "hydra=job",
        "--network=none",
        "-v",
        &format!("{disk}:/work"),
        hydra::worker::IMAGE,
        "true",
    ])?;
    let marker = f.dir.path().join("data").join(&name);
    fs::write(&marker, "assigned")?;
    for restart in [false, true] {
        let _hub = f.start()?;
        let _worker = f.start_worker(&context)?;
        let state = f.wait_state("restored volume", 60, |s| {
            s["devices"][0]["online"] == true && s["volumes"][0]["status"] == "ready"
        })?;
        assert_eq!(state["volumes"][0]["id"], volume);
        assert!(state.get("workspaces").is_none());
        let original = state["jobs"].as_array().unwrap().last().unwrap();
        assert_eq!(original["volume"], volume);
        assert!(original.get("workspace").is_none());
        assert_eq!(f.available()?, json!({"cpu":4,"ram":4,"disk":4}));
        job(
            &f,
            json!({"volume":volume,"command":"grep -qx persisted greeting"}),
        )?;
        if restart {
            f.api("delete", json!({"id":volume}))?;
            f.wait_state("volume removal", 60, |s| s["volumes"] == json!([]))?;
            assert_eq!(f.available()?, json!({"cpu":4,"ram":4,"disk":5}));
            assert!(!marker.exists());
            assert!(
                docker(&["volume", "ls", "-q", "--filter", &format!("name=^{disk}$")])?.is_empty()
            );
        }
    }
    Ok(())
}
