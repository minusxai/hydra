// Each miss publishes a new immutable snapshot after success. Private job
// copies are the only writable mounts. The JSON index is shared with v0.3.
use super::*;
use crate::cache_scope;
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    path::{Path, PathBuf},
};

const BUDGET: u64 = 5 * 1024 * 1024 * 1024;
#[derive(Serialize, Deserialize, Default)]
struct Index {
    entries: Vec<Entry>,
    hits: u64,
    misses: u64,
    evictions: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    ack: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: String,
    scope: String,
    key: String,
    #[serde(default)]
    template: String,
    paths: Vec<String>,
    bytes: u64,
    hits: u64,
    created: i64,
    last_used: i64,
    users: Vec<String>,
}
struct Spec {
    key: String,
    template: String,
    paths: Vec<String>,
    prefixes: Vec<String>,
}
pub(super) struct Restore {
    work: String,
    specs: Vec<Spec>,
    pub results: Vec<Value>,
}
impl Restore {
    pub fn mount(&self) -> Vec<String> {
        let mut mount = strings(&["-v", &format!("{}:/work:nocopy", self.work)]);
        for (i, result) in self.results.iter().enumerate() {
            let value = match s(&result["hit"]) {
                "exact" => "true",
                "partial" => "false",
                _ => "",
            };
            mount.extend(["-e".into(), format!("HYDRA_CACHE_HIT_{i}={value}")]);
        }
        mount
    }
}
fn validate(path: &str) -> bool {
    path.len() <= 240
        && path.split('/').all(|x| {
            !matches!(x, "" | "." | ".." | ".git")
                && x.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        })
}
fn name(id: &str) -> String {
    format!("hydra-cache-{id}")
}

// The temporary helper runs in the pinned Linux image. Pass only validated
// path components as arguments and drop privileges before touching job data.
const COPY: &str = r#"
action=$1 limit=$2
shift 2
checked() {
    local file=$1 current=$2 part
    while true; do
        part=${file%%/*}
        current=$current/$part
        [[ ! -L "$current" ]] || exit 1
        [[ "$file" == */* ]] || break
        file=${file#*/}
    done
}
from=/work to=/snapshot
if [[ $action == restore ]]; then from=/snapshot to=/work; fi
cd "$from"
items=()
for path in "$@"; do
    checked "$path" "$from"
    if [[ $action == hash ]]; then
        if [[ -f "$path" ]]; then sha256sum -- "$path"; else echo missing; fi
    elif [[ -e "$path" ]]; then
        checked "$path" "$to"
        items+=("$path")
    fi
