// Exercise the actual Docker context only when an operator explicitly supplies it.
use super::*;
#[cfg(unix)]
use crate::cache_scope;

fn job() -> Value {
    json!({"id":Uuid::new_v4().to_string(),"workflow":Uuid::new_v4().to_string(),"os":"linux","status":"running","command":"true"})
}

#[test]
fn mounts_are_granted_and_disjoint() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cfg = json!({"volumes":{"x":dir.path()},"writableVolumes":[]});
    let args = source::docker_mounts(&cfg, &json!(["x:/data:ro"]))?;
    assert!(args[1].ends_with(",target=/data,readonly"));
    assert!(mounts(&cfg, &json!(["x:/Volumes/Repo:ro"]), true).is_ok());
    for spec in [
        json!(["x:/data:rw"]),
        json!(["other:/data:ro"]),
        json!(["x:/etc/ssh:ro"]),
        json!(["x:/work:ro"]),
        json!(["x:/data:ro", "x:/data/cache:ro"]),
        json!(["x:/tmp/../user:ro"]),
    ] {
        assert!(mounts(&cfg, &spec, false).is_err());
    }
    Ok(())
}

fn secret_job(dir: &std::path::Path) -> (Value, Value) {
    let cfg = json!({"node":"fixture","root":dir,"repositories":[{"root":dir,"id":1,"repo":"example/project","gh":dir.join("gh"),"git":dir.join("git"),
        "secretJobs":[{"workflow":"ci","job":"publish","files":{"MY_TOKEN":dir.join("secret")}}]}]});
    let mut j = job();
    j.as_object_mut().unwrap().extend(json!({"event":"push","repo":"example/project","sourceId":1,"checkout":true,"localOnly":true,
        "sha":"a".repeat(40),"key":"publish","workflowPath":"ci","secrets":["MY_TOKEN"]}).as_object().unwrap().clone());
    (cfg, j)
}
#[test]
fn grants_are_opaque_and_reject_untrusted_jobs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (cfg, j) = secret_job(tmp.path());
    let cap = capabilities(&cfg);
    assert_eq!(cap["sourceIds"], json!([1]));
    assert_eq!(
        cap["secretJobs"][0],
        digest(&json!([1, "example/project", "ci", "publish", "MY_TOKEN"]))
    );
    let (net, args, _) = source::secret_runtime(&cfg, &j)?;
    assert_eq!(net, "none");
    assert!(args.contains(&"--log-driver=none".to_string()));
    for (key, val) in [
        ("event", json!("pull_request")),
        ("workflowPath", json!("other")),
        ("key", json!("invalid")),
        ("localOnly", json!(false)),
        ("caches", json!([{}])),
        ("services", json!({"model":{}})),
        ("checkout", json!(false)),
        ("secrets", json!(["OTHER"])),
        ("secrets", json!(["MY_TOKEN", "MY_TOKEN"])),
    ] {
        let mut blocked = j.clone();
        blocked[key] = val;
        assert!(source::secret_runtime(&cfg, &blocked).is_err(), "{key}");
    }
    Ok(())
}

#[cfg(unix)]
fn git_fixture(path: &std::path::Path) -> Result<(Value, Value)> {
    use std::os::unix::fs::PermissionsExt;
    let (cfg, mut j) = secret_job(path);
    j.as_object_mut().unwrap().remove("secrets");
    let git = |args: &[&str]| -> Result<String> {
        let out = Command::new("git").current_dir(path).args(args).output()?;
        ensure!(out.status.success(), "fixture setup");
        Ok(String::from_utf8(out.stdout)?.trim().into())
    };
    git(&["init", "-q", "--initial-branch=main"])?;
    fs::write(path.join("input"), "hello")?;
    git(&["add", "input"])?;
    git(&[
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.org",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "fixture",
    ])?;
    j["sha"] = json!(git(&["rev-parse", "HEAD"])?);
    let shim = path.join("git");
    fs::write(
        &shim,
        r#"#!/bin/sh
exec git -c "url.$(dirname "$0")/.git.insteadOf=https://github.com/example/project.git" "$@"
"#,
    )?;
    fs::set_permissions(shim, fs::Permissions::from_mode(0o700))?;
    Ok((cfg, j))
}

