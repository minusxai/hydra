// Independently discover the inputs so new modules cannot silently skip CI.
use sha2::{Digest, Sha256};
use std::fs;

fn sources(inputs: &mut Vec<String>, dir: &str, suffix: &str) {
    for entry in fs::read_dir(format!("../scheduler/{dir}")).unwrap() {
        let entry = entry.unwrap();
        let path = format!("{dir}/{}", entry.file_name().into_string().unwrap());
        if entry.file_type().unwrap().is_dir() {
            sources(inputs, &path, suffix);
        } else if path.ends_with(suffix) {
            inputs.push(path);
        }
    }
}

#[test]
fn native_scheduler_matches_verified_sources() {
    let mut inputs = [
        "Cargo.toml",
        "Cargo.lock",
        "proofs/Audit.lean",
        "proofs/Scheduler.lean",
        "proofs/Safety.lean",
        "proofs/lakefile.toml",
        "proofs/lake-manifest.json",
        "proofs/lean-toolchain",
    ]
    .map(String::from)
    .to_vec();
    sources(&mut inputs, "src", ".rs");
    sources(&mut inputs, "proofs/Proofs", ".lean");
    inputs.sort();
    let mut expected = String::new();
    for file in inputs {
        let hash = Sha256::digest(fs::read(format!("../scheduler/{file}")).unwrap());
        expected.push_str(&format!("{hash:x}  {file}\n"));
    }
    assert_eq!(include_str!("../../scheduler/verified.sha256"), expected);
}
