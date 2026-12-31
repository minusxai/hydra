// Compile the supported Actions subset into an ordered DAG. No workflow-supplied
// executable, arbitrary Docker arguments or general-purpose expression engine.
use anyhow::{anyhow, bail, ensure, Result};
use serde_json::{json, Map, Value as V};
use std::collections::{HashMap, HashSet};

type Obj = Map<String, V>;

macro_rules! re {
    ($regex:literal) => {{
        static RE: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new($regex).unwrap());
        &*RE
    }};
}
mod cache;
mod services;
#[cfg(test)]
mod tests;
mod yaml;

fn len(s: &str) -> usize {
    s.encode_utf16().count()
}
fn text(v: &V, max: usize) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0') && len(s) <= max)
        .ok_or_else(|| anyhow!("Expected nonempty text up to {max} characters"))
}
fn fields<'a>(v: &'a V, path: &str, allowed: &[&str]) -> Result<&'a Obj> {
    let obj = v
        .as_object()
        .ok_or_else(|| anyhow!("{path} must be a mapping"))?;
    for name in obj.keys() {
        ensure!(
            !matches!(
                name.as_str(),
                "__proto__"
                    | "constructor"
                    | "toString"
                    | "toLocaleString"
                    | "valueOf"
                    | "hasOwnProperty"
                    | "isPrototypeOf"
                    | "propertyIsEnumerable"
                    | "__defineGetter__"
                    | "__defineSetter__"
                    | "__lookupGetter__"
                    | "__lookupSetter__"
            ),
            "Reserved key in {path}"
        );
        ensure!(
            allowed.is_empty() || allowed.contains(&name.as_str()),
            "Unsupported {path} field: {}",
            name.chars().take(64).collect::<String>()
        );
    }
    Ok(obj)
}
fn identifier(s: &str) -> bool {
    re!(r"^[a-zA-Z_][a-zA-Z0-9_-]{0,63}$").is_match(s)
}
fn scalar(v: &V) -> Result<String> {
    match v {
        V::Bool(b) => Ok(b.to_string()),
        V::Number(n) => {
            let x = n.as_f64().unwrap();
            Ok(if x == 0.0 {
                "0".into()
            } else if (1e-6..1e21).contains(&x.abs()) {
                x.to_string()
            } else {
                let s = format!("{x:e}");
                if x.abs() >= 1e21 {
                    s.replace('e', "e+")
                } else {
                    s
                }
            })
        }
        V::String(s) if !s.contains('\0') => Ok(s.clone()),
        _ => bail!("Expected a scalar value"),
    }
}
fn list(v: Option<&V>, max: usize) -> Result<&[V]> {
    match v {
        None => Ok(&[]),
        Some(V::Array(items)) if items.len() <= max => Ok(items),
        _ => bail!("Expected a list of up to {max} entries"),
    }
}
fn expand(strategy: Option<&V>) -> Result<Vec<Obj>> {
    let Some(spec) = strategy else {
        return Ok(vec![Obj::new()]);
    };
    fields(spec, "strategy", &["matrix", "fail-fast"])?;
    let fail_fast = !spec.get("fail-fast").is_none_or(|v| v == false);
    ensure!(
        !fail_fast,
        "Use fail-fast: false. Independent jobs finish in Hydra."
    );
    let matrix = fields(&spec["matrix"], "matrix", &[])?;
    let axes: Vec<_> = matrix
        .keys()
        .map(String::as_str)
        .filter(|&k| k != "include" && k != "exclude")
        .collect();
    ensure!(axes.len() <= 16, "At most 16 matrix axes");
    let mut rows = if axes.is_empty() {
        vec![]
    } else {
        vec![Obj::new()]
    };
    for &axis in &axes {
        let values = list(matrix.get(axis), 64)?;
        ensure!(
            identifier(axis) && !values.is_empty() && values.iter().all(|v| scalar(v).is_ok()),
            "Invalid matrix axis"
        );
        ensure!(
            scheduler::distributed::matrix_product_step(rows.len() as u32, values.len() as u32) > 0,
            "Matrix exceeds 64 jobs"
        );
        let mut next = Vec::new();
        for row in rows {
            for value in values {
                let mut cell = row.clone();
                cell.insert(axis.into(), value.clone());
                next.push(cell);
            }
        }
        rows = next;
    }
    let mut added = Vec::new();
    for kind in ["exclude", "include"] {
        for patch in list(matrix.get(kind), 64)? {
            let patch = fields(patch, "matrix entry", &[])?;
            ensure!(
                (1..=16).contains(&patch.len())
                    && patch
                        .iter()
                        .all(|(k, v)| identifier(k) && scalar(v).is_ok()),
                "Invalid matrix entry"
            );
            if kind == "exclude" {
                ensure!(
                    patch.keys().all(|k| axes.contains(&k.as_str())),
                    "Unknown matrix exclusion axis"
                );
                rows.retain(|row| !patch.iter().all(|(k, v)| row.get(k) == Some(v)));
            } else {
                let mut matched = false;
                for row in &mut rows {
                    if axes
                        .iter()
                        .all(|&k| !patch.contains_key(k) || row[k] == patch[k])
                    {
                        row.extend(patch.clone());
                        matched = true;
                    }
                }
                if !matched {
                    added.push(patch.clone())
                }
            }
        }
    }
    rows.extend(added);
    ensure!(
        scheduler::distributed::matrix_admit_limits(
            fail_fast,
            axes.len() as u32,
            rows.len() as u32,
        ),
        "Expected 1–64 matrix jobs"
    );
    Ok(rows)
}
fn interpolate(v: &V, row: &Obj, shell: bool) -> Result<String> {
    let s = scalar(v)?;
    let mut result = String::new();
    let mut pos = 0;
    for c in re!(r"\$\{\{\s*matrix\.([a-zA-Z0-9_-]+)\s*\}\}").captures_iter(&s) {
        result.push_str(&s[pos..c.get(0).unwrap().start()]);
        let key = &c[1];
        let val = scalar(
            row.get(key)
                .ok_or_else(|| anyhow!("Unknown matrix value: {key}"))?,
        )?;
        ensure!(
            len(&val) <= 128 && (!shell || re!(r"^[a-zA-Z0-9_./:@+-]+$").is_match(&val)),
            "Use env for complex matrix values in a command"
        );
        result.push_str(&val);
        pos = c.get(0).unwrap().end();
    }
    result.push_str(&s[pos..]);
    ensure!(
        !result.contains("${{"),
        "Only matrix.<key> expressions are supported"
    );
    Ok(result)
}
fn env(obj: Option<&V>, row: &Obj) -> Result<Obj> {
    let mut out = Obj::new();
    if let Some(v) = obj {
        let fields = fields(v, "env", &[])?;
        ensure!(fields.len() <= 64, "Too many environment variables");
        for (k, v) in fields {
            ensure!(
                re!(r"^[A-Za-z_][A-Za-z0-9_]*$").is_match(k),
                "Invalid env key"
            );
            out.insert(k.clone(), V::String(interpolate(v, row, false)?));
        }
    }
    Ok(out)
}
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub(crate) fn parse_push_policy(spec: &V, yaml_keys: bool) -> Result<(bool, u64)> {
    let cancel_key = if yaml_keys {
        "cancel-in-progress"
    } else {
        "cancelInProgress"
    };
    let path = if yaml_keys { "on.push" } else { "pushPolicy" };
    let obj = fields(spec, path, &[cancel_key, "cooldown"])?;
    let cancel_in_progress = match obj.get(cancel_key) {
        None => true,
        Some(V::Bool(b)) => *b,
        Some(_) => bail!("Expected boolean {cancel_key}"),
    };
    let cooldown_s = match obj.get("cooldown") {
        None => 0u32,
        Some(V::Number(n)) if n.as_u64() == Some(0) || n.as_f64() == Some(0.0) => 0u32,
        Some(V::String(s)) if s == "0" => 0u32,
        Some(V::String(s)) => {
            let m = re!(r"^([1-9][0-9]{0,5})([smh])$")
                .captures(s)
                .ok_or_else(|| {
                    anyhow!("Expected cooldown as 0 or a positive duration in s, m, or h up to 24h")
                })?;
            let amount: u32 = m[1].parse()?;
            let mult: u32 = match &m[2] {
                "s" => 1,
                "m" => 60,
                "h" => 3600,
                _ => unreachable!(),
            };
            amount
                .checked_mul(mult)
                .ok_or_else(|| anyhow!("Cooldown cannot exceed 24h"))?
        }
        Some(_) => {
            bail!("Expected cooldown as 0 or a positive duration in s, m, or h up to 24h")
        }
    };
    if !scheduler::github::push_policy_valid(cancel_in_progress, cooldown_s) {
        if cooldown_s > 86_400 {
            bail!("Cooldown cannot exceed 24h");
        }
        bail!("Cooldown requires {cancel_key}: false");
    }
    Ok((cancel_in_progress, u64::from(cooldown_s) * 1000))
}

