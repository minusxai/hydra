use super::*;
use crate::cache_scope::REVISION;

fn path(raw: &str) -> Result<&str> {
    ensure!(
        len(raw) <= 240
            && raw.split('/').all(
                |s| re!(r"^[a-zA-Z0-9_.+-]+$").is_match(s) && !matches!(s, "." | ".." | ".git")
            ),
        "Expected a relative cache path without globs or traversal"
    );
    Ok(raw)
}

fn key(raw: &str, row: &Obj, checkout: bool, revision: bool) -> Result<String> {
    ensure!(
        len(raw) <= 512 && !raw.trim().is_empty() && !raw.contains('\0'),
        "Expected a cache key"
    );
    let expr = re!(r"\$\{\{([^{}]*)\}\}");
    ensure!(
        !expr.replace_all(raw, "").contains("${{"),
        "Malformed cache expression"
    );
    let raw = raw.trim();
    let mut out = String::new();
    let mut hash_len = None;
    let mut revisions = 0;
    let mut pos = 0;
    for cap in expr.captures_iter(raw) {
        let token = cap.get(0).unwrap();
        out.push_str(&raw[pos..token.start()]);
        match cap[1].trim() {
            "runner.os" => out.push_str("Linux"),
            "runner.arch" => out.push_str("${{ runner.arch }}"),
            "github.sha" => {
                ensure!(
                    revision,
                    "Use github.sha only in key, in a signed push or pull request run after checkout"
                );
                revisions += 1;
                out.push_str(REVISION)
            }
            s if s.starts_with("matrix.") => {
                out.push_str(&interpolate(&json!(token.as_str()), row, true)?)
            }
            s => {
                let m=re!(r"^hashFiles\(\s*'([^']+)'\s*\)$").captures(s).filter(|_|checkout).ok_or_else(||anyhow!("Use runner.os, runner.arch, matrix values, or hashFiles and github.sha after checkout"))?;
                ensure!(
                    hash_len.is_none(),
                    "Only one file hash per cache key is supported"
                );
                let file = path(m[1].strip_prefix("./").unwrap_or(&m[1]))?;
                let hash = format!("${{{{ hashFiles('{file}') }}}}");
                hash_len = Some(hash.len());
                out.push_str(&hash);
            }
        }
        pos = token.end();
    }
    out.push_str(&raw[pos..]);
    let expanded = out.len() + revisions * (40 - REVISION.len());
    ensure!(
        !out.contains(|c: char| c == ',' || c <= '\u{1f}' || c == '\u{7f}')
            && out.len() <= 512
            && scheduler::distributed::cache_key_len_ok(
                u32::try_from(expanded).unwrap_or(u32::MAX),
                hash_len.is_some(),
                hash_len.and_then(|n| u32::try_from(n).ok()).unwrap_or(0),
            ),
        "Use a cache key of at most 512 bytes without commas or control characters"
    );
    Ok(out)
}
fn lines(s: &str) -> impl Iterator<Item = &str> {
    s.split('\n').map(str::trim).filter(|s| !s.is_empty())
}
pub(super) fn add(
    step: &V,
    row: &Obj,
    checkout: bool,
    event: Option<&str>,
    caches: &mut Vec<V>,
) -> Result<()> {
    fields(step, "cache step", &["uses", "id", "name", "with"])?;
    let input = &step["with"];
    fields(input, "cache input", &["path", "key", "restore-keys"])?;
    if let Some(id) = step.get("id") {
        ensure!(
            id.as_str().is_some_and(identifier) && !caches.iter().any(|c| c["id"] == *id),
            "Invalid or duplicate cache step id"
        );
    }
    let raw = text(&input["path"], 2048)?;
    let restore = input
        .get("restore-keys")
        .map_or(Some(""), V::as_str)
        .filter(|v| len(v) <= 8192)
        .ok_or_else(|| anyhow!("Expected restore-keys as text"))?;
    let mut used: Vec<String> = caches
        .iter()
        .flat_map(|c| c["paths"].as_array().unwrap())
        .map(|v| v.as_str().unwrap().into())
        .collect();
    let mut paths = vec![];
    for line in lines(raw) {
        let expanded = interpolate(&json!(line), row, false)?;
        let dir = expanded
            .strip_prefix("~/")
            .or_else(|| expanded.strip_prefix("/work/"))
            .unwrap_or(&expanded);
        let dir = dir.strip_prefix("./").unwrap_or(dir);
        let dir = path(dir.strip_suffix('/').unwrap_or(dir))?;
        ensure!(
            !services::overlaps(&used, dir),
            "Cache paths must not overlap"
        );
        used.push(dir.into());
        paths.push(dir.to_owned());
    }
    let prefixes: Vec<_> = lines(restore).collect();
    ensure!(
        caches.len() < 4
            && used.len() <= 8
            && len(&paths.join("\n")) <= 1400
            && prefixes.len() <= 8,
        "Cache declaration too large"
    );
    let restore_keys = prefixes
        .iter()
        .map(|s| key(s, row, checkout, false))
        .collect::<Result<Vec<_>>>()?;
    let revision = checkout && matches!(event, Some("push" | "pull_request"));
    let key = key(text(&input["key"], 512)?, row, checkout, revision)?;
    let mut cache = json!({"paths":paths,"key":key,"restoreKeys":restore_keys});
    if let Some(id) = step.get("id") {
        cache["id"] = id.clone()
    }
    caches.push(cache);
    Ok(())
}

pub(super) fn guard(condition: &V, caches: &[V]) -> Result<String> {
    let raw = condition
        .as_str()
        .ok_or_else(|| anyhow!("Expected a cache-hit comparison"))?
        .trim();
    let expr = raw
        .strip_prefix("${{")
        .and_then(|s| s.strip_suffix("}}"))
        .unwrap_or(raw)
        .trim();
    let m = re!(r"^steps\.([a-zA-Z0-9_-]+)\.outputs\.cache-hit\s*(!=|==)\s*'(true|false|)'$")
        .captures(expr)
        .ok_or_else(|| anyhow!("Only cache-hit comparisons are supported"))?;
    let index = caches
        .iter()
        .position(|c| c["id"] == m[1])
        .ok_or_else(|| anyhow!("Unknown cache step id"))?;
    let op = if &m[2] == "==" { "=" } else { "!=" };
    Ok(format!(
        "if [ \"$HYDRA_CACHE_HIT_{index}\" {op} '{}' ]; then ",
        &m[3]
    ))
}
