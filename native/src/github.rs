// GitHub event inboxes live in the hub database. Remote operations run outside
// the hub mutex. Only the signed inbox and verified GitHub responses supply work.
use crate::{
    fleet::Fleet,
    job::{Job, Status},
    proc::{run_bounded, run_stdout},
    util::{
        as_slice as arr, as_str as text, json_digest, new_id as uid, now_ms as now, valid_hex_lower,
    },
    Hub, Shared,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use hmac::{Hmac, Mac};
use jiff::Timestamp;
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value as V};
use sha2::Sha256;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    process::{Command, Stdio},
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::Duration,
};
use wait_timeout::ChildExt;

mod capacity;
pub(crate) use capacity::{capacity, HOSTED_ID};
mod hosted;
pub(crate) use hosted::{confirmed_completion, validate_dispatch};
mod reporter;
mod repository;
mod schedule;
#[cfg(test)]
mod tests;

fn lock(s: &Shared) -> Result<MutexGuard<'_, Hub>> {
    s.lock().map_err(|_| anyhow!("Hub unavailable"))
}
fn iso() -> String {
    format!("{:.3}", Timestamp::now())
}
fn when(v: &V) -> Option<i64> {
    v.as_str()?
        .parse::<Timestamp>()
        .ok()
        .map(|v| v.as_millisecond())
}
fn num(v: &V) -> i64 {
    v.as_i64().unwrap_or_default()
}
fn positive(v: &V) -> bool {
    (1..=9_007_199_254_740_991).contains(&num(v))
}
fn id_str(v: &V) -> String {
    if let Some(n) = v.as_u64() {
        n.to_string()
    } else {
        text(v).to_string()
    }
}
fn valid_id(v: &V) -> bool {
    valid_id_str(&id_str(v))
}
fn valid_id_str(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 20
        && !id.starts_with('0')
        && id.bytes().all(|b| b.is_ascii_digit())
}
fn list(v: &mut V) -> Result<&mut Vec<V>> {
    v.as_array_mut().context("Malformed job list")
}
fn items(v: &V) -> Vec<String> {
    arr(v)
        .iter()
        .filter_map(V::as_str)
        .map(String::from)
        .collect()
}
fn sha(v: &V) -> bool {
    valid_hex_lower(text(v), 40)
}
fn active(v: &V) -> bool {
    matches!(text(&v["status"]), "queued" | "in_progress")
}
pub(crate) fn valid_repository_name(name: &str) -> bool {
    static NAME: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"^[a-zA-Z0-9_-]+/[a-zA-Z0-9_-][a-zA-Z0-9_.-]*$").unwrap()
    });
    NAME.is_match(name)
}

// A repository can move or change visibility while the worker is offline.
// Verify the effective destination before requesting each single-use token.
pub(crate) fn check_runner_target(name: &str, enabled: bool) -> Result<()> {
    ensure!(enabled && valid_repository_name(name), "Runner disabled");
    let repo = get(&json!({"repo": name}), "")?;
    ensure!(
        runner_allowed(name, &repo, enabled),
        "A trusted private repository with admin access is required."
    );
    Ok(())
}

fn runner_allowed(name: &str, repo: &V, enabled: bool) -> bool {
    text(&repo["full_name"]).eq_ignore_ascii_case(name)
        && scheduler::network::setup_runner_admit(
            enabled,
            valid_repository_name(name),
            repo["private"] == true,
            repo["permissions"]["admin"] == true,
        )
}

