// Replay the traces in the offline visualizer against the actual hub.
// The JSON arrays in the page have no dynamic timestamps or credentials.
use super::*;

fn published(name: &str) -> Result<Value> {
    let page = include_str!("../../../../docs/state-model.html");
    let marker = format!("const {name} = ");
    let (_, tail) = page
        .split_once(&marker)
        .context("Missing handbook state table")?;
    let (data, _) = tail.split_once(";\n").context("Unterminated state table")?;
    Ok(serde_json::from_str(data)?)
}

#[test]
fn job_states_match_the_handbook() -> Result<()> {
    let mut states = json!({});
    for path in [
        "success",
        "failure",
        "cancel",
        "early",
        "timeout",
        "stale",
        "restart",
        "interrupt",
        "decline",
        "skip",
    ] {
        let mut f = fleet();
        if path == "skip" {
            launch(
                &mut f,
                json!([
                    spec("a", json!({"device":"pc"})),
                    spec("b", json!({"device":"pc","needs":["a"]}))
                ]),
            )?;
        } else {
            f.set_seen("pc", 0);
            launch(
                &mut f,
                json!([spec("b", json!({"device":"pc","timeoutMinutes":1}))]),
            )?;
        }
        let id = job(&f, "b")["id"].as_str().unwrap().to_owned();
        let mut snap = |f: &Fleet, key: &str| {
            let resources = f.resources();
            let j = arr(&resources["jobs"])
                .iter()
                .find(|j| j["id"] == id)
                .unwrap();
            let t = f
                .job(&id)
                .unwrap()
                .state
                .execution
                .as_ref()
                .map(|e| e.ticket.revision);
            let state = json!([
                j["status"],
                j["desired"],
                j["observed"],
                j["stopPending"],
                t
            ]);
            if !states[key].is_null() {
                assert_eq!(states[key], state);
            }
            states[key] = state;
        };
        if path == "skip" {
            snap(&f, "waiting");
            finish(&mut f, "a", 1);
            snap(&f, "skip");
            continue;
        }
        snap(&f, "queue");
        f.set_seen("pc", now());
        f.place();
        snap(&f, "place");
        if path == "early" {
            f.cancel(&id)?;
            snap(&f, "early");
            continue;
        }
        let report = |f: &mut Fleet, t: &Value, r: Value| {
            heartbeat(
                f,
                "pc",
                json!({"executionVersion":1,"tickets":{(&id):t},"runs":{(&id):r}}),
            )["jobs"][0]["execution"]["ticket"]
                .clone()
        };
        let t0 = heartbeat(&mut f, "pc", json!({"executionVersion":1}))["jobs"][0]["execution"]
            ["ticket"]
            .clone();
        snap(&f, "offer");
        if path == "decline" {
            report(&mut f, &t0, json!({"incompatible":"preflight"}));
            snap(&f, "decline");
            continue;
        }
        let t1 = report(&mut f, &t0, json!({"prepared":true}));
        snap(&f, "ack");
        if path == "stale" {
            report(&mut f, &t0, json!({"exit":1}));
            snap(&f, "stale");
        }
        let t2 = report(&mut f, &t1, json!({"running":true}));
        snap(&f, "run");
        match path {
            "cancel" => {
                f.cancel(&id)?;
                snap(&f, "cancel");
                report(&mut f, &t2, json!({"exit":137}));
                snap(&f, "cancelled");
            }
            "timeout" => {
                f.set_seen("pc", 0);
                snap(&f, "lost");
                f.expire(now() + 61000)?;
                snap(&f, "timeout");
                report(&mut f, &t1, json!({"exit":0}));
                snap(&f, "old");
                report(&mut f, &t2, json!({"exit":137}));
                snap(&f, "stopped");
            }
            "restart" => {
                let mut data = stored(&f);
                data["nodes"] = json!({});
                f = Fleet::new(f.config.clone(), data)?;
                snap(&f, "restart");
                let t3 = report(&mut f, &t2, json!({"running":true}));
                snap(&f, "resume");
                report(&mut f, &t3, json!({"exit":0}));
                snap(&f, "done");
            }
            "interrupt" => {
                report(&mut f, &t2, json!({"error":"execution failed"}));
                snap(&f, "interrupt");
            }
            "failure" => {
                report(&mut f, &t2, json!({"exit":1}));
                snap(&f, "failure");
            }
            _ => {
                report(&mut f, &t2, json!({"exit":0}));
                snap(&f, "success");
            }
        }
    }
    assert_eq!(states, published("states")?);
    Ok(())
}

#[test]
fn service_states_match_the_handbook() -> Result<()> {
    let mut states = json!({});
    let mut snap = |f: &Fleet, key: &str| {
        let r = f.resources();
        let svc = &r["services"][0];
        states[key] = json!([
            svc["lifetime"],
            svc["status"],
            svc["reserved"] == true,
            svc["consumers"],
            r["volumes"][0]["status"]
        ]);
    };
    let mut f = fleet();
    let id = ready_volume(&mut f)?;
    let j = f.submit(&json!({"device":"pc","command":"true","ram":4,"cpu":1}))?;
    let intent = json!({"persistent":[persistent(&id,false,0.)]});
    heartbeat(&mut f, "pc", intent.clone());
    snap(&f, "pending");
    heartbeat(&mut f, "pc", json!({"runs":{(s(&j["id"])):{"exit":0}}}));
    heartbeat(&mut f, "pc", intent);
    snap(&f, "admit");
    let live = json!({"persistent":[persistent(&id,true,0.5)]});
    heartbeat(&mut f, "pc", live.clone());
    snap(&f, "app");
    heartbeat(&mut f, "pc", json!({}));
    snap(&f, "gap");
    heartbeat(&mut f, "pc", live);
    snap(&f, "rediscover");
    heartbeat(&mut f, "pc", json!({"persistent":[]}));
    snap(&f, "remove");
    let mut f = fleet();
    launch(&mut f, json!([consumer("a"), consumer("b")]))?;
    let offer = heartbeat(&mut f, "mac", json!({}));
    snap(&f, "request");
    let lease = s(&offer["leases"][0]["id"]);
    let report = json!({"serviceReports":{(lease):{"endpoint":endpoint()}}});
    heartbeat(&mut f, "mac", report);
    heartbeat(&mut f, "pc", json!({}));
    snap(&f, "share");
    finish(&mut f, "a", 0);
    snap(&f, "leave");
    finish(&mut f, "b", 0);
    snap(&f, "last");
    heartbeat(&mut f, "mac", json!({"serviceReports":{(lease):{}}}));
    snap(&f, "drain");
    heartbeat(&mut f, "mac", json!({"serviceReports":{}}));
    snap(&f, "release");
    assert_eq!(states, published("serviceStates")?);
    Ok(())
}
