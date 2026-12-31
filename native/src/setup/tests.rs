// Tests use only temporary config directories and loopback addresses.
use super::*;

fn tailnet() -> Value {
    json!({
        "BackendState":"Running",
        "Self":{"UserID":1,"HostName":"Laptop","DNSName":"laptop.example.","ID":"n1","TailscaleIPs":["100.64.0.1"]},
        "Peer":{
            "n2":{"UserID":1,"HostName":"Desktop","ID":"n2","TailscaleIPs":["100.64.0.2"]},
            "n3":{"UserID":2,"HostName":"Foreign","ID":"n3","TailscaleIPs":["100.64.0.3"]},
            "n4":{"UserID":1,"HostName":"Tagged","ID":"n4","Tags":["tag:worker"],"TailscaleIPs":["100.64.0.4"]}
        }
    })
}

#[test]
fn hub_initializes_once_and_pins_same_owner_untagged_nodes_only() -> Result<()> {
    let root = tempfile::tempdir()?;
    let base = root.path();
    let path = base.join("config-hub.json");
    let mut ts = tailnet();
    ts["BackendState"] = json!("Stopped");
    assert!(configure(base, &ts, "hub", "").is_err());
    assert!(!path.exists());
    let ts = tailnet();
    configure(base, &ts, "hub", "")?;
    let mut cfg = read(&path)?;
    assert_eq!(
        cfg["hosts"],
        json!(["100.64.0.1", "laptop", "laptop.example"])
    );
    assert_eq!(
        cfg["devices"]["local"],
        json!({"node":"n1","name":"Laptop","cpu":2,"ram":2,"disk":4})
    );
    assert_eq!(cfg["owner"], 1);
    cfg["extra"] = json!(true);
    save(&path, &cfg, true)?;
    for ip in ["100.64.0.1", "100.64.0.3", "100.64.0.4", "100.64.0.5"] {
        assert!(configure(base, &ts, "allow", ip).is_err());
    }
    assert!(configure(base, &ts, "hub", "").is_err());
    assert_eq!(read(&path)?, cfg);
    configure(base, &ts, "allow", "100.64.0.2")?;
    assert!(configure(base, &ts, "allow", "100.64.0.2").is_err());
    let updated = read(&path)?;
    assert_eq!(updated["devices"]["n2"]["name"], "Desktop");
    assert_eq!(updated["extra"], true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(path)?.permissions().mode() & 0o077, 0);
        assert_eq!(
            fs::metadata(base.join("data"))?.permissions().mode() & 0o077,
            0
        );
    }
    Ok(())
}

#[test]
fn worker_rejects_replacement_and_disables_runner_without_removing_data() -> Result<()> {
    let root = tempfile::tempdir()?;
    let base = root.path();
    let file = base.join("config-worker.json");
    let ts = tailnet();
    let cfg = json!({"root":"data","repo":"a/b"});
    save(&file, &cfg, false)?;
    assert!(configure(base, &ts, "join", "100.64.0.1").is_err());
    assert!(configure(base, &ts, "webhook", "c/d").is_err());
    assert!(configure(base, &ts, "runner", "../bad").is_err());
    assert!(configure(base, &ts, "watch", "a/b?arg").is_err());
    fs::write(base.join("data/runner"), "a/b")?;
    configure(base, &ts, "runner", "off")?;
    configure(base, &ts, "runner", "off")?;
    assert!(!base.join("data/runner").exists());
    assert_eq!(read(&file)?, cfg);
    Ok(())
}

#[test]
fn runner_os_requires_explicit_enrollment_and_is_never_implicit_native() {
    let parse = |args: &[&str]| parse_args(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    for (value, os) in [
        ("macOS", Os::Macos),
        ("linux", Os::Linux),
        ("windows", Os::Windows),
    ] {
        assert_eq!(
            parse(&["runner", "org/repo", "--os", value])
                .unwrap()
                .unwrap()
                .os,
            Some(os)
        );
    }
    assert!(parse(&["runner", "org/repo"])
        .unwrap()
        .unwrap()
        .os
        .is_none());
    assert!(parse(&["runner", "off", "--os=linux"]).is_err());
    assert!(parse(&["watch", "org/repo", "--os=windows"]).is_err());
    assert!(parse(&["runner", "org/repo", "--os=linux", "--os=macos"]).is_err());
    assert!(parse(&["runner", "org/repo", "--os=native"]).is_err());
}