struct TriggerInfo {
    schedule: Option<u32>,
    push_policy: Option<(bool, u64)>,
}

fn trigger(on: Option<&V>, event: Option<&str>) -> Result<TriggerInfo> {
    if event == Some("schedule") {
        let err = "Expected one daily schedule with a UTC minute and hour";
        let spec = on
            .and_then(V::as_object)
            .filter(|x| x.len() == 1)
            .ok_or_else(|| anyhow!(err))?;
        ensure!(
            scheduler::distributed::trigger_admit(scheduler::distributed::TriggerAdmitInput {
                event: scheduler::distributed::EventKind::Schedule,
                has_on: on.is_some(),
                all_triggers_valid: spec.len() == 1,
                contains_event: spec.contains_key("schedule"),
                only_dispatch: false,
                has_filters: false,
            }),
            "{err}"
        );
        let items = list(spec.get("schedule"), 1)?;
        let entry = items
            .first()
            .and_then(V::as_object)
            .filter(|x| x.len() == 1)
            .ok_or_else(|| anyhow!(err))?;
        let cron = entry.get("cron").and_then(V::as_str).unwrap_or("");
        let m = re!(r"^([0-5]?[0-9]) +([01]?[0-9]|2[0-3]) +\* +\* +\*$")
            .captures(cron)
            .ok_or_else(|| anyhow!(err))?;
        let minute =
            scheduler::distributed::cron_utc_minute(m[1].parse::<u32>()?, m[2].parse::<u32>()?);
        ensure!(minute < 1440, "{err}");
        return Ok(TriggerInfo {
            schedule: Some(minute),
            push_policy: None,
        });
    }
    let valid = ["pull_request", "push", "workflow_dispatch"];
    let kind = match event {
        None => scheduler::distributed::EventKind::Manual,
        Some("push") => scheduler::distributed::EventKind::Push,
        Some("pull_request") => scheduler::distributed::EventKind::PullRequest,
        Some("workflow_dispatch") => scheduler::distributed::EventKind::WorkflowDispatch,
        Some(_) => bail!("Invalid repository event"),
    };
    let mut push_policy = None;
    let (names, has_filters): (Vec<&str>, bool) = match on {
        None => (vec![], false),
        Some(V::String(s)) => (vec![s], false),
        Some(V::Array(a)) => (a.iter().map(|e| e.as_str().unwrap_or("")).collect(), false),
        Some(V::Object(o)) => {
            let mut filters = false;
            for (k, v) in o {
                if v.is_null() {
                    continue;
                }
                if k == "push" {
                    push_policy = Some(parse_push_policy(v, true)?);
                } else {
                    filters = true;
                }
            }
            (o.keys().map(String::as_str).collect(), filters)
        }
        _ => (vec![], true),
    };
    let all_valid = !names.is_empty() && names.iter().all(|n| valid.contains(n));
    let contains_event = event.is_some_and(|e| names.contains(&e));
    let only_dispatch = names == ["workflow_dispatch"];
    ensure!(
        scheduler::distributed::trigger_admit(scheduler::distributed::TriggerAdmitInput {
            event: kind,
            has_on: on.is_some(),
            all_triggers_valid: all_valid,
            contains_event,
            only_dispatch,
            has_filters,
        }),
        if event.is_some() {
            "Workflow trigger does not cover this repository event or has unsupported filters"
        } else {
            "Only manual workflow_dispatch is supported"
        }
    );
    Ok(TriggerInfo {
        schedule: None,
        push_policy,
    })
}