done
if [[ $action == hash ]]; then exit 0; fi
if (( ${#items[@]} == 0 )); then echo 0; exit 0; fi
total=$(du -sbc -- "${items[@]}")
bytes=${total##*$'\n'}
bytes=${bytes%%$'\t'*}
# A copied folder can take more room than its original, so only a save has a limit.
if [[ $action == save ]] && (( bytes > limit )); then echo 0; exit 0; fi
cp -a --reflink=auto --parents -- "${items[@]}" "$to"
echo "$((bytes > 0 ? bytes : 1))"
"#;
fn helper(
    cfg: &Value,
    action: &str,
    work: &str,
    snapshot: Option<&str>,
    paths: &[String],
    limit: u64,
) -> Result<String> {
    let mut cmd = docker_command(cfg);
    cmd.args([
        "run",
        "--rm",
        "--init",
        "--pull=never",
        "--network=none",
        "--read-only",
        "--security-opt=no-new-privileges",
        "--cpus=1",
        // Written files count as memory until they reach the disk. With 256 MB
        // the kernel killed copies of a gigabyte on a slow disk.
        "--memory=1g",
        "--pids-limit=64",
        "--cap-drop=ALL",
        "--cap-add=CHOWN",
        "--cap-add=SETUID",
        "--cap-add=SETGID",
        "-v",
        &format!(
            "{work}:/work:{}nocopy",
            if matches!(action, "hash" | "save") {
                "ro,"
            } else {
                ""
            }
        ),
    ]);
    if let Some(id) = snapshot {
        cmd.args([
            "-v",
            &format!(
                "{}:/snapshot:{}nocopy",
                name(id),
                if action == "restore" { "ro," } else { "" }
            ),
        ]);
    }
    let init=match action{
        "init"=>"chown 1000:1000 /work",
        "save"=>"chown 1000:1000 /snapshot && exec setpriv --reuid=1000 --regid=1000 --clear-groups bash -ec \"$@\"",
        _=>"exec setpriv --reuid=1000 --regid=1000 --clear-groups bash -ec \"$@\"",
    };
    let output = command(
        cmd.args([
            IMAGE,
            "sh",
            "-ec",
            init,
            "copy",
            COPY,
            "copy",
            action,
            &limit.to_string(),
        ])
        .args(paths),
        None,
        180,
    )?;
    ensure!(
        output.status.success(),
        "The copy failed ({}). {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?.trim().into())
}
fn resolve(cfg: &Value, j: &Value, work: &str) -> Result<Vec<Spec>> {
    let arch = j["executionArch"]
        .as_str()
        .unwrap_or(match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            other => other,
        })
        .to_ascii_uppercase();
    let hash = regex::Regex::new(r"\$\{\{ hashFiles\('([a-zA-Z0-9.+_/-]+)'\) \}\}")?;
    let mut inputs = vec![];
    let mut used = Vec::<String>::new();
    let caches = arr(&j["caches"]);
    let is_linux = j["os"] == "linux";
    let has_volume = !s(&j["volume"]).is_empty();
    let has_workflow = uuid(s(&j["workflow"]));
    let has_scope = !s(&j["cacheScope"]).is_empty();
    let checkout = j["checkout"] == true;
    ensure!(
        caches.len() <= 4 && is_linux && !has_volume && has_workflow && has_scope,
        "Invalid cache scope"
    );
    for c in caches {
        ensure!(
            !arr(&c["paths"]).is_empty()
                && arr(&c["restoreKeys"]).len() <= 8
                && json!([c["paths"], c["key"], j["cacheScope"]])
                    .to_string()
                    .len()
                    <= 3072,
            "Invalid cache specification"
        );
        let mut has_overlap = false;
        for path in arr(&c["paths"]).iter().map(s) {
            has_overlap |= used.iter().any(|p| overlap(p, path));
            ensure!(
                validate(path) && used.len() < 8 && !has_overlap,
                "Invalid cache path"
            );
            used.push(path.into());
        }
        let mut uses_hash_files = false;
        for item in std::iter::once(&c["key"]).chain(arr(&c["restoreKeys"])) {
            ensure!(s(item).len() <= 512, "Invalid cache key");
            for m in hash.captures_iter(s(item)) {
                uses_hash_files = true;
                ensure!(validate(&m[1]) && checkout, "Invalid cache hash");
                if !inputs.contains(&m[1].to_string()) {
                    inputs.push(m[1].to_string());
                }
            }
        }
        ensure!(
            scheduler::services::cache_spec_admit(scheduler::services::CacheSpecInput {
                is_linux,
                has_volume,
                has_workflow,
                has_scope,
                n_caches: caches.len() as u32,
                n_paths: used.len() as u32,
                n_restore: arr(&c["restoreKeys"]).len() as u32,
                has_overlap,
                uses_hash_files,
                checkout,
            }),
            "Invalid cache specification"
        );
    }
    let mut hashes = HashMap::new();
    if !inputs.is_empty() {
        let lines = helper(cfg, "hash", work, None, &inputs, 0)?;
        ensure!(lines.lines().count() == inputs.len(), "Missing hash result");
        for (input, line) in inputs.iter().zip(lines.lines()) {
            let sum = if line == "missing" {
                String::new()
            } else {
                let bytes = hex::decode(line.split_whitespace().next().context("Invalid hash")?)?;
                ensure!(bytes.len() == 32, "Invalid digest");
                hex::encode(Sha256::digest(bytes))
            };
            hashes.insert(input.clone(), sum);
        }
    }
    // The source was staged from this revision, so it is already verified.
    let revision = cache_scope::revision(
        j["event"].as_str(),
        j["checkout"].as_bool(),
        j["sha"].as_str(),
        j["merge"].as_str(),
    );
    let expand = |input: &Value| -> Result<String> {
        let expanded = s(input)
            .replace("${{ runner.arch }}", &arch)
            .replace(cache_scope::REVISION, revision);
        let key = hash
            .replace_all(&expanded, |m: &regex::Captures| hashes[&m[1]].clone())
            .into_owned();
        ensure!(
            !key.contains("${{") && key.len() <= 512,
            "Invalid resolved key"
        );
        Ok(key)
    };
    caches
        .iter()
        .map(|c| {
            let key = expand(&c["key"])?;
            ensure!(!key.is_empty(), "Empty cache key");
            Ok(Spec {
                key,
                template: s(&c["key"]).into(),
                paths: arr(&c["paths"]).iter().map(|v| s(v).into()).collect(),
                prefixes: arr(&c["restoreKeys"])
                    .iter()
                    .map(expand)
                    .collect::<Result<_>>()?,
            })
        })
        .collect()
}

pub(super) struct Store {
    file: PathBuf,
    owner: String,
    state: Index,
    budget: u64,
    error: Option<String>,
}
impl Store {
    pub fn open(root: &Path, owner: &str) -> Result<Self> {
        let file = root.join("cache-index.json");
        let state: Index = if file.try_exists()? {
            serde_json::from_slice(&fs::read(&file)?)?
        } else {
            Index::default()
        };
        ensure!(
            state.entries.len() <= 256
                && state.entries.iter().all(|e| uuid(&e.id)
                    && e.paths.iter().all(|p| validate(p))
                    && e.bytes <= 1 << 40),
            "Invalid cache index"
        );
        Ok(Self {
            file,
            owner: format!("hydra.cache={owner}"),
            state,
            budget: BUDGET,
            error: None,
        })
    }
    pub fn report(&self) -> Value {
        let mut report = json!(self.state);
        for e in report["entries"].as_array_mut().unwrap() {
            e["busy"] = json!(!arr(&e["users"]).is_empty());
            e.as_object_mut().unwrap().remove("users");
        }
        report["budgetBytes"] = json!(self.budget);
        if let Some(error) = &self.error {
            report["error"] = json!(error)
        }
        report
    }
    fn persist(&self) -> Result<()> {
        let tmp = self.file.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec(&self.state)?)?;
        fs::rename(&tmp, &self.file)?;
        Ok(())
    }
    fn owned(&self, cfg: &Value) -> Result<HashSet<String>> {
        Ok(docker(
            cfg,
            &[
                "volume",
                "ls",
                "--filter",
                &format!("label={}", self.owner),
                "-q",
            ],
        )?
        .lines()
        .map(str::to_owned)
        .collect())
    }
    fn create(&self, cfg: &Value, v: &str) -> Result<()> {
        docker(cfg, &["volume", "create", "--label", &self.owner, v])?;
        ensure!(self.owned(cfg)?.contains(v), "Unowned volume");
        Ok(())
    }
    fn discard(&self, cfg: &Value, v: &str) -> Result<()> {
        if self.owned(cfg)?.contains(v) {
            docker(cfg, &["volume", "rm", v])?;
        }
        Ok(())
    }
    fn remove(&mut self, cfg: &Value, i: usize) -> Result<()> {
        self.discard(cfg, &name(&self.state.entries[i].id))?;
        self.state.entries.remove(i);
        self.state.evictions += 1;
        self.persist()
    }
    // A newer snapshot of the same template, scope and paths replaces this one
    // as a starting point. The snapshot about to be saved counts as newer.
    fn superseded(&self, i: usize, incoming: Option<(&str, &Spec)>) -> bool {
        let e = &self.state.entries[i];
        !e.template.is_empty()
            && (incoming.is_some_and(|(scope, spec)| {
                e.scope == scope && e.template == spec.template && e.paths == spec.paths
            }) || self.state.entries.iter().enumerate().any(|(k, o)| {
                (o.created, k) > (e.created, i)
                    && o.scope == e.scope
                    && o.template == e.template
                    && o.paths == e.paths
            }))
    }
    fn trim(&mut self, cfg: &Value, extra: u64, incoming: Option<(&str, &Spec)>) -> Result<bool> {
        let mut used: u64 = self.state.entries.iter().map(|e| e.bytes).sum();
        let pinned: u64 = self
            .state
            .entries
            .iter()
            .filter(|e| !scheduler::services::cache_evict_eligible(e.users.len() as u32))
            .map(|e| e.bytes)
            .sum();
        if !scheduler::services::cache_can_admit_extra(pinned, extra, self.budget) {
            return Ok(false);
        }
        while scheduler::services::cache_needs_eviction(
            used,
            extra,
            self.budget,
            self.state.entries.len() as u32,
        ) {
            let mut best: Option<(usize, bool, i64, i64)> = None;
            for (i, e) in self.state.entries.iter().enumerate() {
                let (has_best, best_superseded, best_used, best_created) =
                    best.map_or((false, false, 0, 0), |(_, s, u, c)| (true, s, u, c));
                let superseded = self.superseded(i, incoming);
                if scheduler::services::cache_evict_better(
                    scheduler::services::CacheEvictCand {
                        users: e.users.len() as u32,
                        superseded,
                        last_used: e.last_used,
                        created: e.created,
                    },
                    scheduler::services::CacheEvictBest {
                        has_best,
                        superseded: best_superseded,
                        last_used: best_used,
                        created: best_created,
                    },
                ) {
                    best = Some((i, superseded, e.last_used, e.created));
                }
            }
            let Some((idx, _, _, _)) = best else {
                return Ok(false);
            };
            used -= self.state.entries[idx].bytes;
            self.remove(cfg, idx)?;
        }
        Ok(true)
    }
    pub fn maintain(&mut self, ctx: &ContextData, jobs: &[Value], policy: &Value) -> Result<()> {
        let cfg = &ctx.cfg;
        let active = |id: &str| {
            // Stop-only offers omit cache specs while the container may still
            // have its scratch volume mounted.
            jobs.iter().any(|j| {
                j["id"] == id
                    && (j["status"] == "cancelling"
                        || (j["status"] == "running" && !arr(&j["caches"]).is_empty()))
            })
        };
        self.budget = policy["budgetBytes"].as_u64().unwrap_or(BUDGET);
        let names = self.owned(cfg)?;
        for v in &names {
            let scratch =
                matches("^hydra-scratch-[a-f0-9-]{36}-[a-f0-9-]{36}$", v) && !active(&v[14..50]);
            let orphan = matches("^hydra-cache-[a-f0-9-]{36}$", v)
                && !self.state.entries.iter().any(|e| name(&e.id) == *v);
            if orphan || scratch {
                self.discard(cfg, v)?;
            }
        }
        self.state.entries.retain(|e| names.contains(&name(&e.id)));
        for e in &mut self.state.entries {
            e.users.retain(|id| active(id));
        }
        self.error = None;
        let cmd = &policy["command"];
        if let Some(id) = cmd["id"].as_str() {
            let already_acked = self.state.ack.as_deref() == Some(id);
            let is_single = cmd["entry"].is_string();
            for i in (0..self.state.entries.len()).rev() {
                let e = &self.state.entries[i];
                let selected = if let Some(entry) = cmd["entry"].as_str() {
                    entry == e.id
                } else {
                    e.last_used < cmd["before"].as_i64().unwrap_or(0)
                };
                match scheduler::services::cache_cmd_entry_action(
                    already_acked,
                    is_single,
                    selected,
                    !scheduler::services::cache_evict_eligible(e.users.len() as u32),
                ) {
                    scheduler::services::CacheCmdAction::Remove => self.remove(cfg, i)?,
                    scheduler::services::CacheCmdAction::KeepWithError => {
                        self.error = Some("Cache in use. Retry after the job finishes.".into())
                    }
                    scheduler::services::CacheCmdAction::Keep => {}
                }
            }
            if !already_acked {
                self.state.ack = Some(id.into());
            }
        }
        self.trim(cfg, 0, None)?;
        self.persist()
    }
    // The verified rank orders candidates. Within a rank the first listed
    // prefix wins, then the newest snapshot.
    fn lookup(&self, scope: &str, spec: &Spec) -> Option<usize> {
        self.state
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.paths == spec.paths)
            .filter_map(|(i, e)| {
                let exact = e.key == spec.key;
                let prefix = spec
                    .prefixes
                    .iter()
                    .position(|p| !p.is_empty() && e.key.starts_with(p));
                let rank = scheduler::services::cache_restore_rank(
                    cache_scope::same(scope, &e.scope),
                    cache_scope::readable(scope, &e.scope),
                    exact,
                    prefix.is_some(),
                );
                let order = if exact { 0 } else { prefix.unwrap_or(0) };
                (rank > 0).then_some((i, (rank, Reverse(order), e.created)))
            })
            .max_by_key(|(_, preference)| *preference)
            .map(|(i, _)| i)
    }
    pub fn restore(
        &mut self,
        ctx: &ContextData,
        j: &Value,
        source: Option<String>,
    ) -> Result<Restore> {
        let cfg = &ctx.cfg;
        let work = if let Some(source) = source {
            source
        } else {
            let v = format!("hydra-scratch-{}-{}", s(&j["id"]), Uuid::new_v4());
            self.create(cfg, &v)?;
            helper(cfg, "init", &v, None, &[], 0)?;
            v
        };
        let specs = resolve(cfg, j, &work)?;
        let mut results = vec![];
        for spec in &specs {
            let start = Instant::now();
            let mut hit = "miss";
            let mut bytes = 0;
            let mut found = self
                .lookup(s(&j["cacheScope"]), spec)
                .filter(|_| self.budget > 0);
            if let Some(i) = found {
                if !self.owned(cfg)?.contains(&name(&self.state.entries[i].id)) {
                    self.state.entries.remove(i);
                    found = None;
                }
            }
            if let Some(i) = found {
                let e = &mut self.state.entries[i];
                ensure!(
                    helper(cfg, "restore", &work, Some(&e.id), &spec.paths, 0)?.parse::<u64>()? > 0,
                    "Empty cache"
                );
                e.users.push(s(&j["id"]).into());
                e.last_used = now();
                e.hits += 1;
                self.state.hits += 1;
                hit = if e.key == spec.key {
                    "exact"
                } else {
                    "partial"
                };
                bytes = e.bytes;
            }
            if hit == "miss" {
                self.state.misses += 1
            }
            results.push(json!({"key":spec.key,"hit":hit,"bytes":bytes,"restoreMs":start.elapsed().as_millis()}))
        }
        self.persist()?;
        Ok(Restore {
            work,
            specs,
            results,
        })
    }
    pub fn finish(
        &mut self,
        ctx: &ContextData,
        j: &Value,
        c: &mut Restore,
        exit: i64,
    ) -> Result<()> {
        for e in &mut self.state.entries {
            e.users.retain(|id| id != s(&j["id"]));
        }
        let exit_zero = exit == 0;
        let running = j["status"] == "running";
        if !exit_zero || !running {
            return self.persist();
        }
        let cfg = &ctx.cfg;
        let scope = s(&j["cacheScope"]);
        for (spec, result) in c.specs.iter().zip(&mut c.results) {
            result["saved"] = json!(false);
            let exact_exists_now = self.state.entries.iter().any(|e| {
                cache_scope::same(scope, &e.scope) && e.paths == spec.paths && e.key == spec.key
            });
            if !scheduler::services::can_save_cache(scheduler::services::SaveCacheInput {
                exit_zero,
                running,
                active: ctx.active(j),
                budget: self.budget,
                was_exact_hit: result["hit"] == "exact",
                exact_exists_now,
            }) {
                continue;
            }
            let id = Uuid::new_v4().to_string();
            self.create(cfg, &name(&id))?;
            let save = (|| -> Result<bool> {
                let bytes = helper(cfg, "save", &c.work, Some(&id), &spec.paths, self.budget)?
                    .parse::<u64>()?;
                let fits = bytes > 0
                    && ctx.active(j)
                    && self.trim(cfg, bytes, Some((scope, spec)))?
                    && ctx.active(j);
                if !fits {
                    return Ok(false);
                }
                let stamp = now();
                self.state.entries.push(Entry {
                    id: id.clone(),
                    scope: scope.into(),
                    key: spec.key.clone(),
                    template: spec.template.clone(),
                    paths: spec.paths.clone(),
                    hits: 0,
                    bytes,
                    created: stamp,
                    last_used: stamp,
                    users: vec![],
                });
                if let Err(e) = self.persist() {
                    self.state.entries.pop();
                    return Err(e);
                }
                Ok(true)
            })();
            if !matches!(save, Ok(true)) {
                self.discard(cfg, &name(&id))?;
            }
            result["saved"] = json!(save?);
        }
        self.persist()
    }
}