#[test]
#[cfg(unix)]
fn only_verified_source_is_archived() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (cfg, mut j) = git_fixture(tmp.path())?;
    let staged = stage_guest(&cfg, &j)?;
    let mut archive = tar::Archive::new(fs::File::open(staged.path().join("source.tar"))?);
    let entries = archive
        .entries()?
        .map(|e| e.unwrap().path().unwrap().to_path_buf())
        .collect::<Vec<_>>();
    assert_eq!(entries, vec![std::path::PathBuf::from("input")]);
    j["sha"] = json!("f".repeat(40));
    assert!(stage_guest(&cfg, &j).is_err());
    Ok(())
}

#[test]
#[cfg(unix)]
fn a_pull_request_names_the_files_it_changes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (cfg, mut j) = git_fixture(tmp.path())?;
    let git = |args: &str| -> Result<String> {
        let out = Command::new("git")
            .current_dir(tmp.path())
            .args(["-c", "user.name=test", "-c", "user.email=test@example.org"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args.split(' '))
            .output()?;
        ensure!(out.status.success(), "fixture setup: {args}");
        Ok(String::from_utf8(out.stdout)?.trim().into())
    };
    let changed = |j: &Value| -> Result<Option<String>> {
        let revision = verified_revision(source::repository(&cfg, j)?, j)?;
        source::changed_files(&cfg, j, &revision)
    };
    assert_eq!(changed(&j)?, None, "a push has no list");
    // The branch renames a file. Main moves on, which is not the branch's change.
    git("switch -qc topic")?;
    git("mv input renamed")?;
    git("commit -qm topic")?;
    git("switch -q main")?;
    fs::write(tmp.path().join("other"), "x")?;
    git("add other")?;
    git("commit -qm main")?;
    j["event"] = json!("pull_request");
    j["number"] = json!(7);
    j["base"] = json!(git("rev-parse main")?);
    j["sha"] = json!(git("rev-parse topic")?);
    git("switch -q --detach")?;
    git("merge -q --no-ff -m merge topic")?;
    j["merge"] = json!(git("rev-parse HEAD")?);
    git("update-ref refs/pull/7/merge HEAD")?;
    assert_eq!(changed(&j)?.as_deref(), Some("input\nrenamed"));
    Ok(())
}

#[cfg(unix)]
fn config(mut cfg: Value) -> Value {
    cfg["docker"] = json!("docker");
    cfg["args"] = json!(["--context", std::env::var("HYDRA_TEST_DOCKER").unwrap()]);
    cfg
}
#[cfg(unix)]
fn run(cfg: &Value, prep: &Prepared, script: &str) -> Result<()> {
    let mut cmd = docker_command(cfg);
    cmd.args([
        "run",
        "--rm",
        "--read-only",
        "--cap-drop=ALL",
        "--user",
        "1000:1000",
        "-w",
        "/work",
        "--network",
        s(&prep.value["network"]),
    ])
    .args(arr(&prep.value["mount"]).iter().map(s))
    .args([IMAGE, "sh", "-ec", script]);
    ensure!(
        command(&mut cmd, None, 30)?.status.success(),
        "Output mismatch"
    );
    Ok(())
}
// A stand-in engine so restores and saves run without Docker. Volumes are files.
// Every copy is logged as ACTION SNAPSHOT.
#[cfg(unix)]
const ENGINE: &str = r#"#!/bin/sh
root=$(dirname "$0")
case "$1 $2" in
"volume ls") ls "$root/volumes" ;;
"volume create") for v; do :; done; : > "$root/volumes/$v" ;;
"volume rm") rm "$root/volumes/$3" ;;
*)
    action=
    for a; do
        case "$a" in
        hydra-cache-*:/snapshot:*) snapshot=${a%%:*} ;;
        init|restore|save) action=$a ;;
        esac
    done
    [ "$action" = init ] || echo "$action $snapshot" >> "$root/log"
    echo 10 ;;
