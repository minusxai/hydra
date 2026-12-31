use super::*;
use crate::job::Status;

fn fleet(data: Value) -> Fleet {
    Fleet::new(
        json!({"a":{"cpu":8,"ram":16,"disk":128},"b":{"cpu":8,"ram":16,"disk":128}}),
        data,
    )
    .unwrap()
}
fn typed(row: Value) -> Job {
    Job::from_json(&row).unwrap()
}
fn job(i: i64) -> Value {
    json!({"id":format!("j{i}"),"name":format!("Session {i}"),"status":"succeeded","device":"a",
           "created":i,"started":i+2,"ended":i+3,"log":"line\n".repeat(200)})
}

#[test]
fn archive_survives_pruning_restarts_and_paging() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("checkpoint.db");
    let mut store = Store::open(path.to_str().unwrap())?;
    let mut f = fleet(store.restore()?);
    for n in (1..=410).rev() {
        let mut j = job(n);
        if n % 2 == 1 {
            j["workflow"] = format!("w{n}").into();
            f.data_mut()["workflows"]
                .as_array_mut()
                .unwrap()
                .push(json!({
                    "id":j["workflow"],"created":n,"ended":n+3,"jobs":[j["id"]],"status":"succeeded"
                }));
        }
        f.jobs_mut().push(typed(j));
    }
    store.persist(&mut f, None)?;
    assert_eq!(f.jobs().len(), 300);
    assert!(!store.last.as_ref().unwrap().contains("line"));
    drop(store);
    let mut store = Store::open(path.to_str().unwrap())?;
    let mut f = fleet(store.restore()?);
    assert_eq!(f.jobs()[0].to_json(), job(410));
    store.persist(&mut f, None)?;
    let mut ids = Vec::new();
    let mut before = Value::Null;
    loop {
        let page = store.query(&json!({"kind":"jobs","before":before}))?;
        for row in items(&page["items"]) {
            assert!(row.get("log").is_none());
            ids.push(row["id"].clone());
        }
        if before.is_null() {
            f.insert_job(typed(job(411)));
            store.persist(&mut f, None)?;
        }
        before = page["next"].clone();
        if before.is_null() {
            break;
        }
    }
    assert_eq!(
        ids,
        (1..=410)
            .rev()
            .map(|i| job(i)["id"].clone())
            .collect::<Vec<_>>()
    );
    let run = store.query(&json!({"kind":"workflows","id":"w1"}))?;
    assert_eq!(run["jobs"][0]["log"], job(1)["log"]);
    assert_eq!(
        store.query(&json!({"kind":"jobs","q":"sEsSiOn 408"}))?["items"][0]["id"],
        "j408"
    );
    assert_eq!(
        store.query(&json!({"kind":"jobs","q":"%"}))?["items"],
        json!([])
    );
    for invalid in [
        json!({"kind":"jobs","before":-1}),
        json!({"kind":"jobs","q":{}}),
        json!({"kind":"bogus"}),
        json!({"kind":"jobs","id":"missing"}),
    ] {
        assert!(store.query(&invalid).is_err())
    }
    store
        .db
        .execute("DELETE FROM history WHERE id='j411'", [])?;
    let left = store.restore()?;
    assert_eq!(
        items(&left["jobs"]).len(),
        f.jobs().len() - 1,
        "only the lost job is missing"
    );
    Ok(())
}

