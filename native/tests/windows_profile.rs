// These checks need the real Windows kernel's file locking and job containment.
#![cfg(windows)]

use std::{
    fs,
    io::Read,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

#[test]
fn killing_the_monitor_stops_the_profile_and_unlocks_its_assignment() {
    let root = tempfile::tempdir().unwrap();
    let marker = root.path().join("assignment");
    let lock = fs::File::create(&marker).unwrap();
    let mut monitor = Command::new(env!("CARGO_BIN_EXE_hydra"))
        .arg("__profile_monitor")
        .arg(&marker)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut control = monitor.stderr.take().unwrap();
    let mut ready = [0];
    control.read_exact(&mut ready).unwrap();
    assert_eq!(ready, [1]);
    assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
    serde_json::to_writer(
        monitor.stdin.take().unwrap(),
        &[
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::Write('R'); Start-Sleep -Seconds 30",
        ],
    )
    .unwrap();
    control.read_exact(&mut ready).unwrap();
    assert_eq!(ready, [2]);
    let mut output = monitor.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut byte = [0];
        output.read_exact(&mut byte).unwrap();
        tx.send(byte).unwrap();
        // EOF also requires the approved child to close the inherited pipe.
        assert_eq!(output.read(&mut byte).unwrap(), 0);
        tx.send([0]).unwrap();
    });
    assert_eq!(rx.recv_timeout(Duration::from_secs(15)).unwrap(), [b'R']);
    monitor.kill().unwrap();
    monitor.wait().unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), [0]);
    reader.join().unwrap();
    lock.try_lock().unwrap();
}