esac
"#;

#[cfg(unix)]
fn fake_engine(root: &std::path::Path) -> Result<Value> {
    use std::os::unix::fs::PermissionsExt;
    let engine = root.join("docker");
    fs::write(&engine, ENGINE)?;
    fs::set_permissions(&engine, fs::Permissions::from_mode(0o700))?;
    fs::create_dir(root.join("volumes"))?;
    Ok(json!({"root":root,"node":"fixture","docker":engine,"args":[]}))
}

#[test]
#[cfg(unix)]
fn cache_scratch_survives_until_stop_acknowledgement() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let cfg = fake_engine(tmp.path())?;
    let id = Uuid::new_v4().to_string();
    let entry_id = Uuid::new_v4().to_string();
    fs::write(
        tmp.path().join(format!("volumes/hydra-cache-{entry_id}")),
        "",
    )?;
    fs::write(
        tmp.path().join("cache-index.json"),
        json!({
            "entries": [{
                "id": entry_id,
                "scope": "manual/linux/x64",
                "key": "v1",
                "paths": ["lib"],
                "bytes": 10,
                "hits": 0,
                "created": 1,
                "lastUsed": 1,
                "users": [id],
            }],
            "hits": 0,
            "misses": 0,
            "evictions": 0,
        })
        .to_string(),
    )?;
    let scratch = tmp
        .path()
        .join(format!("volumes/hydra-scratch-{id}-{}", Uuid::new_v4()));
    let stale_scratch = tmp.path().join(format!(
        "volumes/hydra-scratch-{}-{}",
        Uuid::new_v4(),
        Uuid::new_v4()
    ));
    fs::write(&scratch, "")?;
    fs::write(&stale_scratch, "")?;
    let manager = Services::new(&cfg)?;
    let ctx = &manager.ctx;
    let mut guard = ctx.cache.lock().unwrap();
    let store = guard.as_mut().unwrap();
    // A stop-only offer can outlive the job record and omits the cache spec.
    let stop = json!({"id":id,"status":"cancelling"});
    store.maintain(ctx, &[stop], &Value::Null)?;
    assert!(scratch.exists());
    assert!(!stale_scratch.exists());
    let report = store.report();
    assert_eq!(arr(&report["entries"]).len(), 1);
    assert_eq!(report["entries"][0]["id"], entry_id);
    assert_eq!(report["entries"][0]["busy"], true);
    store.maintain(ctx, &[], &Value::Null)?;
    assert!(!scratch.exists());
    let report = store.report();
    assert_eq!(arr(&report["entries"]).len(), 1);
    assert_eq!(report["entries"][0]["id"], entry_id);
    assert_eq!(report["entries"][0]["busy"], false);
    Ok(())
}