fn same(c: &V, r: &V) -> bool {
    scheduler::github::repo_match(
        r["private"] == true,
        r["full_name"] == c["repo"],
        r["id"] == c["id"],
    )
}
fn collaborator_role(s: &str) -> scheduler::github::CollaboratorRole {
    use scheduler::github::CollaboratorRole;
    match s {
        "read" => CollaboratorRole::Read,
        "triage" => CollaboratorRole::Triage,
        "write" => CollaboratorRole::Write,
        "maintain" => CollaboratorRole::Maintain,
        "admin" => CollaboratorRole::Admin,
        _ => CollaboratorRole::None,
    }
}
fn gh_conclusion(s: &str) -> scheduler::github::GhConclusion {
    use scheduler::github::GhConclusion;
    match s {
        "success" => GhConclusion::Success,
        "failure" => GhConclusion::Failure,
        "cancelled" => GhConclusion::Cancelled,
        _ => GhConclusion::Other,
    }
}
fn encoded(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
fn get(c: &V, path: &str) -> Result<V> {
    api(c, path, None, None)
}
fn post(c: &V, path: &str, body: V) -> Result<V> {
    api(c, path, Some(body), None)
}
fn delete(c: &V, path: &str) -> Result<V> {
    api(c, path, None, Some("DELETE"))
}
pub(crate) fn api(c: &V, path: &str, body: Option<V>, method: Option<&str>) -> Result<V> {
    let repo = text(&c["repo"]);
    let route = if path.is_empty() {
        format!("repos/{repo}")
    } else {
        format!("repos/{repo}/{path}")
    };
    let mut cmd = Command::new(c["gh"].as_str().unwrap_or("gh"));
    cmd.args(["api", "--hostname", "github.com"]);
    if let Some(verb) = method {
        cmd.args(["-X", verb]);
    }
    cmd.arg(&route);
    let payload = body.map(|data| {
        cmd.args(["--input", "-"]);
        data.to_string().into_bytes()
    });
    let output = run_bounded(
        &mut cmd,
        payload.as_deref(),
        Duration::from_secs(18),
        32 * 1024 * 1024,
    )
    .context("GitHub unavailable")?;
    ensure!(
        output.status.success(),
        "GitHub unavailable: {}",
        crate::proc::first_line(&output.stderr)
    );
    if output.stdout.is_empty() {
        Ok(json!({}))
    } else {
        Ok(serde_json::from_slice(&output.stdout)?)
    }
}
fn check_actor(c: &V, login: &str) -> Result<()> {
    ensure!(!login.is_empty(), "access");
    let grant = get(c, &format!("collaborators/{}/permission", encoded(login)))?;
    ensure!(
        scheduler::github::actor_authorized(
            !login.is_empty(),
            text(&grant["user"]["login"]).eq_ignore_ascii_case(login),
            collaborator_role(text(&grant["permission"])),
        ),
        "access"
    );
    Ok(())
}
fn authorize(c: &V, row: &V, head: &str, author: &str) -> Result<()> {
    let reference = format!("refs/heads/{head}");
    let activity = get(
        c,
        &format!("activity?per_page=1&ref={}", encoded(&reference)),
    )?;
    let last = &activity[0];
    let kind = match text(&last["activity_type"]) {
        "push" => scheduler::github::ActivityKind::Push,
        "force_push" => scheduler::github::ActivityKind::ForcePush,
        "branch_creation" => scheduler::github::ActivityKind::BranchCreation,
        "pr_merge" => scheduler::github::ActivityKind::PrMerge,
        _ => scheduler::github::ActivityKind::Other,
    };
    ensure!(
        scheduler::github::provenance_valid(scheduler::github::ProvenanceCheck {
            ref_eq: last["ref"] == reference,
            after_eq: last["after"] == row["sha"],
            kind,
            is_main_push: row["number"] == 0,
            before_eq: last["before"] == row["base"],
        }),
        "provenance"
    );
    let mut checked = HashSet::new();
    for login in [author, text(&row["sender"]), text(&last["actor"]["login"])] {
        if checked.insert(login) {
            check_actor(c, login)?;
        }
    }
    Ok(())
}
fn publish(
    c: &V,
    row: &V,
    context: &str,
    state: &str,
    description: &str,
    url: Option<&str>,
) -> Result<()> {
    ensure!(sha(&row["sha"]), "Missing commit");
    let mut body = json!({"state":state,"context":context,"description":description.chars().take(140).collect::<String>()});
    if let Some(url) = url {
        body["target_url"] = json!(url);
    }
    post(c, &format!("statuses/{}", text(&row["sha"])), body)?;
    Ok(())
}
pub(crate) fn verify_signature(
    secret: &V,
    headers: &HashMap<String, String>,
    raw: &[u8],
) -> Result<String> {
    let supplied = headers
        .get("x-hub-signature-256")
        .and_then(|s| s.strip_prefix("sha256="));
    let secret_str = text(secret);
    let hex_len = supplied.map_or(0, |s| u32::try_from(s.len()).unwrap_or(u32::MAX));
    let mac_valid = supplied
        .filter(|s| !secret_str.is_empty() && s.len() == 64)
        .and_then(|s| {
            let decoded = hex::decode(s).ok()?;
            let mut mac = Hmac::<Sha256>::new_from_slice(secret_str.as_bytes()).ok()?;
            mac.update(raw);
            Some(mac.verify_slice(&decoded).is_ok())
        })
        .unwrap_or(false);
    ensure!(
        scheduler::github::webhook_sig_valid(
            supplied.is_some(),
            !secret_str.is_empty(),
            hex_len,
            mac_valid,
        ),
        "Invalid signature"
    );
    Ok(supplied.unwrap().to_ascii_lowercase())
}
/// Whether the delivery was accepted. An error means the hub could not say, and
/// GitHub should send it again.
pub fn webhook(shared: &Shared, headers: &HashMap<String, String>, raw: &[u8]) -> Result<bool> {
    let Ok(e) = serde_json::from_slice::<V>(raw) else {
        return Ok(false);
    };
    let hub = lock(shared)?;
    let event = headers
        .get("x-github-event")
        .map(String::as_str)
        .unwrap_or("");
    let Some(c) = arr(&hub.config["_github"]["repositories"])
        .iter()
        .find(|c| c["id"] == e["repository"]["id"])
    else {
        return Ok(false);
    };
    let signature = verify_signature(&c["secret"], headers, raw).ok();
    if !scheduler::github::webhook_admit(scheduler::github::WebhookInput {
        known_repo: true,
        signed: signature.is_some(),
        is_private: e["repository"]["private"] == true,
        name_eq: e["repository"]["full_name"] == c["repo"],
        id_eq: e["repository"]["id"] == c["id"],
        has_work: !c["workflow"].is_null() || !c["lanes"].is_null(),
    }) {
        return Ok(false);
    }
    repository::accept(&hub.store.db, c, &e, event, &signature.unwrap())?;
    Ok(true)
}

// Log a failure once, then again only when it changes.
fn periodic(what: String, seconds: u64, mut f: impl FnMut() -> Result<()> + Send + 'static) {
    thread::spawn(move || {
        let mut last = String::new();
        loop {
            let now = f().err().map(|e| format!("{e:#}")).unwrap_or_default();
            if now != last && !now.is_empty() {
                eprintln!("{what} deferred: {now}");
            }
            last = now;
            thread::sleep(Duration::from_secs(seconds));
        }
    });
}

// One task per durable identity. Waiting for a reporter container must never
// block admission of a different revision or a sibling component.
#[derive(Clone, Default)]
struct Tasks(Arc<Mutex<HashSet<String>>>);
impl Tasks {
    fn run(&self, id: String, task: impl FnOnce() -> Result<()> + Send + 'static) {
        let mut active = self.0.lock().unwrap();
        let count = u32::try_from(active.len()).unwrap_or(u32::MAX);
        if !scheduler::github::task_admit(count, active.contains(&id)) {
            return;
        }
        active.insert(id.clone());
        let set = self.clone();
        thread::spawn(move || {
            if let Err(e) = task() {
                eprintln!("GitHub task {id} deferred: {e:#}");
            }
            set.0.lock().unwrap().remove(&id);
        });
    }
}
fn init(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS repository_events(repo INTEGER,signature TEXT,body TEXT,done INTEGER DEFAULT 0,PRIMARY KEY(repo,signature));
    CREATE INDEX IF NOT EXISTS repository_open ON repository_events(repo,done);
    CREATE TABLE IF NOT EXISTS repository_refs(repo INTEGER,number INTEGER,id TEXT,sha TEXT,base TEXT,PRIMARY KEY(repo,number));
    CREATE TABLE IF NOT EXISTS repository_status(repo INTEGER,sha TEXT,id TEXT,PRIMARY KEY(repo,sha));
    CREATE TABLE IF NOT EXISTS repository_retries(repo INTEGER,delivery TEXT,PRIMARY KEY(repo,delivery));")?;
    let mut stmt = db.prepare("PRAGMA table_info(repository_refs)")?;
    let present = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (column, definition) in [
        ("cancel_in_progress", "INTEGER NOT NULL DEFAULT 1"),
        ("cooldown_ms", "INTEGER NOT NULL DEFAULT 0"),
        ("ended", "INTEGER NOT NULL DEFAULT 0"),
        ("manual_cancelled", "INTEGER NOT NULL DEFAULT 0"),
        // The last revision whose checks passed, to compare the next push with.
        // Older hubs compared a push only with the one before it, so what
        // passed on a row from one of them is unknown.
        ("tested", "TEXT NOT NULL DEFAULT 'unknown'"),
        // A digest of the lane rules it was tested under.
        ("rules", "TEXT NOT NULL DEFAULT ''"),
    ] {
        if !present.iter().any(|name| name == column) {
            db.execute(
                &format!("ALTER TABLE repository_refs ADD COLUMN {column} {definition}"),
                [],
            )?;
        }
    }
    Ok(())
}
pub fn start(shared: Shared) -> Result<()> {
    let sources: V = match fs::read("data/repositories.json") {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!([]),
        Err(e) => return Err(e.into()),
    };
    repository::validate(&sources)?;
    let hosted = {
        let mut hub = lock(&shared)?;
        init(&hub.store.db)?;
        hub.config["_github"] = json!({"repositories":sources});
        hub.config["hosted"].clone()
    };
    for c in arr(&sources) {
        repository::start(shared.clone(), c.clone());
        if c["prFallback"].is_string() {
            hosted::start(shared.clone(), c.clone());
        }
    }
    if !hosted.is_null() {
        hosted::start(shared, hosted);
    }
    Ok(())
}
