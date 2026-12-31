use super::*;

/// The Dockerfile and the files its build may read, all from the job's revision.
pub(super) fn image(raw: &V) -> Result<V> {
    fields(raw, "image", &["dockerfile", "inputs"])?;
    let inputs = list(raw.get("inputs"), 32)?;
    for path in std::iter::once(&raw["dockerfile"]).chain(inputs) {
        let ok = path.as_str().is_some_and(|p| {
            p.len() <= 256
                && re!(r"^[A-Za-z0-9_.@+-]+(/[A-Za-z0-9_.@+-]+)*$").is_match(p)
                && !p.starts_with('-')
                && p.split('/')
                    .all(|part| !matches!(part, "." | ".." | ".git"))
        });
        ensure!(ok, "Image files must be paths inside the repository");
    }
    ensure!(!inputs.is_empty(), "Expected 1–32 image inputs");
    Ok(json!({"dockerfile":raw["dockerfile"],"inputs":inputs}))
}

pub(super) fn requirements(raw: Option<&V>, row: &Obj) -> Result<V> {
    let mut out = json!({});
    let Some(raw) = raw else { return Ok(out) };
    for (key, val) in fields(
        raw,
        "requires",
        &[
            "cpu",
            "memory",
            "disk",
            "arch",
            "xcode",
            "gpu",
            "gpu-memory",
            "pids",
            "shm",
        ],
    )? {
        let value = interpolate(val, row, false)?;
        let s = value.as_str();
        match key.as_str() {
            "arch" | "gpu" => {
                ensure!(
                    if key == "arch" {
                        crate::job::Arch::parse(s).is_some()
                    } else {
                        matches!(s, "cuda" | "metal")
                    },
                    "Invalid {key}"
                );
                out[key] = json!(s)
            }
            "xcode" => {
                ensure!(
                    re!(r"^(?:>=)?[0-9]{1,3}(?:\.[0-9]{1,3}){0,2}$").is_match(s),
                    "Invalid Xcode version"
                );
                out[key] = json!(s.trim_start_matches(">="))
            }
            // An exact limit rather than a minimum, so no >= prefix.
            "pids" => {
                let pids = s.parse::<u32>().unwrap_or(0);
                ensure!(
                    re!(r"^[1-9][0-9]{0,3}$").is_match(s)
                        && scheduler::worker::job_pids_ok(true, pids),
                    "Expected pids as a whole number from 1 to 2048"
                );
                out[key] = json!(pids)
            }
            k => {
                let pattern = if k == "cpu" {
                    re!(r"^(?:>=)?([1-9][0-9]{0,5})$")
                } else {
                    re!(r"^(?:>=)?([1-9][0-9]{0,5})(?:G|GiB)?$")
                };
                let n = pattern
                    .captures(s)
                    .ok_or_else(|| anyhow!("Expected a positive whole minimum for {k}"))?;
                let field = match k {
                    "memory" => "ram",
                    "gpu-memory" => "gpuMemory",
                    _ => k,
                };
                out[field] = json!(n[1].parse::<u32>()?);
            }
        }
    }
    Ok(out)
}

pub(super) fn overlaps(paths: &[String], p: &str) -> bool {
    paths.iter().any(|other| {
        other == p || other.starts_with(&format!("{p}/")) || p.starts_with(&format!("{other}/"))
    })
}

pub(super) fn mounts(raw: Option<&V>, mac: bool) -> Result<Vec<V>> {
    let volumes = list(raw, 8)?;
    let mut targets = vec![];
    for v in volumes {
        let m = re!(r"^[a-z][a-z0-9_-]{0,62}:((?:/[a-zA-Z0-9_-]+)+):(ro|rw)$")
            .captures(v.as_str().unwrap_or(""))
            .ok_or_else(|| anyhow!("Use name:/path:ro or name:/path:rw"))?;
        let target = &m[1];
        let mac_ok = re!(r"^/Volumes/[a-zA-Z0-9_-]+$").is_match(target);
        let linux_ok =
            !re!(r"^/(bin|dev|etc|lib[0-9]*|proc|root|run|sbin|sys|tmp|usr|var|work)(/|$)")
                .is_match(target);
        let overlaps_prior = overlaps(&targets, target);
        if !scheduler::services::mount_admit(scheduler::services::MountInput {
            count: targets.len() as u32,
            is_mac: mac,
            mac_volumes_ok: mac_ok,
            linux_safe_target: linux_ok,
            overlaps_prior,
            host_dir_valid: true,
            is_ro: true,
            in_writable: true,
        }) {
            ensure!(
                if mac { mac_ok } else { linux_ok },
                "Invalid guest mount point"
            );
            bail!("Overlapping mounts");
        }
        targets.push(target.to_owned());
    }
    Ok(volumes.to_vec())
}