#[test]
#[cfg(unix)]
fn revision_keys_save_every_push_and_keep_the_newest_of_each_template() -> Result<()> {
    const MAIN: &str = "example/project#7/main/linux/x64";
    let tmp = tempfile::tempdir()?;
    let cfg = fake_engine(tmp.path())?;
    let entry = |scope: &str, template: &str, key: String, age: i64| {
        let id = Uuid::new_v4().to_string();
        fs::write(tmp.path().join(format!("volumes/hydra-cache-{id}")), "").unwrap();
        json!({"id":id,"scope":scope,"key":key,"template":template,"paths":["lib"],"bytes":10,
            "hits":0,"created":age,"lastUsed":age,"users":[]})
    };
    // Two idle snapshots, each the only one of its kind, are the oldest here.
    let mut stored = vec![
        entry(
            "example/other#8/main/linux/x64",
            "lib-v1",
            "lib-v1".into(),
            1,
        ),
        entry(MAIN, "tools-v1", "tools-v1".into(), 2),
    ];
    let template = cache_scope::REVISION;
    for i in 0..254 {
        stored.push(entry(MAIN, template, format!("{i:040x}"), 10 + i));
    }
    fs::write(
        tmp.path().join("cache-index.json"),
        json!({"entries":stored,"hits":0,"misses":0,"evictions":0}).to_string(),
    )?;
    let manager = Services::new(&cfg)?;
    let ctx = &manager.ctx;
    let build = |event: &str, scope: &str, revision: String| {
        let mut j = job();
        j["cacheScope"] = json!(scope);
        j["checkout"] = json!(true);
        j["event"] = json!(event);
        j["sha"] = json!(revision);
        j["merge"] = json!(revision);
        j["caches"] = json!([{"key":template,"paths":["lib"],"restoreKeys":["0"]}]);
        j
    };
    let mut guard = ctx.cache.lock().unwrap();
    let store = guard.as_mut().unwrap();
    // A PR borrows main's newest snapshot and holds it while main moves on.
    let pr = build(
        "pull_request",
        "example/project#7/pr-1/linux/x64",
        "f".repeat(40),
    );
    let policy = json!({"budgetBytes":10_000});
    *ctx.current.lock().unwrap() = json!({"jobs":[pr]});
    store.maintain(ctx, std::slice::from_ref(&pr), &policy)?;
    let mut borrowed = store.restore(ctx, &pr, Some("work".into()))?;
    assert_eq!(borrowed.results[0]["hit"], "partial");
    let held = stored[255]["id"].clone();
    let keys = |store: &cache::Store| -> Vec<String> {
        arr(&store.report()["entries"])
            .iter()
            .map(|e| s(&e["key"]).to_owned())
            .collect()
    };
    let push = |store: &mut cache::Store, i: usize| -> Result<()> {
        let j = build("push", MAIN, format!("{i:040x}"));
        *ctx.current.lock().unwrap() = json!({"jobs":[pr,j]});
        let mut c = store.restore(ctx, &j, Some("work".into()))?;
        assert_eq!(c.results[0]["hit"], "partial");
        store.finish(ctx, &j, &mut c, 0)?;
        assert_eq!(c.results[0]["saved"], true);
        // The same revision again is an exact hit and stores nothing.
        let mut again = store.restore(ctx, &j, Some("work".into()))?;
        assert_eq!(again.results[0]["hit"], "exact");
        store.finish(ctx, &j, &mut again, 0)?;
        assert_eq!(again.results[0]["saved"], false);
        Ok(())
    };
    // At the entry limit each push replaces the oldest superseded snapshot.
    push(store, 1000)?;
    let left = keys(store);
    assert_eq!(left.len(), 256);
    assert!(!left.contains(&format!("{:040x}", 0)));
    assert!(left.contains(&format!("{:040x}", 1)));
    assert_eq!(left[..2], ["lib-v1", "tools-v1"]);
    // With room for four, the held snapshot and the newest of each kind remain.
    store.maintain(ctx, std::slice::from_ref(&pr), &json!({"budgetBytes":40}))?;
    push(store, 1001)?;
    let report = store.report();
    let left = arr(&report["entries"]);
    assert_eq!(left.len(), 4);
    assert_eq!(left[2]["id"], held);
    assert_eq!(left[2]["busy"], true);
    assert_eq!(
        keys(store),
        [
            "lib-v1".into(),
            "tools-v1".into(),
            s(&stored[255]["key"]).into(),
            format!("{:040x}", 1001)
        ]
    );
    // Released, the superseded one makes room for the PR's own first snapshot.
    store.finish(ctx, &pr, &mut borrowed, 0)?;
    assert_eq!(borrowed.results[0]["saved"], true);
    assert_eq!(
        keys(store),
        [
            "lib-v1".into(),
            "tools-v1".into(),
            format!("{:040x}", 1001),
            "f".repeat(40)
        ]
    );
    // Without a verified revision the key cannot be resolved.
    let mut manual = pr.clone();
    manual["event"] = json!("workflow_dispatch");
    assert!(store.restore(ctx, &manual, Some("work".into())).is_err());
    Ok(())
}

