// Exercise the production admission, heartbeat and recovery paths together.
// A successful placement must leave both its device budget and its peers consistent.
use super::{tests::typed, *};
mod admission;
mod affinity;
mod capacity;
mod delivery;
mod executors;
mod handbook;
mod histories;
mod lifetimes;
mod recovery;
mod volumes;

fn worker(id: &str) -> Value {
    let mut node = json!({"volumeVersion":1,"workflowVersion":1,"arch":"x64",
        "repositoryIds":[7],"capabilities":{"version":2,"transport":true,"sourceIds":[7]}});
    if id == "mac" {
        node["arch"] = json!("arm64");
        merge(
            &mut node["capabilities"],
            json!({
                "volumes":["models"],"tart":{"arch":"arm64","xcode":"26.6"},
                "accelerator":{"gpu":"metal","gpuMemory":32,"freeGpuMemory":24,
                "llama":true,"models":["models:/example.gguf"]}
            }),
        );
    }
    node
}

fn heartbeat(f: &mut Fleet, id: &str, fields: Value) -> Value {
    let mut node = worker(id);
    merge(&mut node, fields);
    f.report(id, &node, "").unwrap()
}

fn fleet() -> Fleet {
    let mut f = Fleet::new(
        json!({
            "pc":{"cpu":4,"ram":5,"disk":10,"repositoryIds":[7]},
            "mac":{"cpu":4,"ram":4,"disk":10,"guest":{"cpu":4,"ram":8}}
        }),
        json!({}),
    )
    .unwrap();
    for id in ["pc", "mac"] {
        heartbeat(&mut f, id, json!({}));
    }
    f
}

fn spec(key: &str, fields: Value) -> Value {
    let mut j = json!({"key":key,"name":key,"command":"true","os":"linux",
        "cpu":1,"ram":1,"services":{},"needs":[]});
    merge(&mut j, fields);
    j
}

fn launch(f: &mut Fleet, jobs: Value) -> Result<Value> {
    f.workflow(json!({"name":"verify","jobs":jobs}), "")
}

/// A job as the dashboard and the database get it.
fn job(f: &Fleet, key: &str) -> Value {
    f.jobs
        .iter()
        .find(|j| j.spec.step.key.as_deref() == Some(key))
        .unwrap()
        .to_json()
}

/// What the database keeps of a hub.
fn stored(f: &Fleet) -> Value {
    let mut data = f.durable_data();
    data["nodes"] = json!(f.nodes);
    data["jobs"] = f.jobs.iter().map(Job::to_json).collect();
    data
}

fn finish(f: &mut Fleet, key: &str, exit: i32) {
    let j = job(f, key);
    if j["delivered"] != true {
        let offer = heartbeat(f, s(&j["device"]), json!({}));
        assert!(arr(&offer["jobs"]).iter().any(|o| o["id"] == j["id"]));
    }
    heartbeat(
        f,
        s(&j["device"]),
        json!({"runs":{(s(&j["id"])):{"exit":exit}}}),
    );
}

fn listener(f: &mut Fleet) -> String {
    let offer = heartbeat(f, "pc", json!({"runner":"example/project"}));
    s(&offer["jobs"][0]["id"]).to_owned()
}

fn ready_volume(f: &mut Fleet) -> Result<String> {
    let volume = f.create(&json!({"name":"dev","device":"pc","disk":5}))?;
    let id = s(&volume["id"]);
    heartbeat(f, "pc", json!({"volumes":{(id):{"ready":true}}}));
    Ok(id.to_owned())
}

fn persistent(volume: &str, online: bool, usage: f64) -> Value {
    json!({"id":"a".repeat(64),"volume":volume,"name":"editor","cpu":2,"ram":2,
        "state":if online {"running"} else {"created"},"usage":usage})
}

fn cache() -> Value {
    json!({"entries":[{"id":"stored","scope":"manual/linux/arm64","key":"deps-v2","paths":["lib"],
        "bytes":128,"lastUsed":1}],"budgetBytes":1000})
}

fn model() -> Value {
    json!({"image":"native://llama","model":"models:/example.gguf","volumes":["models:/models:ro"],
        "requires":{"gpuMemory":24},"reuse":true})
}

fn consumer(key: &str) -> Value {
    spec(key, json!({"device":"pc","services":{"model":model()}}))
}

fn endpoint() -> Value {
    json!({"host":"100.65.0.1","port":12345,"token":"a".repeat(64)})
}
