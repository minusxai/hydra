// Exercise a real temporary client tree without connecting to a Tailnet or
// changing the developer's actual login services.
use super::*;
use std::cell::{Cell, RefCell};

#[derive(Default)]
struct Fake {
    online: Cell<bool>,
    busy: Cell<bool>,
    calls: RefCell<Vec<bool>>,
    seen: Cell<u64>,
    fail: Cell<bool>,
    small: Cell<bool>,
    race: Cell<bool>,
    broken: Cell<bool>,
}
impl Host for Fake {
    fn read(&self) -> Result<Enrollment> {
        let mut device = json!({"id":"pc","name":"Device","online":self.online.get(),"seen":self.seen.get(),"cpu":2,"ram":2});
        if self.broken.get() {
            device["linuxError"] = json!("Docker is not running")
        }
        Ok(Enrollment {
            device,
            busy: self.busy.get(),
        })
    }
    fn engine(&self) -> Result<Engine> {
        Ok(Engine {
            docker: "docker".into(),
            args: vec!["--context".into(), "local".into()],
            cores: if self.small.get() { 1 } else { 4 },
            bytes: 4 << 30,
            arch: "x64",
        })
    }
    fn prepare(&self, _: &Engine, _: &Path) -> Result<()> {
        if self.race.get() {
            self.busy.set(true)
        }
        Ok(())
    }
    fn service(&self, install: &Install, start: bool) -> Result<()> {
        if start {
            assert!(install.binary().exists())
        }
        self.calls.borrow_mut().push(start);
        self.online.set(start);
        Ok(())
    }
    fn pause(&self) {
        if !self.fail.get() {
            self.seen.set(self.seen.get() + 1)
        }
    }
}
fn fixture() -> (tempfile::TempDir, Install, Target, Fake) {
    let tmp = tempfile::tempdir().unwrap();
    let install = Install::new(tmp.path().join("test home"), tmp.path().join("binary"));
    fs::write(&install.source, "first").unwrap();
    let target = Target {
        node: "hub".into(),
        url: "http://100.64.0.2:8787".into(),
        ip: "100.64.0.1".parse().unwrap(),
        network: serde_json::json!({"tailscale":"tailscale"}),
    };
    (tmp, install, target, Fake::default())
}
#[test]
fn fresh_heartbeat_required_and_upgrades_restore_worker_without_losing_settings() {
    let (_home, install, target, host) = fixture();
    install
        .apply("install", &Value::Null, &target, &host)
        .unwrap();
    let mut cfg: Value = serde_json::from_slice(&fs::read(install.config()).unwrap()).unwrap();
    assert!(!cfg.as_object().unwrap().contains_key("nodeExecutable"));
    cfg["custom"] = json!(true);
    let original = cfg.to_string();
    fs::write(install.config(), &original).unwrap();
    fs::write(&install.source, "next").unwrap();
    host.fail.set(true);
    assert!(install
        .apply("install", &cfg, &target, &host)
        .unwrap_err()
        .to_string()
        .contains("heartbeat"));
    assert_eq!(&*host.calls.borrow(), &[true, false, true, false, true]);
    assert_eq!(fs::read_to_string(install.binary()).unwrap(), "first");
    assert!(!install.dir.join("previous").exists());
    assert!(fs::read_dir(&install.dir).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with("stage-")));
    assert_eq!(fs::read_to_string(install.config()).unwrap(), original);
    host.fail.set(false);
    install.apply("install", &cfg, &target, &host).unwrap();
    assert_eq!(fs::read_to_string(install.binary()).unwrap(), "next");
    assert_eq!(
        fs::read_dir(install.dir.join("current")).unwrap().count(),
        1
    );
    install.apply("uninstall", &cfg, &target, &host).unwrap();
    assert!(!host.online.get());
    assert_eq!(fs::read_to_string(install.config()).unwrap(), original);
    assert!(install.dir.join("data").is_dir());
}
#[test]
fn an_online_worker_without_containers_fails_status_and_install() {
    let (_home, install, target, host) = fixture();
    host.broken.set(true);
    let run = |action: &str| {
        let result = install.apply(action, &Value::Null, &target, &host);
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Docker is not running"));
    };
    run("install");
    assert_eq!(&*host.calls.borrow(), &[true, false]);
    assert!(!install.config().exists());
    host.online.set(true);
    run("status");
}
#[test]
fn manual_status_is_read_only_and_unsafe_installs_do_not_start_services() {
    let (_home, install, target, host) = fixture();
    let run = |action: &str| install.apply(action, &Value::Null, &target, &host);
    assert!(run("status").is_err());
    host.online.set(true);
    run("status").unwrap();
    assert!(run("install").is_err());
    assert!(!install.dir.exists());
    host.online.set(false);
    host.busy.set(true);
    assert!(run("install").is_err());
    host.busy.set(false);
    host.small.set(true);
    assert!(run("install").is_err());
    host.small.set(false);
    host.race.set(true);
    assert!(run("install").is_err());
    host.busy.set(false);
    assert!(!install.config().exists());
    let wrong = json!({"url":target.url,"node":"changed"});
    assert!(install.apply("install", &wrong, &target, &host).is_err());
    let context =
        json!({"url":target.url,"node":target.node,"docker":"docker","args":["--context","other"]});
    assert!(install.apply("install", &context, &target, &host).is_err());
    assert!(host.calls.borrow().is_empty());
}