fn model(options: &str, volumes: &[V]) -> Result<String> {
    let volume = volumes.first().and_then(V::as_str).unwrap_or("");
    ensure!(
        volumes.len() == 1 && volume.ends_with(":ro"),
        "llama requires a read-only named model volume"
    );
    let (name, mount) = volume.trim_end_matches(":ro").split_once(':').unwrap();
    let mut words = options.split_whitespace();
    let mut seen = HashSet::new();
    let mut model = "";
    let err = "Unsupported native llama options";
    while let Some(part) = words.next() {
        let pair = part.strip_prefix("--").ok_or_else(|| anyhow!(err))?;
        let (key, value) = if let Some(kv) = pair.split_once('=') {
            kv
        } else {
            (pair, words.next().ok_or_else(|| anyhow!(err))?)
        };
        ensure!(seen.insert(key), "{err}");
        let valid = match key {
            "model" => {
                model = value;
                true
            }
            "alias" => re!(r"^[a-zA-Z0-9_][a-zA-Z0-9._-]{0,63}$").is_match(value),
            "flash-attn" => matches!(value, "on" | "off" | "auto"),
            "cache-type-k" | "cache-type-v" => matches!(
                value,
                "f16" | "bf16" | "q8_0" | "q4_0" | "q4_1" | "q5_0" | "q5_1"
            ),
            _ => {
                let param = match key {
                    "ctx-size" => Some(scheduler::distributed::LlamaParam::CtxSize),
                    "parallel" => Some(scheduler::distributed::LlamaParam::Parallel),
                    "batch-size" => Some(scheduler::distributed::LlamaParam::BatchSize),
                    "ubatch-size" => Some(scheduler::distributed::LlamaParam::UbatchSize),
                    "ctx-checkpoints" => Some(scheduler::distributed::LlamaParam::CtxCheckpoints),
                    _ => None,
                };
                param.is_some_and(|p| {
                    re!(r"^[1-9][0-9]*$").is_match(value)
                        && value
                            .parse::<u32>()
                            .is_ok_and(|n| scheduler::distributed::llama_param_valid(p, n))
                })
            }
        };
        ensure!(valid, "{err}");
    }
    let rel = model
        .strip_prefix(&format!("{mount}/"))
        .ok_or_else(|| anyhow!(err))?;
    ensure!(
        rel.ends_with(".gguf")
            && !re!(r"-[0-9]{5}-of-[0-9]{5}\.gguf$").is_match(rel)
            && rel
                .split('/')
                .all(|s| re!(r"^[a-zA-Z0-9_][a-zA-Z0-9_.+-]{0,199}$").is_match(s)),
        "{err}"
    );
    Ok(format!("{name}:/{rel}"))
}

pub(super) fn containers(spec: Option<&V>, row: &Obj) -> Result<Obj> {
    let mut out = Obj::new();
    let Some(spec) = spec else { return Ok(out) };
    let items = fields(spec, "services", &[])?;
    ensure!(items.len() <= 8, "At most eight services per job");
    let mut bytes = 0;
    for (alias, s) in items {
        ensure!(
            alias != "localhost" && re!(r"^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$").is_match(alias),
            "Invalid service alias"
        );
        fields(
            s,
            "service",
            &["image", "env", "options", "requires", "volumes", "reuse"],
        )?;
        text(&s["image"], 512)?;
        let image = interpolate(&s["image"], row, false)?;
        ensure!(
            s.get("reuse").is_none_or(V::is_boolean),
            "Expected boolean reuse"
        );
        let reuse = s["reuse"].as_bool().unwrap_or(false);
        let volumes = mounts(s.get("volumes"), false)?;
        let requires = requirements(s.get("requires"), row)?;
        ensure!(
            requires.get("pids").is_none(),
            "pids applies to a job, not a service"
        );
        ensure!(
            requires.get("shm").is_none(),
            "shm applies to a job, not a service"
        );
        let item = if image.starts_with("native://") {
            ensure!(
                image == "native://llama" && s.get("env").is_none(),
                "Unregistered native service or unsupported env"
            );
            ensure!(
                requires.get("gpuMemory").is_some() && requires.get("xcode").is_none(),
                "Native inference requires gpu-memory"
            );
            let options = interpolate(&s["options"], row, false)?;
            text(&json!(options), 2048)?;
            let model = model(&options, &volumes)?;
            json!({"image":image,"volumes":volumes,"requires":requires,"options":options,"reuse":reuse,"model":model})
        } else {
            ensure!(
                ["xcode", "gpu", "gpuMemory"]
                    .iter()
                    .all(|k| requires.get(k).is_none()),
                "Docker services require a supported runtime"
            );
            ensure!(
                re!(r"^[a-z0-9][a-zA-Z0-9_.:/@-]{0,511}$").is_match(&image),
                "Invalid service image"
            );
            let env = env(s.get("env"), row)?;
            ensure!(
                env.values()
                    .all(|v| !v.as_str().unwrap().contains(['\r', '\n'])),
                "Service env must be single-line"
            );
            let opt = s
                .get("options")
                .map_or(Some(""), V::as_str)
                .ok_or_else(|| anyhow!("Invalid service options"))?;
            ensure!(
                opt.is_empty()
                    || re!(r"^--label(?:=| +)hydra\.reuse=(true|false)$").is_match(opt.trim()),
                "Only --label hydra.reuse=true or false is supported"
            );
            bytes += serde_json::to_vec(&env)?.len() + image.len();
            ensure!(bytes <= 8192, "Service configuration too large");
            ensure!(
                opt.is_empty() || s.get("reuse").is_none(),
                "Specify reuse only once"
            );
            let mut service =
                json!({"image":image,"env":env,"reuse":reuse||opt.trim().ends_with("=true")});
            if !volumes.is_empty() {
                service["volumes"] = V::Array(volumes)
            }
            if s.get("requires").is_some() {
                service["requires"] = requires
            }
            service
        };
        out.insert(alias.clone(), item);
    }
    Ok(out)
}