#[test]
#[cfg(unix)]
fn pull_requests_borrow_mains_snapshots_without_changing_them() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let cfg = fake_engine(tmp.path())?;
    let (main, pr, sibling) = (
        "example/project#7/main/linux/x64",
        "example/project#7/pr-1/linux/x64",
        "example/project#7/pr-2/linux/x64",
    );
    // Restores, then finishes with success. Returns the hit, scope and age read.
    let run = |entries: &[(&str, &str, i64)], scope: &str| -> Result<(Value, Value, Value)> {
        let _ = fs::remove_file(tmp.path().join("log"));
        let stored: Vec<_> = entries
            .iter()
            .map(|(scope, key, created)| {
                let id = Uuid::new_v4().to_string();
                fs::write(tmp.path().join(format!("volumes/hydra-cache-{id}")), "").unwrap();
                json!({"id":id,"scope":scope,"key":key,"paths":["lib"],"bytes":10,"hits":0,
                    "created":created,"lastUsed":created,"users":[]})
            })
            .collect();
        // The persisted format predates this rule and has no new fields.
        fs::write(
            tmp.path().join("cache-index.json"),
            json!({"entries":stored,"hits":0,"misses":0,"evictions":0}).to_string(),
        )?;
        let manager = Services::new(&cfg)?;
        let ctx = &manager.ctx;
        let mut j = job();
        j["cacheScope"] = json!(scope);
        j["caches"] = json!([{"key":"v2","paths":["lib"],"restoreKeys":["v","w"]}]);
        *ctx.current.lock().unwrap() = json!({"jobs":[j]});
        let mut restored = ctx.prepare(&j)?.cached.unwrap();
        let log = fs::read_to_string(tmp.path().join("log")).unwrap_or_default();
        let read = stored
            .iter()
            .find(|e| log.contains(&format!("restore hydra-cache-{}", s(&e["id"]))))
            .cloned()
            .unwrap_or_default();
        let hit = restored.results[0]["hit"].clone();
        // Neither a shrunken budget nor a removal request may take a borrowed entry.
        *ctx.current.lock().unwrap() = json!({"jobs":[j],"cachePolicy":{"budgetBytes":1,
            "command":{"id":"clear","entry":read["id"]}}});
        if !read.is_null() {
            ctx.sweep()?;
            let mut store = ctx.cache.lock().unwrap();
            let report = store.as_mut().unwrap().report();
            // Every idle entry was evicted to fit. Only the borrowed one survives.
            assert_eq!(arr(&report["entries"]).len(), 1);
            assert_eq!(report["entries"][0]["id"], read["id"]);
            assert_eq!(report["entries"][0]["busy"], true);
            assert!(s(&report["error"]).starts_with("Cache in use."));
        }
        *ctx.current.lock().unwrap() = json!({"jobs":[j],"cachePolicy":{"budgetBytes":1000}});
        ctx.sweep()?;
        let mut store = ctx.cache.lock().unwrap();
        let store = store.as_mut().unwrap();
        store.finish(ctx, &j, &mut restored, 0)?;
        let entries = store.report()["entries"].clone();
        let saved = restored.results[0]["saved"] == true;
        assert_eq!(saved, hit != "exact");
        if !read.is_null() {
            for field in ["scope", "key", "paths", "bytes", "created"] {
                assert_eq!(entries[0][field], read[field]);
            }
            assert_eq!(entries[0]["busy"], false);
        }
        let added: Vec<_> = arr(&entries)
            .iter()
            .filter(|e| !stored.iter().any(|old| old["id"] == e["id"]))
            .collect();
        assert_eq!(added.len(), usize::from(saved));
        for e in added {
            assert_eq!((&e["scope"], &e["key"]), (&json!(scope), &json!("v2")));
        }
        let log = fs::read_to_string(tmp.path().join("log"))?;
        assert_eq!(log.contains("save"), saved);
        Ok((hit, read["scope"].clone(), read["created"].clone()))
    };
    // Each preferred entry is older than the ones it beats, and then removed.
    let order = [
        (pr, "v2", 1),
        (main, "v2", 2),
        (pr, "v1", 4),
        (pr, "v0", 3),
        (pr, "w9", 9),
        (main, "v1", 6),
        (main, "v0", 5),
        (main, "w9", 9),
    ];
    for (i, (scope, key, created)) in order.iter().enumerate() {
        let hit = if *key == "v2" { "exact" } else { "partial" };
        assert_eq!(
            run(&order[i..], pr)?,
            (json!(hit), json!(scope), json!(created))
        );
    }
    let miss = (json!("miss"), Value::Null, Value::Null);
    assert_eq!(run(&[(pr, "v2", 1), (pr, "v1", 1)], main)?, miss);
    for other in [
        sibling,
        "example/project#7/main/linux/arm64",
        "example/project#8/main/linux/x64",
        "example/other#7/main/linux/x64",
        "manual/linux/x64",
    ] {
        assert_eq!(run(&[(other, "v2", 1), (other, "v1", 1)], pr)?, miss);
    }
    assert_eq!(run(&[(main, "v2", 1)], "manual/linux/x64")?, miss);
    Ok(())
}