#[test]
fn samples_and_receipts_belong_to_the_assigned_device() -> Result<()> {
    let mut store = Store::open(":memory:")?;
    let mut f = fleet(store.restore()?);
    f.insert_job(typed(json!({"id":"one","status":"running","device":"a","created":1,"started":2,"limit":2,"borrowed":1})));
    for n in 1..=245 {
        let telemetry = json!({"cpuPct":13.5,"sampledAt":n,"readBytes":-2,"private":"ignored"});
        let report = json!({"telemetry":telemetry,"runs":{"one":{"telemetry":telemetry}}});
        store.persist(&mut f, Some(("a", &report)))?;
        if n == 1 {
            store.persist(&mut f, Some(("a", &report)))?;
            store.persist(&mut f, Some(("b", &report)))?;
        }
    }
    let page = store.query(&json!({"kind":"samples","id":"one"}))?;
    let older = store.query(&json!({"kind":"samples","id":"one","before":page["next"]}))?;
    assert_eq!(older["next"], Value::Null);
    let mut readings = Vec::new();
    for point in items(&page["items"]).iter().chain(items(&older["items"])) {
        assert_eq!(point["cpuPct"], 13.5);
        assert!(point.get("private").is_none() && point.get("readBytes").is_none());
        readings.push(point["sampledAt"].as_i64().unwrap());
    }
    assert_eq!(readings, (1..=245).rev().collect::<Vec<_>>());
    let hosts = store.query(&json!({"kind":"devices","id":"a"}))?;
    assert_eq!(hosts["items"][0]["cpuPct"], 13.5);
    f.jobs_mut()[0].end(Status::Succeeded, 900);
    store.persist(&mut f, None)?;
    f.jobs_mut().clear();
    let receipt = json!({"cleaned":{"one":32}});
    let detail = json!({"kind":"jobs","id":"one"});
    store.persist(&mut f, Some(("b", &receipt)))?;
    assert!(store.query(&detail)?["item"]["telemetry"].is_null());
    store.persist(&mut f, Some(("a", &receipt)))?;
    let stored = store.query(&detail)?;
    assert_eq!(stored["item"]["telemetry"]["cleanupMs"], 32);
    assert_eq!(stored["item"]["events"][0]["status"], "running");
    assert_eq!(stored["item"]["events"][1]["status"], "succeeded");
    Ok(())
}

#[test]
fn a_late_result_is_replayed_in_the_order_jobs_ended_and_counted_once() -> Result<()> {
    let mut s = Store::open(":memory:")?;
    let done = |id: &str, ended: i64| {
        typed(
            json!({"id":id,"started":1,"ended":ended,"device":"a","status":"succeeded",
            "allocation":{"profile":"lane"}}),
        )
    };
    let mut f = fleet(s.restore()?);
    f.jobs_mut().push(done("new", 5001));
    s.persist(&mut f, None)?;
    assert_eq!(f.learning()["lane"]["runtime"], 5000);
    f.jobs_mut().push(done("old", 1001));
    for _ in 0..2 {
        s.persist(&mut f, None)?;
        assert_eq!(f.learning()["lane"]["samples"], 2);
        // Seen in order, the longer run comes last and pulls the estimate up from 1000.
        assert_eq!(f.learning()["lane"]["runtime"], 2000);
        f = fleet(s.restore()?);
    }
    Ok(())
}

#[test]
fn old_readings_make_room_for_new_ones() -> Result<()> {
    let mut store = Store::open(":memory:")?;
    let mut f = fleet(store.restore()?);
    store.persist(
        &mut f,
        Some(("a", &json!({"telemetry":{"cpuPct":1,"sampledAt":1}}))),
    )?;
    store.db.execute(
        "INSERT INTO measurements(seq,kind,id,body) SELECT ?,'devices','gone',body FROM measurements",
        [archive::MEASUREMENT_BLOCKS + 1],
    )?;
    store.persist(
        &mut f,
        Some(("b", &json!({"telemetry":{"cpuPct":1,"sampledAt":2}}))),
    )?;
    let left = |id: &str| -> Result<i64> {
        Ok(store
            .db
            .query_row("SELECT count(*) FROM measurements WHERE id=?", [id], |r| {
                r.get(0)
            })?)
    };
    assert_eq!((left("a")?, left("gone")?, left("b")?), (0, 1, 1));
    Ok(())
}

