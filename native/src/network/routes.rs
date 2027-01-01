// Hub HTTP route admission, dashboard delivery, client downloads and /api/* dispatch.
mod pairing;

use super::{denied, error, reply, response, Input, Reply};
use crate::{github, workflow, Shared};
use anyhow::{anyhow, Context, Result};
use http::header;
use serde_json::{json, Value};
use std::{fs, path::PathBuf, sync::LazyLock};

const CLIENT_TARGETS: [&str; 5] = [
    "darwin-arm64",
    "darwin-x64",
    "win32-x64",
    "linux-x64",
    "linux-arm64",
];

static DASHBOARD_HTML: LazyLock<String> = LazyLock::new(|| {
    let html = include_str!("../../../apps/dashboard/index.html")
        .replacen(
            "/* __HYDRA_STYLES__ */",
            include_str!("../../../apps/dashboard/styles.css").trim_end_matches(['\r', '\n']),
            1,
        )
        .replacen(
            "/* __HYDRA_APP__ */",
            include_str!("../../../apps/dashboard/app.js").trim_end_matches(['\r', '\n']),
            1,
        );
    assert!(
        !html.contains("__HYDRA_STYLES__") && !html.contains("__HYDRA_APP__"),
        "Dashboard asset markers were not expanded"
    );
    html
});

fn client_file(target: &str) -> Option<PathBuf> {
    if !CLIENT_TARGETS.contains(&target) {
        return None;
    }
    let file = std::path::Path::new("bin")
        .join(target)
        .join(if target == "win32-x64" {
            "hydra.exe"
        } else {
            "hydra"
        });
    file.symlink_metadata().ok()?.is_file().then_some(file)
}

fn classify_route(path: &str) -> scheduler::network::HubRoute {
    if path == "/" {
        scheduler::network::HubRoute::Root
    } else if path.starts_with("/hydra-client/") {
        scheduler::network::HubRoute::ClientBin
    } else if path == "/api/events" {
        scheduler::network::HubRoute::Events
    } else if path == "/api/pair" {
        scheduler::network::HubRoute::Pair
    } else if matches!(
        path,
        "/api/client"
            | "/api/resources"
            | "/api/state"
            | "/api/overview"
            | "/api/history"
            | "/api/report"
            | "/api/volumes"
            | "/api/delete"
            | "/api/profile"
            | "/api/workflow"
            | "/api/cancelworkflow"
            | "/api/cache"
            | "/api/jobs"
            | "/api/cancel"
    ) {
        scheduler::network::HubRoute::Api
    } else {
        scheduler::network::HubRoute::Unknown
    }
}