#[test]
fn client_reuses_pins_and_rejects_conflicting_enrollment_flags() -> Result<()> {
    let resolve = |command: &str, saved: &Value| {
        let args = command
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        resolve_identity(&parse_args(&args)?.context("Missing command")?, saved)
    };
    let cmd = "install 10.8.0.1 --provider wireguard --interface wg0 --key verified --cli /opt/wg";
    let (hub, mut saved) = resolve(cmd, &Value::Null)?;
    assert_eq!(hub, "10.8.0.1");
    assert_eq!(
        saved,
        json!({"network":{"provider":"wireguard","interface":"wg0","cli":"/opt/wg"},"node":"verified"})
    );
    saved["url"] = json!("http://10.8.0.1:8787");
    for command in ["status", "uninstall", "install 10.8.0.1", cmd] {
        assert_eq!(resolve(command, &saved)?.1, saved);
    }
    for flags in [
        "--interface wg1",
        "--key changed",
        "--provider netbird",
        "--cli /other",
    ] {
        assert!(resolve(&format!("install 10.8.0.1 {flags}"), &saved).is_err());
    }
    for flags in [
        "--provider wireguard",
        "--interface wg0",
        "--provider wireguard --interface all",
        "--provider netbird --interface wg0",
        "--provider wireguard --interface wg0 --interface wg0",
    ] {
        assert!(resolve(&format!("install 10.8.0.1 {flags}"), &Value::Null).is_err());
    }
    assert!(resolve("uninstall --interface wg0", &saved).is_err());
    Ok(())
}

#[test]
fn wireguard_client_install_status_upgrade_rollback_and_uninstall() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let hub_key = STANDARD.encode([55u8; 32]);
    let tmp = tempfile::tempdir().unwrap();
    let install = Install::new(tmp.path().join("wg home"), tmp.path().join("binary"));
    fs::write(&install.source, "v1").unwrap();
    let target = Target {
        node: hub_key.clone(),
        url: "http://10.200.0.1:8787".into(),
        ip: "10.200.0.2".parse().unwrap(),
        network: json!({
            "network": {
                "provider": "wireguard",
                "cli": "/usr/local/bin/hydra-wg",
                "interface": "wg0"
            }
        }),
    };
    let host = Fake::default();

    install
        .apply("install", &Value::Null, &target, &host)
        .unwrap();
    let cfg: Value = serde_json::from_slice(&fs::read(install.config()).unwrap()).unwrap();
    assert_eq!(cfg["url"], "http://10.200.0.1:8787");
    assert_eq!(cfg["node"], hub_key);
    assert!(cfg.get("tailscale").is_none());
    assert!(cfg.get("owner").is_none());
    assert_eq!(
        cfg["network"],
        json!({
            "provider": "wireguard",
            "cli": "/usr/local/bin/hydra-wg",
            "interface": "wg0"
        })
    );

    install.apply("status", &cfg, &target, &host).unwrap();

    // Failed upgrade rolls back and preserves config-worker.json.
    fs::write(&install.source, "v2").unwrap();
    host.fail.set(true);
    assert!(install.apply("install", &cfg, &target, &host).is_err());
    assert_eq!(fs::read_to_string(install.binary()).unwrap(), "v1");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(install.config()).unwrap()).unwrap(),
        cfg
    );

    // Successful upgrade installs v2 and preserves WireGuard settings.
    host.fail.set(false);
    install.apply("install", &cfg, &target, &host).unwrap();
    assert_eq!(fs::read_to_string(install.binary()).unwrap(), "v2");

    // Uninstall stops service and keeps config and data.
    install.apply("uninstall", &cfg, &target, &host).unwrap();
    assert!(!host.online.get());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(install.config()).unwrap()).unwrap(),
        cfg
    );
}
