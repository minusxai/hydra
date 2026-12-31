use super::*;

#[test]
fn requires_explicit_matching_guest_license() {
    let app = Path::new("/Applications/Example Xcode.app");
    for argv in [
        vec!["--xcode", "--accept-license=EA123", "--rust"],
        vec!["--accept-license", "EA123", "--rust", "--xcode"],
    ] {
        let argv = argv.into_iter().map(String::from).collect::<Vec<_>>();
        let args = Options::parse(&argv).unwrap();
        assert!(args.rust && args.xcode);
        assert!(authorize(app, "EA123", args.license).is_ok());
        assert!(authorize(app, "EA1", args.license).is_err());
    }
    assert!(authorize(app, "EA123", None)
        .unwrap_err()
        .to_string()
        .contains("License.pdf"));
    for bad in ["", "EA", "Ea123", "EA1'\necho bad", "EA123.0"] {
        assert!(authorize(app, bad, Some(bad)).is_err());
    }
    assert!(Options::parse(&["--accept-license".into(), "--xcode".into()]).is_err());
    for bad in ["--accept-license", "--xcode=false", "--other"] {
        assert!(Options::parse(&[bad.into()]).is_err());
    }
}

#[test]
fn rejects_corrupt_archive_before_extraction() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("tart.tar.gz");
    fs::write(&archive, b"corrupt").unwrap();
    assert!(install_tart(tmp.path())
        .unwrap_err()
        .to_string()
        .contains("checksum"));
    assert!(!tmp.path().join("tart.app").exists());
}

#[cfg(unix)]
#[test]
fn installs_in_isolated_base_then_checks_separate_clone_and_cleans_up() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let binary = dir.join("tart");
    fs::write(
        &binary,
        r#"#!/bin/sh
set -eu
test "$TART_NO_TELEMETRY" = 1
test "$TART_NO_AUTO_PRUNE" = 1
echo "$@" >> "$TART_HOME/calls"
case "$1" in
  list) echo hydra-tahoe-base;;
  get) echo '{"OS":"darwin","State":"stopped"}';;
  run) touch "$TART_HOME/$2"; exec sleep 20;;
  exec)
    if [ "$2" = "-i" ]; then
      cat > "$TART_HOME/$3.cmd"
      test ! -e "$TART_HOME/fail-$3"
    else
      test -f "$TART_HOME/$2"
      if [ "$3" = /usr/bin/xcodebuild ]; then echo "Xcode 26.6"; fi
    fi;;
  stop) rm -f "$TART_HOME/$2";;
esac
"#,
    )?;
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
    let cfg =
        json!({"root":dir,"tart":{"binary":binary,"base":"hb-test","home":dir,"xcode":"26.6"}});
    let stage = tempfile::tempdir_in(dir)?;
    provision(
        &cfg,
        stage.path(),
        Some("echo install".into()),
        "sw_vers".into(),
    )?;
    let calls = fs::read_to_string(dir.join("calls"))?;
    let name = calls
        .lines()
        .find_map(|l| l.strip_prefix("clone hb-test "))
        .unwrap();
    assert!(calls.contains("clone hydra-tahoe-base hb-test"));
    assert!(calls.contains("set hb-test --disk-size 96"));
    assert!(calls.contains("--dir=tools:") && calls.contains(":ro --net-fd"));
    assert_eq!(calls.matches("--net-fd").count(), 2);
    assert_eq!(calls.matches("--dir=").count(), 1);
    assert!(calls.ends_with(&format!("delete {name}\n")));
    assert!(fs::read_to_string(dir.join("hb-test.cmd"))?.contains("echo install"));
    assert!(fs::read_to_string(dir.join(format!("{name}.cmd")))?.contains("sw_vers"));
    fs::write(dir.join("fail-hb-broken"), "")?;
    let mut cfg = cfg;
    cfg["tart"]["base"] = json!("hb-broken");
    assert!(provision(&cfg, stage.path(), Some("exit 1".into()), "sw_vers".into()).is_err());
    assert!(fs::read_to_string(dir.join("calls"))?
        .ends_with("stop hb-broken --timeout 5\ndelete hb-broken\n"));
    Ok(())
}
