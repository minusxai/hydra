use super::*;

#[test]
fn volume_id_pins_shell_job_to_its_owner_across_restart() -> Result<()> {
    let mut f = fleet();
    let w = f.call("create", json!({"name":"dev","device":"pc","disk":5}))?;
    let id = s(&w["id"]);
    let request = json!({"volume":id,"command":"true"});
    assert!(f.call("submit", request.clone()).is_err());
    let scan = json!({"volumes":{(id):{"ready":true}}});
    heartbeat(&mut f, "pc", scan.clone());
    assert!(f
        .call("submit", json!({"volume":"dev","command":"true"}))
        .is_err());
    assert!(f
        .call(
            "submit",
            json!({"volume":id,"device":"mac","command":"true"})
        )
        .is_err());
    assert!(f
        .call("submit", json!({"workspace":id,"command":"true"}))
        .is_err());
    let job = f.call("submit", request)?;
    assert_eq!(job["volume"], id);
    assert!(job.get("volumeId").is_none());
    assert_eq!(job["device"], "pc");

    let mut f = Fleet::new(f.config.clone(), stored(&f))?;
    assert_eq!(f.resources()["jobs"][0]["volume"], id);
    assert!(f.call("remove", json!({"id":id})).is_err());
    assert_eq!(heartbeat(&mut f, "mac", json!({}))["jobs"], json!([]));
    let offer = heartbeat(&mut f, "pc", scan);
    assert_eq!(offer["jobs"][0]["id"], job["id"]);
    assert_eq!(offer["jobs"][0]["volume"], id);
    Ok(())
}

#[test]
fn unversioned_worker_never_receives_a_mounted_command() -> Result<()> {
    let mut f = fleet();
    let mut unversioned = worker("pc");
    remove(&mut unversioned, "volumeVersion");
    f.report("pc", &unversioned, "")?;
    assert!(f
        .create(&json!({"device":"pc","disk":1,"name":"wrong-version"}))
        .is_err());
    heartbeat(&mut f, "pc", json!({}));
    let id = ready_volume(&mut f)?;
    let task = f.submit(&json!({"volume":id,"command":"true"}))?;

    // A downgrade can happen after placement but before first delivery.
    let offer = f.report("pc", &unversioned, "")?;
    assert_eq!(offer["jobs"], json!([]));
    assert!(!f.job(s(&task["id"])).unwrap().state.delivered);
    let offer = heartbeat(&mut f, "pc", json!({}));
    assert_eq!(offer["jobs"][0]["id"], task["id"]);
    assert_eq!(offer["jobs"][0]["volume"], id);
    Ok(())
}

#[test]
fn empty_or_omitted_volume_produces_an_unmounted_job() -> Result<()> {
    for request in [
        json!({"command":"true"}),
        json!({"command":"true","volume":""}),
    ] {
        let mut f = fleet();
        let job = f.call("submit", request)?;
        assert!(job.get("volume").is_none());
        let f = Fleet::new(f.config.clone(), stored(&f))?;
        assert!(f.state()["jobs"][0].get("volume").is_none());
        assert_eq!(f.resources()["jobs"][0].get("volume"), Some(&Value::Null));
    }
    Ok(())
}