/// A lane of the repository's guest. The device's own configuration names the
/// lanes it runs, and the script behind them, so a workflow only picks one.
fn lane(id: &str, job: &V, global: &Obj, event: Option<&str>) -> Result<V> {
    fields(
        job,
        &format!("lane job {id}"),
        &[
            "name",
            "lane",
            "needs",
            "env",
            "if",
            "timeout-minutes",
            "sources",
        ],
    )?;
    ensure!(event.is_some(), "A lane needs a connected repository");
    let lane = job["lane"].as_str().unwrap_or("");
    ensure!(
        re!(r"^[a-z][a-z0-9_-]{0,63}$").is_match(lane),
        "Expected a lane name of lowercase letters, digits, - and _"
    );
    let none = Obj::new();
    let mut variables = global.clone();
    let own = env(job.get("env"), &none)?;
    ensure!(
        own.keys()
            .all(|k| matches!(k.as_str(), "HYDRA_CPU" | "HYDRA_RAM" | "HYDRA_DEVICE")),
        "A lane's env sets only HYDRA_CPU, HYDRA_RAM and HYDRA_DEVICE"
    );
    variables.extend(own);
    let (cpu, ram) = (
        budget(&variables, "HYDRA_CPU")?,
        budget(&variables, "HYDRA_RAM")?,
    );
    let name = job.get("name").map_or(Ok(id), |v| text(v, 128))?;
    let mut out = json!({"key":id,"name":name,"lane":lane,"command":format!("Repository check · {lane}"),
        "localOnly":true,"checkout":true,"requires":{},"services":{},"cpu":cpu,"ram":ram});
    if let Some(device) = variables.get("HYDRA_DEVICE") {
        out["device"] = device.clone()
    }
    if let Some(limit) = job.get("timeout-minutes") {
        out["timeoutMinutes"] = json!(minutes(&interpolate(limit, &none, false)?)?)
    }
    if let Some(raw) = job.get("sources") {
        out["sources"] = sources(raw)?;
    }
    Ok(out)
}
/// Other repositories that a lane finds in directories of its own, each at a
/// commit the workflow pins or at the checkout's submodule in that directory.
fn sources(raw: &V) -> Result<V> {
    let all = raw
        .as_object()
        .ok_or_else(|| anyhow!("sources must be a mapping"))?;
    ensure!((1..=4).contains(&all.len()), "Expected 1 to 4 sources");
    for (dir, source) in all {
        let source = fields(
            source,
            &format!("source {dir}"),
            &["repository", "revision"],
        )?;
        let is = |key: &str, pattern: &regex::Regex| {
            source
                .get(key)
                .and_then(V::as_str)
                .is_some_and(|v| pattern.is_match(v))
        };
        ensure!(
            re!(r"^[a-z][a-z0-9_-]{0,31}$").is_match(dir)
                && is("repository", re!(r"^[a-zA-Z0-9_-]+/[a-zA-Z0-9_-][a-zA-Z0-9_.-]*$"))
                && is("revision", re!(r"^([a-f0-9]{40}|submodule)$")),
            "Expected source {dir} as DIRECTORY: {{repository: OWNER/NAME, revision: 40 hex digits or submodule}}"
        );
    }
    Ok(raw.clone())
}
fn budget(variables: &Obj, key: &str) -> Result<u32> {
    let s = variables.get(key).and_then(V::as_str).unwrap_or("1");
    ensure!(
        re!(r"^[1-9][0-9]{0,5}$").is_match(s),
        "CPU and RAM must be positive whole numbers"
    );
    Ok(s.parse()?)
}
fn minutes(s: &str) -> Result<u32> {
    let minutes = s.parse::<u32>().unwrap_or(0);
    ensure!(
        minutes > 0 && scheduler::timeout_minutes(minutes) == minutes,
        "Expected timeout-minutes as a whole number from 1 to 1440"
    );
    Ok(minutes)
}

