// Only declared services join a job's private bridge. Reused services live
// on a separate home network until the last consumer releases its bridge.
use super::*;
use crate::accelerator::{attach_service, Relay};

pub(super) struct Definition {
    alias: String,
    name: String,
    home: String,
    image: String,
    env: Vec<String>,
    native: bool,
}
pub(super) fn bridge(j: &Value) -> String {
    format!("hydra-n-{}", s(&j["id"]))
}
pub(super) fn definitions(j: &Value) -> Result<Vec<Definition>> {
    let mut out = vec![];
    for (alias, service) in j["services"].as_object().into_iter().flatten() {
        ensure!(
            uuid(s(&j["id"]))
                && uuid(s(&j["workflow"]))
                && s(&j["volume"]).is_empty()
                && matches("^[a-z0-9][a-z0-9-]{0,62}$", alias)
                && alias != "localhost",
            "Invalid service scope"
        );
        let image = s(&service["image"]).to_owned();
        let native = image == "native://llama";
        ensure!(
            native || matches("^[a-z0-9][a-zA-Z0-9./:@_-]*$", &image),
            "Invalid service image"
        );
        let mut env = vec![];
        let mut values: Vec<_> = service["env"].as_object().into_iter().flatten().collect();
        values.sort_by_key(|(k, _)| *k);
        for (k, v) in values {
            ensure!(
                matches("^[a-zA-Z_][a-zA-Z_0-9]*$", k)
                    && v.is_string()
                    && !s(v).contains(['\r', '\n', '\0']),
                "Invalid service environment"
            );
            env.push(format!("{k}={}", s(v)));
        }
        let net = bridge(j);
        let (name, home) =
            match scheduler::services::service_network_mode(native, service["reuse"] == true) {
                scheduler::services::ServiceNetMode::NativeRelay => {
                    (format!("hydra-t-{}", digest(&json!([net, alias]))), net)
                }
                scheduler::services::ServiceNetMode::WorkflowHome => {
                    let key = json!([
                        j["workflow"],
                        Value::Null,
                        alias,
                        image,
                        env,
                        service["volumes"],
                        service["requires"]
                    ]);
                    let name = format!("hydra-s-{}", digest(&key));
                    let home = format!("hydra-home-{}", &name[8..]);
                    (name, home)
                }
                scheduler::services::ServiceNetMode::JobPrivate => {
                    let key = json!([
                        j["workflow"],
                        j["id"],
                        alias,
                        image,
                        env,
                        service["volumes"],
                        service["requires"]
                    ]);
                    (format!("hydra-s-{}", digest(&key)), net)
                }
            };
        out.push(Definition {
            alias: alias.clone(),
            name,
            home,
            image,
            env,
            native,
        });
    }
    Ok(out)
}
pub(super) fn platform(arch: &str) -> &'static str {
    match arch {
        "amd64" | "x64" | "x86_64" => "linux/amd64",
        "aarch64" | "arm64" => "linux/arm64",
        "armv7l" | "arm" => "linux/arm",
        _ => "unsupported",
    }
}
fn inspect(cfg: &Value, image: &str) -> Result<&'static str> {
    let p = docker(
        cfg,
        &[
            "image",
            "inspect",
            "--format",
            "{{.Os}}/{{.Architecture}}",
            image,
        ],
    )?;
    Ok(platform(p.strip_prefix("linux/").unwrap_or_default()))
}
pub(super) fn preflight(
    cfg: &Value,
    j: &Value,
    defs: &[Definition],
    built: Option<&str>,
    metrics: &mut Value,
) -> Result<Option<String>> {
    let expected = platform(s(&j["executionArch"]));
    let pinned = !s(&j["executionArch"]).is_empty();
    let supported = expected != "unsupported";
    if pinned {
        if matches!(
            scheduler::services::preflight_verdict(true, supported, true, false, false),
            scheduler::services::PreflightVerdict::HardError
        ) {
            bail!("Unsupported job platform");
        }
        let mut images = vec![IMAGE];
        if j["checkout"] == true && j["localOnly"] == true {
            let tool = built.or(source::repository(cfg, j)?["image"].as_str());
            if scheduler::services::use_repo_image(true, true, tool.is_some(), tool.is_some()) {
                images.push(tool.unwrap())
            }
        }
        for image in images {
            if matches!(
                scheduler::services::preflight_verdict(
                    true,
                    supported,
                    inspect(cfg, image)? == expected,
                    false,
                    false,
                ),
                scheduler::services::PreflightVerdict::Incompatible
            ) {
                return Ok(Some(format!("Runtime image changed, needs {expected}")));
            }
        }
    }
    for spec in defs.iter().filter(|x| !x.native) {
        let actual = match inspect(cfg, &spec.image) {
            Ok(p) => p,
            Err(_) => {
                let start = Instant::now();
                let mut cmd = docker_command(cfg);
                cmd.arg("pull");
                if pinned {
                    cmd.arg(format!("--platform={expected}"));
                }
                let out = command(cmd.arg(&spec.image), None, 300)?;
                metrics["downloadMs"] = json!(
                    metrics["downloadMs"].as_u64().unwrap_or_default()
                        + start.elapsed().as_millis() as u64
                );
                if !out.status.success() {
                    let text = String::from_utf8_lossy(&out.stderr).to_lowercase();
                    let manifest_mismatch = [
                        "no matching manifest",
                        "does not match the specified platform",
                        "no match for platform",
                    ]
                    .iter()
                    .any(|p| text.contains(p));
                    match scheduler::services::preflight_verdict(
                        pinned,
                        supported,
                        false,
                        true,
                        manifest_mismatch,
                    ) {
                        scheduler::services::PreflightVerdict::Incompatible => {
                            return Ok(Some(format!(
                                "{} image unsupported, needs {expected}",
                                spec.alias
                            )));
                        }
                        scheduler::services::PreflightVerdict::HardError => {
                            bail!("Service image unavailable")
                        }
                        scheduler::services::PreflightVerdict::Ok => {}
                    }
                }
                inspect(cfg, &spec.image)?
            }
        };
        match scheduler::services::preflight_verdict(
            pinned,
            supported,
            expected == actual,
            false,
            false,
        ) {
            scheduler::services::PreflightVerdict::Ok => {}
            scheduler::services::PreflightVerdict::Incompatible => {
                return Ok(Some(format!(
                    "{} image {actual}, needs {expected}",
                    spec.alias
                )));
            }
            scheduler::services::PreflightVerdict::HardError => {
                bail!("Unsupported job platform")
            }
        }
    }
    Ok(None)
}
fn ensure_network(ctx: &ContextData, net: &str) -> Result<()> {
    let present = docker(
        &ctx.cfg,
        &[
            "network",
            "ls",
            "--filter",
            &format!("label={}", ctx.label),
            "--filter",
            &format!("name=^{net}$"),
            "-q",
        ],
    )?;
    if present.is_empty() {
        docker(
            &ctx.cfg,
            &[
                "network",
                "create",
                "--label",
                &ctx.label,
                "--internal",
                "--opt",
                "com.docker.network.bridge.gateway_mode_ipv4=isolated",
                net,
            ],
        )?;
    }
    Ok(())
}
fn create(ctx: &ContextData, j: &Value, spec: &Definition) -> Result<()> {
    let cfg = &ctx.cfg;
    let spec_data = &j["services"][&spec.alias];
    let cpu = spec_data["requires"]["cpu"].as_u64().unwrap_or(1);
    let ram = spec_data["requires"]["ram"].as_u64().unwrap_or(1);
    let mut cmd = docker_command(cfg);
    cmd.args(["create", "--pull=never"]);
    if let Some(arch) = j["executionArch"].as_str() {
        cmd.arg(format!("--platform={}", platform(arch)));
    }
    cmd.args([
        "--name",
        &spec.name,
        "--label",
        &ctx.label,
        "--network",
        &spec.home,
        "--network-alias",
        &spec.alias,
    ])
    .args(source::docker_mounts(cfg, &spec_data["volumes"])?)
    .args([
        &format!("--cpus={cpu}"),
        &format!("--memory={ram}g"),
        &format!("--memory-swap={ram}g"),
        "--pids-limit=256",
        "--cap-drop=NET_RAW",
        "--security-opt=no-new-privileges",
        "--log-driver=json-file",
        "--log-opt=max-size=1m",
        "--log-opt=max-file=1",
    ]);
    let env = spec.env.join("\n") + "\n";
    let windows = cfg!(windows)
        && !s(&cfg["docker"]).to_lowercase().ends_with("wsl.exe")
        && s(&cfg["docker"]) != "wsl";
    let output = if windows {
        let path = tempfile::NamedTempFile::new_in(s(&cfg["root"]))?;
        fs::write(path.path(), env)?;
        command(
            cmd.arg("--env-file").arg(path.path()).arg(&spec.image),
            None,
            DOCKER_LIMIT,
        )?
    } else {
        command(
            cmd.args(["--env-file", "/dev/stdin", &spec.image]),
            Some(env.as_bytes()),
            DOCKER_LIMIT,
        )?
    };
    ensure!(output.status.success(), "Service creation failed");
    Ok(())
}
#[derive(Default)]
pub(super) struct Manager {
    relays: HashMap<String, (String, Relay)>,
}
impl Manager {
    fn ensure(
        &mut self,
        ctx: &ContextData,
        j: &Value,
        spec: &Definition,
        net: &str,
    ) -> Result<bool> {
        let cfg = &ctx.cfg;
        let name = &spec.name;
        let found = docker(
            cfg,
            &[
                "ps",
                "-a",
                "--filter",
                &format!("label={}", ctx.label),
                "--filter",
                &format!("name=^/{name}$"),
                "--format",
                "{{.State}}",
            ],
        )?;
        if spec.native {
            let endpoint = &j["endpoints"][&spec.alias];
            let token = s(&endpoint["token"]);
            if self
                .relays
                .get_mut(name)
                .is_some_and(|(key, relay)| key == token && relay.alive())
            {
                return Ok(true);
            }
            self.relays.remove(name);
            if !found.is_empty() {
                let _ = docker(cfg, &["rm", "-f", name]);
            }
            let relay = attach_service(cfg, net, &spec.alias, endpoint, &ctx.label)?;
            self.relays.insert(name.clone(), (token.into(), relay));
            return Ok(true);
        }
        if found.is_empty() {
            if spec.home != net {
                ensure_network(ctx, &spec.home)?;
            }
            create(ctx, j, spec)?;
        }
        if found.is_empty() || found == "created" {
            docker(cfg, &["start", name])?;
        }
        let info: Value = serde_json::from_str(&docker(
            cfg,
            &[
                "inspect",
                "-f",
                "[{{json .State}},{{json .NetworkSettings.Networks}}]",
                name,
            ],
        )?)?;
        let state = &info[0];
        let health = &state["Health"];
        let readiness = scheduler::services::container_readiness(
            state["Running"] == true,
            health.is_null() || health["Status"] == "healthy",
            health["Status"] == "unhealthy",
        );
        ensure!(
            !matches!(&readiness, scheduler::services::ServiceReadiness::Failed),
            "Service failed"
        );
        if info[1].get(net).is_none() {
            docker(
                cfg,
                &["network", "connect", "--alias", &spec.alias, net, name],
            )?;
        }
        Ok(matches!(
            &readiness,
            scheduler::services::ServiceReadiness::Ready
        ))
    }
    pub(super) fn sweep(&mut self, ctx: &ContextData, jobs: &[Value]) -> Result<()> {
        let cfg = &ctx.cfg;
        let mut wanted = HashSet::new();
        let mut networks = HashSet::new();
        for j in jobs.iter().filter(|j| j["runner"].is_string()) {
            wanted.insert(format!("hydra-j-{}", s(&j["id"])));
            networks.insert(bridge(j));
        }
        for j in jobs.iter().filter(|j| !s(&j["workflow"]).is_empty()) {
            wanted.insert(format!("hydra-j-{}", s(&j["id"])));
            for d in definitions(j)? {
                wanted.insert(d.name);
                networks.insert(d.home);
                networks.insert(bridge(j));
            }
        }
        self.relays.retain(|key, _| wanted.contains(key));
        let filter = format!("label={}", ctx.label);
        let existing = docker(
            cfg,
            &["ps", "-a", "--filter", &filter, "--format", "{{.Names}}"],
        )?;
        let existing: HashSet<_> = existing.lines().collect();
        for name in existing.iter().filter(|n| !wanted.contains(**n)) {
            docker(cfg, &["rm", "-f", "-v", name])?;
        }
        for net in docker(
            cfg,
            &[
                "network",
                "ls",
                "--filter",
                &filter,
                "--format",
                "{{.Name}}",
            ],
        )?
        .lines()
        {
            let net_wanted = networks.contains(net);
            if net_wanted {
                continue;
            }
            let attached: Value = serde_json::from_str(&docker(
                cfg,
                &["network", "inspect", "-f", "{{json .Containers}}", net],
            )?)?;
            for row in attached.as_object().into_iter().flat_map(|m| m.values()) {
                let name = s(&row["Name"]);
                if existing.contains(name)
                    && scheduler::services::sweep_net_disconnect(net_wanted, wanted.contains(name))
                {
                    docker(cfg, &["network", "disconnect", net, name])?;
                }
            }
            docker(cfg, &["network", "rm", net])?;
        }
        Ok(())
    }
}
pub(super) fn prepare(ctx: &ContextData, j: &Value, defs: &[Definition]) -> Result<String> {
    let net = bridge(j);
    ensure_network(ctx, &net)?;
    // Only the waits count, not the time Docker takes to answer.
    let mut waited = Duration::ZERO;
    loop {
        ensure!(ctx.active(j), "Cancelled");
        let mut ready = true;
        for spec in defs {
            ready &= ctx.network.lock().unwrap().ensure(ctx, j, spec, &net)?;
        }
        if ready {
            return Ok(net);
        }
        ensure!(
            waited < Duration::from_secs(180),
            "Service readiness timed out"
        );
        let pause = Duration::from_millis(750);
        thread::sleep(pause);
        waited += pause;
    }
}