pub(super) fn handle(shared: &Shared, cfg: &Value, id: &str, req: Input) -> Result<Reply> {
    let get = req.method == "GET";
    let post = req.method == "POST";
    let path = req.path.as_str();
    match scheduler::network::hub_route_admit(scheduler::network::HubRouteInput {
        route: classify_route(path),
        is_get: get,
        is_post: post,
        x_hydra: req.header("x-hydra") == "1",
        has_origin: req.headers.contains_key("origin"),
        is_local_ip: cfg["ip"] == req.remote,
        pair_cfg: path == "/api/pair" && pairing::enabled(cfg),
    }) {
        scheduler::network::RouteDecision::Allow => {}
        scheduler::network::RouteDecision::Deny403 => return Ok(denied()),
        scheduler::network::RouteDecision::NotFound404 => return Ok(error(404, "Not found")),
    }
    if get && path == "/" {
        return Ok(response(
            200,
            "text/html; charset=utf-8",
            DASHBOARD_HTML.as_str(),
        ));
    }
    if let Some(target) = path.strip_prefix("/hydra-client/").filter(|_| get) {
        let Some(file) = client_file(target) else {
            return Ok(error(404, "Client unavailable"));
        };
        let mut r = response(200, "application/octet-stream", fs::read(&file)?);
        let filename = file.file_name().unwrap().to_string_lossy();
        r.headers_mut().insert(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\"").parse()?,
        );
        return Ok(r);
    }
    if path == "/api/events" {
        return Ok(if github::webhook(shared, &req.headers, &req.body)? {
            reply(202, json!({}))
        } else {
            denied()
        });
    }
    if path == "/api/pair" {
        return pairing::handle(cfg);
    }
    let lock = || shared.lock().map_err(|_| anyhow!("Hub unavailable"));
    if get && path == "/api/resources" {
        return Ok(reply(200, lock()?.fleet.resources()));
    }
    if get && path == "/api/client" {
        let hub = lock()?;
        let fleet = &hub.fleet;
        return Ok(reply(
            200,
            json!({
                "device": fleet.device(id)?,
                "busy": fleet.device_has_service(id) || fleet.busy(id, true)
            }),
        ));
    }
    if get && matches!(path, "/api/state" | "/api/overview") {
        let mut state = lock()?.fleet.state();
        if path == "/api/overview" {
            for j in state["jobs"].as_array_mut().context("Invalid state")? {
                if j["ended"].is_number() {
                    for k in ["log", "command", "telemetry"] {
                        j.as_object_mut().context("Invalid job")?.remove(k);
                    }
                }
            }
        }
        state["hubIP"] = cfg["ip"].clone();
        if let Some(action) = pairing::action(cfg) {
            state["serviceAction"] = action;
        } else if let Some(map) = state.as_object_mut() {
            map.remove("serviceAction");
        }
        let network = &cfg["network"];
        if let Some(provider @ ("netbird" | "wireguard")) = network["provider"].as_str() {
            state["networkProvider"] = json!(provider);
            state["hubKey"] = cfg["devices"]["local"]["node"].clone();
            if provider == "wireguard" {
                if let Ok(name) = super::identity::interface_name(network["interface"].as_str()) {
                    state["networkInterface"] = json!(name);
                }
            }
        }
        state["clientTargets"] = json!(CLIENT_TARGETS
            .into_iter()
            .filter(|t| client_file(t).is_some())
            .collect::<Vec<_>>());
        return Ok(reply(200, state));
    }
    if !post {
        return Ok(error(404, "Not found"));
    }
    let Ok(body) = serde_json::from_slice::<Value>(&req.body) else {
        return Ok(error(400, "Invalid JSON"));
    };
    if !body.is_object() {
        return Ok(error(400, "Expected an object"));
    }
    if path == "/api/history" {
        return Ok(match lock()?.store.query(&body) {
            Ok(data) => reply(200, data),
            Err(_) => error(400, "Invalid history request or missing record"),
        });
    }
    let (action, input) = match path {
        "/api/report" => (
            "report",
            json!({"id": id, "body": body, "address": req.remote}),
        ),
        "/api/volumes" => ("create", body),
        "/api/delete" => ("remove", body),
        "/api/profile" => ("profile", body),
        "/api/workflow" => {
            match workflow::parse(body["source"].as_str().unwrap_or_default(), &json!({})) {
                Ok(plan) => (
                    "workflow",
                    json!({"plan": plan, "id": uuid::Uuid::new_v4().to_string()}),
                ),
                Err(e) => return Ok(error(400, &e.to_string())),
            }
        }
        "/api/cancelworkflow" => ("cancelWorkflow", body),
        "/api/cache" => ("manageCache", body),
        "/api/jobs" => ("submit", body),
        "/api/cancel" => ("cancel", body),
        _ => return Ok(error(404, "Not found")),
    };
    Ok(match lock()?.apply(action, input) {
        Ok(out) => reply(200, out),
        Err(e) => error(400, &e.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::{handle, DASHBOARD_HTML};
    use crate::{network::Input, Hub, Shared};
    use bytes::Bytes;
    use http_body_util::BodyExt;
    use serde_json::{json, Value};
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };
    use tempfile::TempDir;

    fn test_hub(extra: Value) -> (TempDir, Shared, Value) {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = json!({
            "ip": "127.0.0.1",
            "db": dir.path().join("state.db"),
            "devices": {"pc": {"cpu": 2, "ram": 2, "disk": 4}}
        });
        if let Some(map) = extra.as_object() {
            cfg.as_object_mut().unwrap().extend(map.clone());
        }
        let shared = Arc::new(Mutex::new(Hub::open(cfg.clone()).expect("open hub")));
        (dir, shared, cfg)
    }

    fn req(method: &str, path: &str, headers: &[(&str, &str)]) -> Input {
        Input {
            path: path.into(),
            method: method.into(),
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect::<HashMap<_, _>>(),
            remote: "127.0.0.1".into(),
            body: Bytes::from_static(b"{}"),
        }
    }

    fn body_json(reply: super::Reply) -> Value {
        let bytes = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(reply.into_body().collect())
            .expect("collect")
            .to_bytes();
        serde_json::from_slice(&bytes).expect("json")
    }

    #[test]
    fn dashboard_html_expands_embedded_assets_without_hardcoded_t3_copy() {
        let html = DASHBOARD_HTML.as_str();
        assert!(!html.contains("__HYDRA_STYLES__"));
        assert!(!html.contains("__HYDRA_APP__"));
        assert!(html.contains("<style>"));
        assert!(html.contains("<script>"));
        assert!(html.contains("poll()"));
        for leaked in ["Pair T3", "T3 Code", "openDev", ":3030"] {
            assert!(!html.contains(leaked), "unexpected T3 copy: {leaked}");
        }
    }

    #[test]
    fn disabled_pairing_omits_service_action_and_denies_pair_route() {
        let (_dir, shared, cfg) = test_hub(json!({}));
        for path in ["/api/overview", "/api/state"] {
            let reply = handle(&shared, &cfg, "pc", req("GET", path, &[("x-hydra", "1")]))
                .expect("state reply");
            assert_eq!(reply.status(), 200);
            let body = body_json(reply);
            assert!(body.get("serviceAction").is_none(), "{path}");
            assert!(!body.to_string().contains("Pair T3"), "{path}");
        }
        let denied = handle(
            &shared,
            &cfg,
            "pc",
            req(
                "POST",
                "/api/pair",
                &[("x-hydra", "1"), ("origin", "http://127.0.0.1:8787")],
            ),
        )
        .expect("pair reply");
        assert_eq!(denied.status(), 403);
    }

    #[test]
    fn enabled_pairing_preserves_route_access_checks_and_emits_adapter_metadata() {
        let (_dir, shared, cfg) = test_hub(json!({
            "pair": ["tool", "private-argument"],
            "pairDisplay": {"name":"Editor","port":3030,"aliasHost":"hydra"}
        }));
        let overview = body_json(
            handle(
                &shared,
                &cfg,
                "pc",
                req("GET", "/api/overview", &[("x-hydra", "1")]),
            )
            .expect("overview"),
        );
        assert_eq!(overview["serviceAction"]["label"], "Pair Editor");
        assert!(!overview.to_string().contains("private-argument"));
        assert_eq!(overview["serviceAction"]["open"]["port"], 3030);
        assert_eq!(overview["serviceAction"]["open"]["aliasHost"], "hydra");

        for bad in [
            req(
                "GET",
                "/api/pair",
                &[("x-hydra", "1"), ("origin", "http://127.0.0.1:8787")],
            ),
            req("POST", "/api/pair", &[("origin", "http://127.0.0.1:8787")]),
            req("POST", "/api/pair", &[("x-hydra", "1")]),
        ] {
            let reply = handle(&shared, &cfg, "pc", bad).expect("denied");
            assert_eq!(reply.status(), 403);
        }
    }

    #[cfg(unix)]
    #[test]
    fn generic_pairing_route_returns_token_without_t3_metadata() {
        let (_dir, shared, cfg) = test_hub(json!({
            "pair": ["/bin/sh", "-c", "printf 'Token: ephemeral-token\\n'"]
        }));
        let overview = body_json(
            handle(
                &shared,
                &cfg,
                "pc",
                req("GET", "/api/overview", &[("x-hydra", "1")]),
            )
            .expect("overview"),
        );
        assert_eq!(overview["serviceAction"]["label"], "Pair service");
        assert!(overview["serviceAction"].get("open").is_none());

        let reply = handle(
            &shared,
            &cfg,
            "pc",
            req(
                "POST",
                "/api/pair",
                &[("x-hydra", "1"), ("origin", "http://127.0.0.1:8787")],
            ),
        )
        .expect("pair");
        assert_eq!(reply.status(), 200);
        assert_eq!(body_json(reply), json!({"code": "ephemeral-token"}));
    }

    #[test]
    fn wireguard_state_emits_provider_key_and_valid_interface_without_cli_path() {
        let key = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA=";
        let (_dir, shared, cfg) = test_hub(json!({
            "ip": "10.20.0.1",
            "network": {
                "provider": "wireguard",
                "interface": "wg0",
                "cli": "/usr/local/bin/hydra-wg-read"
            },
            "devices": {
                "local": {"node": key, "cpu": 2, "ram": 2, "disk": 4}
            }
        }));
        for path in ["/api/overview", "/api/state"] {
            let reply = handle(
                &shared,
                &cfg,
                "local",
                req("GET", path, &[("x-hydra", "1")]),
            )
            .expect("state reply");
            assert_eq!(reply.status(), 200);
            let body = body_json(reply);
            assert_eq!(body["networkProvider"], "wireguard", "{path}");
            assert_eq!(body["hubKey"], key, "{path}");
            assert_eq!(body["networkInterface"], "wg0", "{path}");
            assert_eq!(body["hubIP"], "10.20.0.1", "{path}");
            assert!(
                !body.to_string().contains("hydra-wg-read"),
                "CLI wrapper path leaked on {path}"
            );
        }
    }

    #[test]
    fn wireguard_state_omits_invalid_interface_names() {
        let key = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA=";
        let too_long = "w".repeat(64);
        for bad in [
            "",
            "-wg0",
            ".wg0",
            "_wg0",
            "all",
            "interfaces",
            "wg0; id",
            &too_long,
        ] {
            let (_dir, shared, cfg) = test_hub(json!({
                "ip": "10.20.0.1",
                "network": {"provider": "wireguard", "interface": bad},
                "devices": {"local": {"node": key, "cpu": 2, "ram": 2, "disk": 4}}
            }));
            let body = body_json(
                handle(
                    &shared,
                    &cfg,
                    "local",
                    req("GET", "/api/overview", &[("x-hydra", "1")]),
                )
                .expect("overview"),
            );
            assert_eq!(body["networkProvider"], "wireguard");
            assert!(
                body.get("networkInterface").is_none(),
                "invalid interface {bad:?} should be omitted"
            );
        }
    }

    #[test]
    fn netbird_and_default_state_emit_expected_network_fields() {
        let key = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA=";
        let (_dir, shared, nb_cfg) = test_hub(json!({
            "ip": "100.70.0.1",
            "network": {
                "provider": "netbird",
                "cli": "/opt/netbird/private-cli",
                "managementUrl": "https://mgmt.example.com"
            },
            "devices": {"local": {"node": key, "cpu": 2, "ram": 2, "disk": 4}}
        }));
        let nb = body_json(
            handle(
                &shared,
                &nb_cfg,
                "local",
                req("GET", "/api/overview", &[("x-hydra", "1")]),
            )
            .expect("overview"),
        );
        assert_eq!(nb["networkProvider"], "netbird");
        assert_eq!(nb["hubKey"], key);
        assert!(nb.get("networkInterface").is_none());
        assert!(!nb.to_string().contains("private-cli"));

        let (_dir2, shared2, ts_cfg) = test_hub(json!({}));
        let ts = body_json(
            handle(
                &shared2,
                &ts_cfg,
                "pc",
                req("GET", "/api/overview", &[("x-hydra", "1")]),
            )
            .expect("overview"),
        );
        assert!(ts.get("networkProvider").is_none());
        assert!(ts.get("hubKey").is_none());
        assert!(ts.get("networkInterface").is_none());
    }
}