fn compile(
    id: &str,
    job: &V,
    global: &Obj,
    row: &Obj,
    index: usize,
    size: usize,
    event: Option<&str>,
) -> Result<V> {
    let local = job["runs-on"].is_array();
    let target = match job.get("runs-on") {
        None => "ubuntu-latest".into(),
        Some(V::Array(a))
            if a.len() == 2 && a.contains(&json!("self-hosted")) && a.contains(&json!("hydra")) =>
        {
            "ubuntu-latest".into()
        }
        Some(v) => interpolate(v, row, false)?,
    };
    let mac = target == "macos-latest";
    ensure!(
        mac || target == "ubuntu-latest",
        "Use runs-on: ubuntu-latest or [self-hosted, hydra]"
    );
    let os = if mac { "macos" } else { "linux" };
    let volumes = services::mounts(job.get("volumes"), mac)?;
    let mut requires = services::requirements(job.get("requires"), row)?;
    ensure!(
        mac || requires.get("xcode").is_none(),
        "Xcode requires macos-latest"
    );
    ensure!(
        !mac || requires.get("pids").is_none(),
        "pids requires a Linux job"
    );
    ensure!(
        !mac || requires.get("shm").is_none(),
        "shm requires a Linux job"
    );
    ensure!(
        !mac || job.get("services").is_none(),
        "Services require a Linux consumer"
    );
    if requires.get("gpu").is_some() || requires.get("gpuMemory").is_some() {
        ensure!(
            !mac && requires["gpu"] != "metal" && requires.get("gpuMemory").is_some(),
            "Use a native service for Metal, or request gpu-memory for CUDA"
        );
        requires["gpu"] = json!("cuda")
    }
    let mut variables = global.clone();
    variables.extend(env(job.get("env"), row)?);
    let budget = |key: &str, field: &str| -> Result<u32> {
        let asked = budget(&variables, key)?;
        Ok(requires[field]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(asked))
    };
    let (cpu, ram) = scheduler::distributed::compile_budget_floor(
        mac,
        budget("HYDRA_CPU", "cpu")?,
        budget("HYDRA_RAM", "ram")?,
    );
    ensure!(
        requires["shm"].as_u64().unwrap_or(0) <= u64::from(ram),
        "shm is part of the job's memory and cannot exceed it"
    );
    let device = variables.get("HYDRA_DEVICE").and_then(V::as_str);
    ensure!(
        device.is_none_or(|s| re!(r"^[a-zA-Z0-9_.-]{1,64}$").is_match(s)),
        "Invalid device"
    );
    let arch = variables.get("HYDRA_ARCH").and_then(V::as_str);
    ensure!(
        arch.is_none_or(|s| crate::job::Arch::parse(s).is_some()),
        "Invalid architecture"
    );
    let key = if size > 1 {
        format!("{id}[{}]", index + 1)
    } else {
        id.to_owned()
    };
    let name = match job.get("name") {
        Some(v) => interpolate(v, row, false)?,
        None => key.clone(),
    };
    text(&json!(name), 128)?;
    let steps = list(job.get("steps"), 64)?;
    ensure!(!steps.is_empty(), "Expected 1–64 run steps");
    let mut command = "set -e".to_owned();
    let mut started = false;
    let mut caches = vec![];
    let mut checkout = false;
    if matches!(
        steps[0]["uses"].as_str(),
        Some("actions/checkout@v4" | "actions/checkout@v5" | "actions/checkout@v6")
    ) {
        ensure!(event.is_some(), "Unsupported step field: uses");
        fields(&steps[0], "checkout", &["uses", "name"])?;
        checkout = true;
    }
    for step in &steps[usize::from(checkout)..] {
        if let Some(name) = step.get("name") {
            text(&json!(interpolate(name, row, false)?), 128)?;
        }
        if matches!(
            step["uses"].as_str(),
            Some("actions/cache@v4" | "actions/cache@v5")
        ) {
            ensure!(
                !mac && !started,
                "Put cache steps before run steps on Linux"
            );
            cache::add(step, row, checkout, event, &mut caches)?;
            continue;
        }
        started = true;
        fields(step, "step", &["name", "run", "env", "shell", "if"])?;
        ensure!(
            step.get("shell").is_none_or(|s| s == "sh"),
            "Only sh steps are supported"
        );
        text(&step["run"], 8192)?;
        let mut step_env = variables.clone();
        step_env.extend(env(step.get("env"), row)?);
        command.push('\n');
        if let Some(condition) = step.get("if") {
            command.push_str(&cache::guard(condition, &caches)?)
        }
        if !step_env.is_empty() {
            command.push_str("env ");
            for (k, v) in step_env {
                command.push_str(&quote(&format!("{k}={}", v.as_str().unwrap())));
                command.push(' ');
            }
        }
        command.push_str("/bin/sh -ec ");
        command.push_str(&quote(&interpolate(&step["run"], row, true)?));
        if step.get("if").is_some() {
            command.push_str("; fi")
        }
        ensure!(
            len(&command) <= 8192,
            "Compiled job exceeds 8192 characters"
        );
    }
    ensure!(
        caches.is_empty() || started,
        "A cache step needs a following run step"
    );
    let requested = requires["arch"].as_str();
    ensure!(
        requested.is_none() || arch.is_none() || arch == requested,
        "Conflicting architecture"
    );
    let services = services::containers(job.get("services"), row)?;
    let mut out = json!({"key":key,"name":name,"command":command,"os":os,"requires":requires,"volumes":volumes,"localOnly":local,"checkout":checkout,"cpu":cpu,"ram":ram,"services":services});
    if let Some(limit) = job.get("timeout-minutes") {
        out["timeoutMinutes"] = json!(minutes(&interpolate(limit, row, false)?)?)
    }
    if let Some(secrets) = job.get("secrets") {
        let names = list(Some(secrets), 16)?;
        let mut seen = HashSet::new();
        ensure!(
            !names.is_empty()
                && names.iter().all(|v| v.as_str().is_some_and(|s| re!(
                    r"^[A-Z_][A-Z0-9_]{0,63}$"
                )
                .is_match(s)
                    && seen.insert(s))),
            "Expected 1–16 unique uppercase secret names"
        );
        ensure!(
            job.get("strategy").is_none()
                && scheduler::services::secret_job_admit(scheduler::services::SecretJobInput {
                    has_repo_grant: true,
                    has_job_grant: true,
                    checkout,
                    local_only: local,
                    is_linux: !mac,
                    has_volume: false,
                    pr_number: 0,
                    has_merge: false,
                    allowed_event: matches!(event, Some("push" | "schedule")),
                    no_caches: caches.is_empty(),
                    no_volumes: volumes.is_empty(),
                    no_services: services.is_empty(),
                    key_count: names.len() as u32,
                    all_keys_granted: true,
                }),
            "Secrets require an isolated local main checkout"
        );
        out["secrets"] = secrets.clone()
    }
    if !caches.is_empty() {
        out["caches"] = V::Array(caches)
    }
    if let Some(d) = device {
        out["device"] = json!(d)
    }
    if let Some(a) = requested.or(arch) {
        out["arch"] = json!(a)
    }
    Ok(out)
}