#[test]
#[cfg(unix)]
#[ignore = "requires HYDRA_TEST_DOCKER and the Linux job image"]
fn docker_snapshots_are_scoped_and_immutable() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (cfg, mut j) = git_fixture(tmp.path())?;
    let cfg = config(cfg);
    let manager = Services::new(&cfg)?;
    let ctx = &manager.ctx;
    j["caches"] = json!([{"key":"archive-${{ runner.arch }}-${{ hashFiles('input') }}","paths":[".cache/code","bar"],"restoreKeys":["archive-"]}]);
    j["cacheScope"] = json!("manual");
    let test = (|| -> Result<()> {
        for (idx, expected) in ["miss", "exact", "partial", "miss"].iter().enumerate() {
            j["id"] = json!(Uuid::new_v4().to_string());
            if idx == 2 {
                j["caches"][0]["key"] = json!("archive-next")
            }
            if idx == 3 {
                j["cacheScope"] = json!("other")
            }
            *ctx.current.lock().unwrap() = json!({"jobs":[j]});
            ctx.sweep()?;
            let prep = ctx.prepare(&j)?;
            run(&cfg,&prep,match idx{
                0=>"test -z \"$HYDRA_CACHE_HIT_0\"; test ! -e .git; mkdir -p .cache/code; cp input .cache/code/out; echo hello > bar",
                1=>"test \"$HYDRA_CACHE_HIT_0\" = true; grep hello .cache/code/out; echo damage > bar",
                2=>"test \"$HYDRA_CACHE_HIT_0\" = false; grep hello bar",
                _=>"test ! -f bar; echo no > bar",
            })?;
            let mut c = prep.cached.unwrap();
            assert_eq!(c.results[0]["hit"], *expected);
            if idx == 0 {
                assert!(s(&c.results[0]["key"])
                    .ends_with(&hex::encode(Sha256::digest(Sha256::digest(b"hello")))))
            }
            let mut guard = ctx.cache.lock().unwrap();
            let store = guard.as_mut().unwrap();
            store.finish(ctx, &j, &mut c, if idx == 3 { 1 } else { 0 })?;
            assert_eq!(
                arr(&store.report()["entries"]).len(),
                if idx < 2 { 1 } else { 2 }
            );
        }
        Ok(())
    })();
    *ctx.current.lock().unwrap() = json!({"jobs":[],"cachePolicy":{"budgetBytes":0}});
    ctx.sweep()?;
    assert_eq!(
        ctx.cache.lock().unwrap().as_ref().unwrap().report()["entries"],
        json!([])
    );
    test
}

