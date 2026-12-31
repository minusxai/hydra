use super::*;

#[test]
fn cache_affinity_is_scoped_by_repository_pr_architecture_paths_and_key() -> Result<()> {
    let mut f = fleet();
    heartbeat(&mut f, "mac", json!({"cache":cache()}));
    let d = f.device("mac")?;
    let mut j = typed(spec(
        "build",
        json!({"caches":[{"key":"deps-v2","restoreKeys":["deps-"],"paths":["lib"]}]}),
    ));
    assert_eq!(warmth(&d, &j), 10);
    for (change, weight) in [
        (json!({"scope":"manual/linux/x64"}), 0),
        (json!({"key":"deps-v1"}), 1),
        (json!({"key":"other"}), 0),
        (json!({"paths":["elsewhere"]}), 0),
    ] {
        let mut other = d.clone();
        merge(&mut other["cache"]["entries"][0], change);
        assert_eq!(warmth(&other, &j), weight);
    }
    j.source.source_id = Some(7);
    j.source.repo = Some("example/project".into());
    j.source.event = Some("push".into());
    assert_eq!(warmth(&d, &j), 0);
    let mut d = d;
    d["cache"]["entries"][0]["scope"] = json!(scope(&j, &d));
    assert_eq!(warmth(&d, &j), 10);
    j.source.event = Some("pull_request".into());
    j.source.number = Some(1);
    assert_eq!(warmth(&d, &j), 10);
    for (change, weight) in [
        (json!({"key":"deps-v1"}), 1),
        (json!({"key":"other"}), 0),
        (json!({"key":"other","template":"deps-v2"}), 1),
        (json!({"paths":["elsewhere"]}), 0),
        (json!({"scope":"example/project#7/main/linux/x64"}), 0),
        (json!({"scope":"example/project#8/main/linux/arm64"}), 0),
        (json!({"scope":"example/other#7/main/linux/arm64"}), 0),
        (json!({"scope":"manual/linux/arm64"}), 0),
    ] {
        let mut other = d.clone();
        merge(&mut other["cache"]["entries"][0], change);
        assert_eq!(warmth(&other, &j), weight);
    }
    // A revision key is resolved on both sides, and to the merge for a PR.
    let mut keyed = j.clone();
    keyed.source.checkout = Some(true);
    keyed.source.sha = Some("a".repeat(40));
    keyed.source.merge = Some("b".repeat(40));
    keyed.spec.environment.caches[0].key = "deps-${{ github.sha }}".into();
    for (key, weight) in [("b", 10), ("a", 1)] {
        d["cache"]["entries"][0]["key"] = json!(format!("deps-{}", key.repeat(40)));
        assert_eq!(warmth(&d, &keyed), weight);
    }
    d["cache"]["entries"][0]["key"] = json!("deps-v2");
    let pr = scope(&j, &d);
    d["cache"]["entries"][0]["scope"] = json!(pr);
    assert_eq!(warmth(&d, &j), 10);
    j.source.number = Some(2);
    assert_ne!(scope(&j, &d), pr);
    assert_eq!(warmth(&d, &j), 0);
    j.source.event = Some("push".into());
    assert_eq!(warmth(&d, &j), 0);
    j.source.source_id = None;
    assert_eq!(warmth(&d, &j), 0);
    Ok(())
}

#[test]
fn pull_request_is_placed_with_mains_snapshot_but_keeps_its_own_scope() -> Result<()> {
    for (holder, arch) in [("mac", "arm64"), ("pc", "x64")] {
        let mut f = fleet();
        for id in ["pc", "mac"] {
            let mut c = cache();
            c["entries"][0]["scope"] = json!(format!("example/project#7/main/linux/{arch}"));
            if id != holder {
                c["entries"] = json!([]);
            }
            heartbeat(&mut f, id, json!({"cache":c}));
        }
        let fields = json!({"caches":[{"key":"deps-v2","restoreKeys":[],"paths":["lib"]}],
            "sourceId":7,"repo":"example/project","event":"pull_request","number":3});
        launch(&mut f, json!([spec("pr", fields)]))?;
        assert_eq!(job(&f, "pr")["device"], holder);
        assert_eq!(
            job(&f, "pr")["cacheScope"],
            format!("example/project#7/pr-3/linux/{arch}")
        );
    }
    Ok(())
}

#[test]
fn pending_cache_policy_survives_restart_and_never_deletes_busy_entries() -> Result<()> {
    let mut f = fleet();
    let mut busy = cache();
    busy["entries"][0]["busy"] = json!(true);
    heartbeat(&mut f, "mac", json!({"cache":busy}));
    for invalid in [
        json!({"entry":"stored"}),
        json!({"before":now()+60000}),
        json!({"budgetBytes":-1}),
        json!({"entry":"stored","budgetBytes":0}),
    ] {
        let mut req = json!({"device":"mac"});
        merge(&mut req, invalid);
        assert!(f.manage_cache(&req).is_err());
    }
    f.manage_cache(&json!({"device":"mac","budgetBytes":0}))?;
    f.manage_cache(&json!({"device":"mac","before":now()}))?;
    assert!(f
        .manage_cache(&json!({"device":"mac","before":now()}))
        .is_err());
    let mut f = Fleet::new(f.config.clone(), stored(&f)).unwrap();
    let offer = heartbeat(&mut f, "mac", json!({"cache":cache()}));
    assert_eq!(offer["cachePolicy"]["budgetBytes"], 0);
    assert!(offer["cachePolicy"]["command"]["before"].is_number());
    Ok(())
}

#[test]
fn history_follows_the_selected_executor_architecture() {
    let mut device = json!({"id":"worker","arch":"arm64","linux":{"arch":"x64"},
        "capabilities":{"tart":{"arch":"x64"}}});
    let host = typed(json!({"id":"p","profile":"a".repeat(64),"os":"macos","status":"queued"}));
    let guest = typed(json!({"id":"g","os":"macos","status":"queued"}));
    let container = typed(json!({"id":"c","status":"queued"}));
    let keys = |d: &Value| [&host, &guest, &container].map(|j| identity(j, d));
    let original = keys(&device);
    device["linux"]["arch"] = json!("arm64");
    let changed = keys(&device);
    assert_eq!(original[..2], changed[..2]);
    assert_ne!(original[2], changed[2]);
    device["capabilities"]["tart"]["arch"] = json!("arm64");
    let updated = keys(&device);
    assert_ne!(updated[1], changed[1]);
    assert_eq!(updated[0], changed[0]);
    assert_eq!(updated[2], changed[2]);
}