#[test]
fn checkpoint_failure_rolls_back_learning_archive_and_in_memory_markers() -> Result<()> {
    let mut store = Store::open(":memory:")?;
    let mut f = fleet(store.restore()?);
    store.persist(&mut f, None)?;
    f.insert_job(typed(json!({"id":"j","status":"succeeded","device":"a","started":1,"ended":6001,"offeredAt":101,"allocation":{"profile":"lane"}})));
    store.db.execute_batch(
        "CREATE TRIGGER fail BEFORE INSERT ON fleet BEGIN SELECT RAISE(ABORT, 'test'); END",
    )?;
    assert!(store.persist(&mut f, None).is_err());
    assert!(f.learning().is_empty());
    assert!(!f.jobs()[0].output.learned);
    assert_eq!(store.query(&json!({"kind":"jobs"}))?["items"], json!([]));
    store.db.execute_batch("DROP TRIGGER fail")?;
    store.persist(&mut f, None)?;
    assert_eq!(f.learning()["lane"]["runtime"], 5900);
    assert_eq!(f.learning()["lane"]["wait"], 100);
    assert_eq!(f.learning()["lane"]["samples"], 1);
    assert!(f.jobs()[0].output.learned);
    Ok(())
}

#[test]
fn reads_a_checkpoint_and_archive_written_by_the_first_hub() -> Result<()> {
    // The live database still holds rows like this one.
    let blob = hex::decode(concat!(
        "1D8D410AC2301000FF32E7BD28EA616FFEC02FC4CD5203258174530AE2DFA5B90D",
        "C3C07C2919A5AD1921FB5ECC511282754FE119BD085BA43EF92A78CDD3DE053FDC",
        "4694569FDD3E28C7E3C68C636C28DB30733F6BA1A628BBBF3A1A7DB8B0B6E5FCBC8DDF1F"
    ))?;
    let mut store = Store::open(":memory:")?;
    store.db.execute(
        "INSERT INTO history(kind,id,body) VALUES('jobs','old',?)",
        [blob],
    )?;
    store.db.execute(
        "INSERT INTO fleet VALUES(1,?)",
        [r#"{"jobs":[{"archived":true,"id":"old"}],"workflows":[],"workspaces":[],"nodes":{}}"#],
    )?;
    let mut f = fleet(store.restore()?);
    assert_eq!(f.jobs()[0].output.log.as_deref(), Some("abc"));
    store.persist(&mut f, None)?;
    Ok(())
}

#[test]
fn failed_provider_checkpoint_never_leaves_dispatch_intent_in_memory() -> Result<()> {
    let mut hub = crate::Hub::open(json!({"db":":memory:","devices":{}}))?;
    hub.store.db.execute_batch(
        "CREATE TRIGGER fail BEFORE INSERT ON fleet BEGIN SELECT RAISE(ABORT, 'test'); END",
    )?;
    let result = hub.edit_fleet(|fleet| {
        fleet.insert_job(typed(
            json!({"id":"dispatch","status":"running","device":"github","delivered":true}),
        ));
        Ok(())
    });
    assert!(result.is_err());
    assert!(hub.fleet.job("dispatch").is_none());
    Ok(())
}

#[test]
fn confirmed_late_stop_survives_a_second_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config =
        json!({"devices":{"a":{"cpu":2,"ram":2,"disk":2}},"db":dir.path().join("state.db")});
    let mut hub = crate::Hub::open(config.clone())?;
    let report = |h: &mut crate::Hub, b: Value| h.apply("report", json!({"id":"a","body":b}));
    report(&mut hub, json!({"executionVersion":1}))?;
    let job = hub.apply("submit", json!({"command":"true","device":"a"}))?;
    let id = job["id"].as_str().unwrap();
    let offer = report(&mut hub, json!({"executionVersion":1}))?;
    let ticket = &offer["jobs"][0]["execution"]["ticket"];
    assert!(ticket.is_object());
    hub.apply("cancel", json!({"id":id}))?;
    hub.fleet.set_seen("a", 0);
    hub.apply("expire", json!({}))?;
    drop(hub);
    let mut hub = crate::Hub::open(config.clone())?;
    let stop = report(&mut hub, json!({"executionVersion":1}))?;
    assert_eq!(stop["jobs"][0]["status"], "cancelling");
    let ack = json!({"executionVersion":1,"tickets":{(id):ticket},"runs":{(id):{"exit":137}}});
    hub.store.db.execute_batch(
        "CREATE TRIGGER fail BEFORE INSERT ON fleet BEGIN SELECT RAISE(ABORT, 'test'); END",
    )?;
    assert!(report(&mut hub, ack.clone()).is_err());
    assert_eq!(hub.fleet.resources()["jobs"][0]["stopPending"], true);
    hub.store.db.execute_batch("DROP TRIGGER fail")?;
    report(&mut hub, ack)?;
    assert_eq!(hub.fleet.resources()["jobs"][0]["observed"], "exited");
    drop(hub);
    let hub = crate::Hub::open(config)?;
    let resources = hub.fleet.resources();
    let restored = &resources["jobs"][0];
    assert_eq!(restored["status"], "cancelled");
    assert_eq!(restored["stopPending"], false);
    assert_eq!(restored["observed"], "exited");
    Ok(())
}