/// The repository event a job is limited to.
fn condition(v: &V) -> Result<&'static str> {
    let raw = v.as_str().unwrap_or("").trim();
    let expr = raw
        .strip_prefix("${{")
        .and_then(|s| s.strip_suffix("}}"))
        .unwrap_or(raw);
    re!(r"^\s*github\.event_name\s*==\s*'(push|pull_request)'\s*$")
        .captures(expr)
        .map(|m| {
            if &m[1] == "push" {
                "push"
            } else {
                "pull_request"
            }
        })
        .ok_or_else(|| {
            anyhow!("A job supports only if: github.event_name == 'push' or 'pull_request'")
        })
}

struct Group<'a> {
    deps: Vec<&'a str>,
    cells: Vec<V>,
    skipped: bool,
}

/// A skipped job counts as passed, so whatever needs it waits for its needs instead.
fn needs(id: &str, groups: &HashMap<&str, Group>) -> Vec<V> {
    let (mut keys, mut seen) = (vec![], HashSet::new());
    let mut pending: Vec<_> = groups[id].deps.iter().rev().copied().collect();
    while let Some(dep) = pending.pop() {
        if !seen.insert(dep) {
            continue;
        }
        let group = &groups[dep];
        if group.skipped {
            pending.extend(group.deps.iter().rev())
        } else {
            keys.extend(group.cells.iter().map(|c| c["key"].clone()))
        }
    }
    keys
}