#[test]
#[cfg(unix)]
#[ignore = "requires HYDRA_TEST_DOCKER, redis:7-alpine and the Linux job image"]
fn docker_services_share_only_declared_lifetime() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let cfg = config(json!({"root":tmp.path(),"node":"example"}));
    let manager = Services::new(&cfg)?;
    let ctx = &manager.ctx;
    let mut a = job();
    a["services"] = json!({"db":{"image":"redis:7-alpine","reuse":true,"env":{"EXAMPLE":"test"}}});
    let mut b = a.clone();
    b["id"] = json!(Uuid::new_v4().to_string());
    let test = (|| -> Result<()> {
        *ctx.current.lock().unwrap() = json!({"jobs":[a,b]});
        let p = ctx.prepare(&a)?;
        let q = ctx.prepare(&b)?;
        let net = s(&p.value["network"]);
        assert_ne!(p.value["network"], q.value["network"]);
        let cli = |n: &str, cmd: &[&str]| -> Result<String> {
            let mut args = vec![
                "run",
                "--rm",
                "--network",
                n,
                "redis:7-alpine",
                "redis-cli",
                "-h",
                "db",
            ];
            args.extend_from_slice(cmd);
            docker(&cfg, &args)
        };
        assert_eq!(cli(net, &["SET", "x", "hello"])?, "OK");
        *ctx.current.lock().unwrap() = json!({"jobs":[b]});
        ctx.sweep()?;
        assert_eq!(cli(s(&q.value["network"]), &["GET", "x"])?, "hello");
        Ok(())
    })();
    *ctx.current.lock().unwrap() = json!({"jobs":[]});
    ctx.sweep()?;
    test
}

#[test]
#[cfg(unix)]
#[ignore = "requires HYDRA_TEST_DOCKER and the Linux job image"]
fn docker_secret_stdin_delivery() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (cfg, mut j) = secret_job(tmp.path());
    let cfg = config(cfg);
    fs::write(tmp.path().join("secret"), b"fixture-data")?;
    j["command"] = json!("test \"$(cat /run/secrets/MY_TOKEN)\" = fixture-data");
    let (network, flags, script) = source::secret_runtime(&cfg, &j)?;
    let name = format!("hydra-secret-test-{}", Uuid::new_v4());
    let mut args = vec![
        "create",
        "--name",
        &name,
        "--network",
        &network,
        "--user=1000:1000",
        "--read-only",
        "--cap-drop=ALL",
    ];
    args.extend(flags.iter().map(String::as_str));
    args.extend([IMAGE, "sh", "-ec", &script]);
    docker(&cfg, &args)?;
    let result = start_secret(&cfg, &j, &name).and_then(|_| docker(&cfg, &["wait", &name]));
    docker(&cfg, &["rm", "-f", &name])?;
    assert_eq!(result?, "0");
    Ok(())
}

#[cfg(unix)]
#[test]
fn an_image_is_built_once_from_only_the_files_it_declares() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir()?;
    let (mut cfg, mut j) = git_fixture(tmp.path())?;
    let git = |args: &[&str]| -> Result<String> {
        let out = Command::new("git")
            .current_dir(tmp.path())
            .args(args)
            .output()?;
        ensure!(out.status.success(), "fixture");
        Ok(String::from_utf8(out.stdout)?.trim().into())
    };
    let commit = |file: &str, text: &str| -> Result<Value> {
        fs::write(tmp.path().join(file), text)?;
        git(&["add", file])?;
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.org",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "x",
        ])?;
        Ok(json!(git(&["rev-parse", "HEAD"])?))
    };
    // An engine that knows the images it built and records what each build was sent.
    let docker = tmp.path().join("docker");
    fs::write(
        &docker,
        r#"#!/bin/sh
set -eu
here="$(dirname "$0")"
case "$1 ${2:-}" in
  info*) [ -e "$here/up" ] ;;
  "image inspect") for tag; do :; done; grep -qxF "$tag" "$here/images" ;;
  "image ls") sed -n '1!G;h;$p' "$here/images" ;;
  "image rm") grep -vxF "$3" "$here/images" > "$here/left" || true; mv "$here/left" "$here/images" ;;
  build*)
    tar -tf - | tr '\n' ' ' >> "$here/builds"; echo >> "$here/builds"
    if [ -e "$here/broken" ]; then echo "step 2: no such package" >&2; exit 1; fi
    while [ "$1" != --tag ]; do shift; done
    echo "$2" >> "$here/images" ;;
  *) exit 9 ;;