#[test]
fn persistent_grant_rolls_back_and_survives_restart_without_stale_readiness() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config =
        json!({"devices":{"a":{"cpu":4,"ram":5,"disk":20}},"db":dir.path().join("state.db")});
    let mut h = crate::Hub::open(config.clone())?;
    let report = |hub: &mut crate::Hub, mut body: Value| {
        body["volumeVersion"] = json!(1);
        hub.apply("report", json!({"id":"a","body":body}))
    };
    report(&mut h, json!({"persistent":[]}))?;
    let volume = h.apply("create", json!({"name":"work","device":"a","disk":6}))?;
    let id = volume["id"].as_str().unwrap();
    let ready = json!({"volumes":{(id):{"ready":true}}});
    report(&mut h, ready.clone())?;
    let storage_only = h.fleet.resources();
    assert_eq!(
        storage_only["nodes"][0]["available"],
        json!({"cpu":4,"ram":5,"disk":14})
    );

    let container = "a".repeat(64);
    let scan = |online| {
        json!({"volumes":ready["volumes"], "persistent":[{
            "id":container,"volume":id,"name":"app","cpu":1,"ram":2,"state":if online {"running"} else {"created"},"usage":0.25
        }]})
    };
    let abort = "CREATE TRIGGER fail BEFORE INSERT ON fleet BEGIN SELECT RAISE(ABORT,'test'); END";
    h.store.db.execute_batch(abort)?;
    assert!(report(&mut h, scan(false)).is_err());
    let rejected = h.fleet.resources();
    assert_eq!(rejected["services"], json!([]));
    assert_eq!(
        rejected["nodes"][0]["available"],
        storage_only["nodes"][0]["available"]
    );
    h.store.db.execute_batch("DROP TRIGGER fail")?;
    let offer = report(&mut h, scan(false))?;
    assert_eq!(offer["persistent"], json!([container]));
    assert_eq!(h.fleet.resources()["services"][0]["status"], "starting");
    report(&mut h, scan(true))?;
    let before = h.fleet.resources();
    assert_eq!(before["services"][0]["status"], "ready");
    assert_eq!(
        before["nodes"][0]["available"],
        json!({"cpu":3,"ram":3,"disk":14})
    );
    assert_eq!(before["volumes"], storage_only["volumes"]);

    h.store.db.execute_batch(abort)?;
    assert!(report(&mut h, json!({"persistent":[]})).is_err());
    assert_eq!(h.fleet.resources()["services"], before["services"]);
    h.store.db.execute_batch("DROP TRIGGER fail")?;
    drop(h);
    let mut h = crate::Hub::open(config)?;
    let restored = h.fleet.resources();
    assert_eq!(restored["volumes"], before["volumes"]);
    assert_eq!(restored["services"][0]["status"], "unavailable");
    assert_eq!(restored["nodes"][0]["online"], false);
    // A heartbeat may arrive before Docker has finished scanning the node.
    let incomplete = report(&mut h, ready.clone())?;
    assert_eq!(incomplete["persistent"], json!([]));
    let stale = h.fleet.resources();
    assert_eq!(stale["services"][0]["status"], "unavailable");
    assert_eq!(
        stale["nodes"][0]["available"],
        before["nodes"][0]["available"]
    );
    assert!(h.apply("remove", json!({"id":id})).is_err());
    report(&mut h, scan(true))?;
    assert_eq!(h.fleet.resources()["services"], before["services"]);
    report(&mut h, json!({"persistent":[]}))?;
    let stopped = h.fleet.resources();
    assert_eq!(stopped["services"], json!([]));
    assert_eq!(
        stopped["nodes"][0]["available"],
        storage_only["nodes"][0]["available"]
    );
    Ok(())
}

