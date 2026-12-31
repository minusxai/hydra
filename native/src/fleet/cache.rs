use super::*;
pub(super) fn scope(j: &Job, d: &Value) -> String {
    let source = if let Some(id) = j.source.source_id {
        let branch = if j.source.event.as_deref() == Some("pull_request") {
            format!("pr-{}", j.source.number.unwrap_or_default())
        } else {
            "main".into()
        };
        format!("{}#{id}/{branch}", j.source.repo.as_deref().unwrap_or(""))
    } else {
        "manual".into()
    };
    format!("{}/linux/{}", source, arch(d, j).map_or("", Arch::as_str))
}
pub(super) fn warmth(d: &Value, j: &Job) -> u32 {
    let entries = arr(&d["cache"]["entries"]);
    if entries.is_empty()
        || !truth(&d["cachePolicy"]["budgetBytes"])
        || j.spec.environment.caches.is_empty()
    {
        return 0;
    }
    let target = scope(j, d);
    let architecture = arch(d, j).map_or("", Arch::as_str).to_uppercase();
    let revision = crate::cache_scope::revision(
        j.source.event.as_deref(),
        j.source.checkout,
        j.source.sha.as_deref(),
        j.source.merge.as_deref(),
    );
    let resolve = |v: &String| {
        v.replace("${{ runner.arch }}", &architecture)
            .replace(crate::cache_scope::REVISION, revision)
    };
    j.spec
        .environment
        .caches
        .iter()
        .map(|spec| {
            let key = resolve(&spec.key);
            let prefixes: Vec<_> = spec.restore_keys.iter().map(resolve).collect();
            let mut best = 0;
            for e in entries {
                let readable_paths = crate::cache_scope::readable(&target, s(&e["scope"]))
                    && arr(&e["paths"]).iter().eq(&spec.paths);
                let score = scheduler::services::cache_warmth_entry(
                    readable_paths,
                    e["key"] == key,
                    e["template"] == spec.key
                        || prefixes
                            .iter()
                            .any(|p| !p.is_empty() && s(&e["key"]).starts_with(p)),
                );
                if score > best {
                    best = score;
                }
            }
            best
        })
        .sum()
}
pub(super) fn inventory(cache: &Value) -> bool {
    cache["entries"].is_array()
        && arr(&cache["entries"]).len() <= 256
        && integer(&cache["budgetBytes"])
        && arr(&cache["entries"]).iter().all(|e| {
            ["id", "key", "scope"].iter().all(|k| e[*k].is_string())
                && e["paths"].is_array()
                && arr(&e["paths"]).iter().all(Value::is_string)
                && integer(&e["bytes"])
                && integer(&e["lastUsed"])
        })
}
pub(super) fn policy(data: &Value, id: &str) -> Value {
    data["cachePolicies"]
        .get(id)
        .cloned()
        .unwrap_or_else(|| json!({"budgetBytes":5u64<<30}))
}
pub(super) fn policy_summary(p: &Value) -> Value {
    json!({"budgetBytes":p["budgetBytes"],"pending":truth(&p["command"])})
}
impl Fleet {
    pub(super) fn manage_cache(&mut self, b: &Value) -> Result<Value> {
        ensure!(
            b["device"].is_string() && entries(b).count() == 2,
            "Choose one cache operation"
        );
        let id = s(&b["device"]);
        let d = self.device(id)?;
        let mut next = policy(&self.data, id);
        let online = truth(&d["online"]);
        let has_cache = truth(&d["cache"]);
        let inference_only = truth(&d["inferenceOnly"]);
        let pending_cmd = truth(&next["command"]);
        let (op, budget_bytes, entry_exists, entry_busy, before_ms, now_ms, err) =
            if let Some(bytes) = b.get("budgetBytes") {
                let val = if integer(bytes) {
                    bytes.as_u64().unwrap_or(u64::MAX)
                } else {
                    scheduler::services::MAX_CACHE_BUDGET + 1
                };
                (
                    scheduler::services::CacheOpKind::Budget,
                    val,
                    false,
                    false,
                    0,
                    0,
                    "Invalid cache budget",
                )
            } else if let Some(entry) = b.get("entry") {
                let exists = arr(&d["cache"]["entries"])
                    .iter()
                    .any(|e| e["id"] == *entry);
                let busy = !arr(&d["cache"]["entries"])
                    .iter()
                    .any(|e| e["id"] == *entry && !truth(&e["busy"]));
                (
                    scheduler::services::CacheOpKind::DeleteEntry,
                    0,
                    exists,
                    busy,
                    0,
                    0,
                    "Entry missing or in use",
                )
            } else {
                let before = if positive(&b["before"]) {
                    b["before"].as_u64().unwrap_or(0)
                } else {
                    0
                };
                (
                    scheduler::services::CacheOpKind::PruneBefore,
                    0,
                    false,
                    false,
                    before,
                    now().max(0) as u64,
                    "Invalid cache cutoff",
                )
            };
        if !scheduler::services::manage_cache_admit(scheduler::services::ManageCacheInput {
            online,
            has_cache,
            inference_only,
            pending_cmd,
            op,
            budget_bytes,
            entry_exists,
            entry_busy,
            before_ms,
            now_ms,
        }) {
            ensure!(
                online && has_cache && !inference_only,
                "Cache worker unavailable"
            );
            ensure!(!pending_cmd, "A cache operation is pending");
            bail!("{err}");
        }
        if let Some(bytes) = b.get("budgetBytes") {
            next["budgetBytes"] = bytes.clone()
        } else if let Some(entry) = b.get("entry") {
            next["command"] = json!({"id":uuid(),"entry":entry})
        } else {
            next["command"] = json!({"id":uuid(),"before":b["before"]})
        }
        let out = policy_summary(&next);
        self.data["cachePolicies"][id] = next;
        Ok(out)
    }
}