esac
"#,
    )?;
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700))?;
    fs::write(tmp.path().join("images"), "")?;
    cfg["docker"] = json!(docker);
    cfg["repositories"][0]["builds"] = json!(["push"]);
    assert_eq!(capabilities(&cfg)["imageBuilds"], json!({"1":["push"]}));
    commit("Dockerfile", "FROM scratch")?;
    j["sha"] = commit("lock", "1")?;
    j["image"] = json!({"dockerfile":"Dockerfile","inputs":["lock"]});
    let ctx = Services::new(&cfg)?.ctx;
    let image = |j: &Value| -> Result<String> {
        *ctx.current.lock().unwrap() = json!({"jobs":[j]});
        Ok(image::ensure(&ctx, j)?.unwrap().0)
    };
    let builds = || fs::read_to_string(tmp.path().join("builds")).unwrap_or_default();

    let first = image(&j)?;
    assert!(first.starts_with("hydra-image-1-push:"));
    assert_eq!(builds(), "Dockerfile lock \n");
    let mut next = |file: &str, text: &str| -> Result<Value> {
        j["sha"] = commit(file, text)?;
        j["workflow"] = json!(Uuid::new_v4().to_string());
        Ok(j.clone())
    };
    // Another commit that leaves the declared files alone shares the image.
    assert_eq!(image(&next("input", "changed")?)?, first);
    assert_eq!(builds().lines().count(), 1);
    let mut latest = String::new();
    for version in ["2", "3", "4", "5"] {
        latest = image(&next("lock", version)?)?;
    }
    assert_eq!(builds().lines().count(), 5);
    let kept = fs::read_to_string(tmp.path().join("images"))?;
    assert_eq!(kept.lines().count(), 4);
    assert!(kept.contains(&latest) && !kept.contains(&first));

    // Attributes change what the archive holds without changing any input.
    let attributes = image(&next(".gitattributes", "lock eol=crlf")?)?;
    assert_ne!(attributes, latest);

    fs::write(tmp.path().join("broken"), "")?;
    let failing = next("lock", "6")?;
    let why = image(&failing).unwrap_err().to_string();
    assert!(why.contains("no such package"), "{why}");
    let mut missing = failing.clone();
    missing["image"]["inputs"] = json!(["absent"]);
    assert!(image(&missing).unwrap_err().to_string().contains("absent"));
    // A pull request needs its own opt-in, and a cancelled job builds nothing.
    let mut foreign = failing.clone();
    foreign["event"] = json!("pull_request");
    foreign["number"] = json!(3);
    foreign["merge"] = foreign["sha"].clone();
    foreign["base"] = foreign["sha"].clone();
    assert!(image(&foreign)
        .unwrap_err()
        .to_string()
        .contains("pull_request"));
    // A failure is the job's own only if the engine is there to have caused it.
    *ctx.current.lock().unwrap() = json!({"jobs":[failing]});
    assert!(ctx.attempt(&failing)?.is_none());
    fs::write(tmp.path().join("up"), "")?;
    assert!(ctx.attempt(&failing).is_err());
    let mut cancelled = failing;
    cancelled["status"] = json!("cancelling");
    assert_eq!(image(&cancelled).unwrap_err().to_string(), "Cancelled");
    Ok(())
}