fn visit<'a>(
    id: &'a str,
    groups: &HashMap<&'a str, Group<'a>>,
    state: &mut HashMap<&'a str, bool>,
) -> Result<()> {
    if let Some(done) = state.get(id) {
        ensure!(*done, "Dependency cycle at {id}");
        return Ok(());
    }
    state.insert(id, false);
    for dep in &groups[id].deps {
        visit(dep, groups, state)?
    }
    state.insert(id, true);
    Ok(())
}

pub fn parse(source: &str, options: &V) -> Result<V> {
    ensure!(
        source.len() <= 65536,
        "Expected a YAML workflow up to 64 KiB"
    );
    let spec = yaml::decode(source)?;
    fields(&spec, "workflow", &["name", "on", "env", "image", "jobs"])?;
    let name = spec
        .get("name")
        .map(|v| text(v, 128))
        .transpose()?
        .unwrap_or("Workflow");
    ensure!(!name.contains("${{"), "Invalid workflow name");
    let event = options
        .get("event")
        .map(|v| {
            v.as_str()
                .ok_or_else(|| anyhow!("Invalid repository event"))
        })
        .transpose()?;
    let trigger_info = trigger(spec.get("on"), event)?;
    let jobs = fields(&spec["jobs"], "jobs", &[])?;
    ensure!((1..=64).contains(&jobs.len()), "Expected 1–64 jobs");
    let global = env(spec.get("env"), &Obj::new())?;
    let image = spec.get("image").map(services::image).transpose()?;
    let mut image_used = false;
    let mut groups = HashMap::new();
    let mut total = 0;
    for (id, job) in jobs {
        ensure!(identifier(id), "Invalid job identifier");
        fields(
            job,
            &format!("job {id}"),
            &[
                "name",
                "runs-on",
                "needs",
                "env",
                "strategy",
                "steps",
                "services",
                "requires",
                "volumes",
                "secrets",
                "if",
                "timeout-minutes",
                "lane",
                "sources",
            ],
        )?;
        let values = match job.get("needs") {
            None => &[][..],
            Some(V::Array(a)) => a.as_slice(),
            Some(v) => std::slice::from_ref(v),
        };
        let mut deps = vec![];
        for dep in values {
            let k = dep.as_str().unwrap_or("");
            ensure!(
                jobs.contains_key(k) && !deps.contains(&k),
                "Invalid needs for {id}"
            );
            deps.push(k)
        }
        let only = job.get("if").map(condition).transpose()?;
        let rows = expand(job.get("strategy"))?;
        total += rows.len();
        ensure!(total <= 64, "Workflow exceeds 64 expanded jobs");
        let mut cells = rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                if job.get("lane").is_some() {
                    return lane(id, job, &global, only.or(event));
                }
                compile(id, job, &global, row, i, rows.len(), only.or(event))
            })
            .collect::<Result<Vec<_>>>()?;
        if let Some(image) = &image {
            for cell in cells
                .iter_mut()
                .filter(|j| j["os"] == "linux" && j["checkout"] == true && j["localOnly"] == true)
            {
                cell["image"] = image.clone();
                image_used = true
            }
        }
        let skipped = only.is_some() && only != event;
        groups.insert(
            id.as_str(),
            Group {
                deps,
                cells,
                skipped,
            },
        );
    }
    let mut state = HashMap::new();
    let mut compiled = Vec::with_capacity(total);
    for id in jobs.keys().map(String::as_str) {
        visit(id, &groups, &mut state)?;
        let needs = needs(id, &groups);
        for cell in &mut groups.get_mut(id).unwrap().cells {
            cell["needs"] = V::Array(needs.clone());
        }
    }
    for id in jobs.keys() {
        let group = groups.remove(id.as_str()).unwrap();
        if !group.skipped {
            compiled.extend(group.cells)
        }
    }
    ensure!(!compiled.is_empty(), "No job runs for this event");
    ensure!(
        image.is_none() || image_used,
        "image needs a Linux job with a checkout and runs-on: [self-hosted, hydra]"
    );
    let mut result = json!({"name":name,"jobs":compiled});
    if let Some(minute) = trigger_info.schedule {
        result["schedule"] = json!(minute)
    }
    if let Some((cancel_in_progress, cooldown_ms)) = trigger_info.push_policy {
        if !cancel_in_progress || cooldown_ms > 0 {
            result["pushPolicy"] = json!({
                "cancelInProgress": cancel_in_progress,
                "cooldownMs": cooldown_ms,
            });
        }
    }
    Ok(result)
}
