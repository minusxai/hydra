// Only the child opens the executable for writing. A concurrent fork from
// another test thread could otherwise inherit that handle and cause ETXTBSY.
use anyhow::{ensure, Result};
use std::{io::Write, path::Path, process::Command};

pub fn write_executable(path: impl AsRef<Path>, source: &str) -> Result<()> {
    let path = path.as_ref();
    let mut input = tempfile::NamedTempFile::new()?;
    input.write_all(source.as_bytes())?;
    let status = Command::new("install")
        .args(["-m", "700"])
        .arg(input.path())
        .arg(path)
        .status()?;
    ensure!(status.success(), "could not install {}", path.display());
    Ok(())
}