#[test]
fn old_checkpoint_splits_files_from_compute_and_preserves_mounted_jobs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let config = json!({"devices":{"a":{"cpu":8,"ram":8,"disk":20}},"db":path});
    let volume = "99b37dfc-59d2-4a1b-84a2-460cf2821862";
    let old = json!({
        "nodes":{}, "workflows":[], "serviceLeases":null,
        "workspaces":[{
            "id":volume,"name":"work","device":"a","status":"ready",
            "cpu":5,"ram":6,"disk":9,"used":0.25,"commandUse":0,
            "service":{"name":"app","cpu":2,"ram":3,"online":true,"usage":0.25}
        }],
        "jobs":[{"id":"mounted","status":"queued","device":"a","workspace":volume,
                 "cpu":3,"ram":3,"command":"true","created":1}]
    });
    let store = Store::open(path.to_str().unwrap())?;
    store
        .db
        .execute("INSERT INTO fleet VALUES(1,?)", [old.to_string()])?;
    store.db.execute(
        "INSERT INTO history(kind,id,body) VALUES('jobs','previous',?)",
        [packed(
            &json!({"id":"previous","status":"succeeded","workspace":volume}),
        )?],
    )?;
    let archived = archive::lookup(&store.db, "jobs", "previous")?.unwrap();
    assert_eq!(archived["volume"], volume);
    assert!(archived.get("workspace").is_none());
    drop(store);

    // The first open writes the canonical format. The next must read it
    // without charging the old workspace budget or duplicating the service.
    for _ in 0..2 {
        let h = crate::Hub::open(config.clone())?;
        let raw: String = h
            .store
            .db
            .query_row("SELECT body FROM fleet WHERE id=1", [], |r| r.get(0))?;
        let stored: Value = serde_json::from_str(&raw)?;
        assert!(stored.get("workspaces").is_none());
        assert!(stored.get("serviceLeases").is_none());
        assert_eq!(
            stored["volumes"],
            json!([{
                "id":volume,"name":"work","device":"a","status":"ready","disk":9
            }])
        );
        assert_eq!(stored["jobs"][0]["volume"], volume);
        assert!(stored["jobs"][0].get("workspace").is_none());
        let inventory = h.fleet.resources();
        assert_eq!(inventory["jobs"][0]["volume"], volume);
        assert_eq!(items(&inventory["services"]).len(), 1);
        let app = &inventory["services"][0];
        assert_eq!(app["lifetime"], "persistent");
        assert_eq!(app["volume"], volume);
        assert_eq!(app["status"], "unavailable");
        assert_eq!(
            inventory["nodes"][0]["available"],
            json!({"cpu":6,"ram":5,"disk":11})
        );
    }

    let mut h = crate::Hub::open(config)?;
    // The old checkpoint has no Docker ID. The disk must remain protected,
    // but there is no identity to which a start can be granted yet.
    let first = h.apply(
        "report",
        json!({"id":"a","body":{"volumeVersion":1,"volumes":{(volume):{"ready":true}}}}),
    )?;
    assert_eq!(first["persistent"], json!([]));
    assert_eq!(h.fleet.resources()["services"][0]["status"], "unavailable");
    let container = "b".repeat(64);
    let offer = h.apply(
        "report",
        json!({"id":"a","body":{
            "volumeVersion":1,"volumes":{(volume):{"ready":true}},
            "persistent":[{"id":container,"volume":volume,"name":"app","cpu":2,"ram":3,
                           "state":"running","usage":0.25}]
        }}),
    )?;
    assert_eq!(offer["persistent"], json!([]));
    let discovered = h.fleet.resources();
    assert_eq!(items(&discovered["services"]).len(), 1);
    assert_eq!(discovered["services"][0]["id"], container);
    assert_eq!(discovered["services"][0]["status"], "ready");
    Ok(())
}
