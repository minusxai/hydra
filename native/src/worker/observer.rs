// Optional read-only observer. Retain only execution metadata and placement.
use super::*;
use std::collections::VecDeque;
fn get(path: &str) -> Result<Value> {
    let out = command(
        Command::new("gh").env("GH_PROMPT_DISABLED", "1").args([
            "api",
            "--hostname",
            "github.com",
            "--method",
            "GET",
            path,
        ]),
        None,
        15,
    )?;
    Ok(serde_json::from_str(&checked(out)?)?)
}
// GitHub names its own machines. Any other runner is one the operator added.
fn placement(jobs: &Value) -> &'static str {
    let (mut local, mut hosted) = (false, false);
    for j in list(jobs) {
        let ran = list(&j["steps"]).iter().any(|v| {
            v["status"] == "in_progress" || matches!(s(&v["conclusion"]), "success" | "failure")
        });
        let runner = s(&j["runner_name"]);
        if !ran || runner.is_empty() {
            continue;
        }
        if runner.starts_with("GitHub Actions") {
            hosted = true
        } else {
            local = true
        }
    }
    match scheduler::telemetry::classify_placement(local, hosted) {
        scheduler::telemetry::Placement::Mixed => "mixed",
        scheduler::telemetry::Placement::Delegated => "delegated",
        scheduler::telemetry::Placement::Hosted => "hosted",
        scheduler::telemetry::Placement::Unknown => "unknown",
    }
}
fn observe(repo: &str, cache: &mut VecDeque<(String, &'static str)>) -> Result<Value> {
    let base = format!("repos/{repo}/actions/runs");
    let response = get(&format!("{base}?per_page=40"))?;
    let mut ci = vec![];
    for run in list(&response["workflow_runs"]) {
        let name = s(&run["name"]).to_ascii_lowercase();
        if !s(&run["path"]).starts_with(".github/workflows/")
            || name.contains("cache prune")
            || name.contains("codeql")
            || run["conclusion"] == "skipped"
        {
            continue;
        }
        let key = format!("{base}/{}/attempts/{}", run["id"], run["run_attempt"]);
        let done = run["status"] == "completed";
        let where_run = if let Some((_, v)) = cache.iter().find(|(k, _)| *k == key) {
            *v
        } else {
            let fetched = get(&format!("{key}/jobs?per_page=100"));
            let v = fetched
                .as_ref()
                .map(|items| placement(&items["jobs"]))
                .unwrap_or("unknown");
            if done && fetched.is_ok() {
                cache.push_front((key, v));
                cache.truncate(32);
            }
            v
        };
        let created = s(&run["created_at"])
            .parse::<jiff::Timestamp>()?
            .as_millisecond();
        let end = if done {
            s(&run["updated_at"])
                .parse::<jiff::Timestamp>()?
                .as_millisecond()
        } else {
            now()
        };
        ci.push(json!({"name":run["name"],"status":run["conclusion"].as_str().unwrap_or(s(&run["status"])),"url":run["html_url"],"created":created,"duration":scheduler::telemetry::duration_secs(created, end),"placement":where_run}));
        if ci.len() >= 8 {
            break;
        }
    }
    Ok(json!({"ci":ci,"ciSeen":now()}))
}
pub(super) struct Observer(Arc<Mutex<Value>>);
impl Observer {
    pub(super) fn new(cfg: &Value) -> Self {
        let state = Arc::new(Mutex::new(json!({})));
        let repo = s(&cfg["repo"]).to_owned();
        if regex::Regex::new("^[a-zA-Z0-9_-]+/[a-zA-Z0-9_-][a-zA-Z0-9_.-]*$")
            .unwrap()
            .is_match(&repo)
        {
            let file = Path::new(s(&cfg["root"])).join("refresh");
            let shared = Arc::downgrade(&state);
            thread::spawn(move || {
                let mut cache = VecDeque::new();
                let mut next = 0;
                let mut seen = None;
                while let Some(data) = shared.upgrade() {
                    let stamp = file.metadata().and_then(|m| m.modified()).ok();
                    if stamp != seen || now() >= next {
                        if let Ok(result) = observe(&repo, &mut cache) {
                            *data.lock().unwrap() = result
                        }
                        next = now() + 60_000;
                        seen = stamp
                    }
                    drop(data);
                    thread::sleep(Duration::from_secs(1));
                }
            });
        }
        Self(state)
    }
    pub(super) fn report(&self) -> Value {
        self.0.lock().unwrap().clone()
    }
}

#[test]
fn placement_requires_executed_steps() {
    let local = json!({"runner_name":"workshop","steps":[{"name":"Test","conclusion":"success"}]});
    let hosted = json!({"runner_name":"GitHub Actions 1","steps":[{"name":"Tests (linux)","status":"in_progress"}]});
    assert_eq!(placement(&json!([local, hosted])), "mixed");
    assert_eq!(
        placement(
            &json!([{"runner_name":"GitHub Actions 1","steps":[{"name":"Tests (linux)","conclusion":"skipped"}]}])
        ),
        "unknown"
    );
}
