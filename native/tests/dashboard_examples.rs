// The snippets users paste must run with the shipped parser and scheduler.
use hydra::{fleet::Fleet, workflow::parse};
use serde_json::{json, Value};

fn example(id: &str) -> String {
    let source = include_str!("../../apps/dashboard/index.html");
    let raw = source
        .split_once(&format!("id=\"{id}\""))
        .unwrap()
        .1
        .split_once('>')
        .unwrap()
        .1
        .split_once('<')
        .unwrap()
        .0;
    // Decode the two entities in the shell example in a single pass.
    regex::Regex::new("&(?:amp|gt);")
        .unwrap()
        .replace_all(
            raw,
            |m: &regex::Captures<'_>| if &m[0] == "&amp;" { "&" } else { ">" },
        )
        .into_owned()
}

fn report(fleet: &mut Fleet, runs: Value) -> Vec<Value> {
    let report = json!({"workflowVersion":1,"arch":"arm64","runs":runs});
    fleet.report("local", &report, "").unwrap()["jobs"]
        .as_array()
        .unwrap()
        .clone()
}

fn start(extra: &str) -> (Fleet, Vec<Value>) {
    let mut fleet = Fleet::new(json!({"local":{"cpu":2,"ram":2,"disk":4}}), json!({})).unwrap();
    report(&mut fleet, json!({}));
    let sample =
        example("workflowSource").replace("    strategy:", &format!("{extra}\n    strategy:"));
    fleet
        .workflow(parse(&sample, &json!({})).unwrap(), "")
        .unwrap();
    let jobs = report(&mut fleet, json!({}));
    (fleet, jobs)
}

#[test]
fn both_matrix_shards_must_finish_before_the_final_job() {
    let (mut fleet, jobs) = start("");
    assert_eq!(jobs.len(), 2);
    let complete = |j: &Value| json!({(j["id"].as_str().unwrap()):{"exit":0}});
    let remaining = report(&mut fleet, complete(&jobs[0]));
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["id"], jobs[1]["id"]);
    let last = report(&mut fleet, complete(&jobs[1]));
    assert_eq!(last.len(), 1);
    let mut keys = jobs
        .iter()
        .map(|j| j["key"].as_str().unwrap())
        .collect::<Vec<_>>();
    keys.sort();
    assert_eq!(last[0]["needs"], json!(keys));
    report(&mut fleet, complete(&last[0]));
    assert_eq!(fleet.workflows()[0]["status"], "succeeded");
}

#[test]
fn service_example_fits_small_device_one_shard_at_a_time() {
    let (_, jobs) = start(&example("serviceExample"));
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["services"]["cache"]["reuse"], true);
}

#[test]
fn native_model_declares_memory_and_read_only_volume() {
    let sample = example("workflowSource").replace(
        "    strategy:",
        &format!("{}\n    strategy:", example("nativeExample")),
    );
    let plan = parse(&sample, &json!({})).unwrap();
    let model = &plan["jobs"][0]["services"]["model"];
    assert_eq!(model["image"], "native://llama");
    assert_eq!(model["requires"], json!({"gpuMemory":24}));
    assert_eq!(model["volumes"], json!(["models:/models:ro"]));
    assert_eq!(model["reuse"], true);
}

#[test]
fn cache_example_gates_setup_and_reads_the_restored_file() {
    let source = format!("jobs:\n  check:\n    steps:\n{}", example("cacheExample"));
    let plan = parse(&source, &json!({})).unwrap();
    let job = &plan["jobs"][0];
    assert_eq!(job["caches"][0]["id"], "tools");
    assert_eq!(job["caches"][0]["paths"], json!([".cache"]));
    let command = job["command"].as_str().unwrap();
    assert!(command.contains("HYDRA_CACHE_HIT_0") && command.contains("cat .cache/status"));
}
