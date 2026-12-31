// Real CLI authentication stays with gh/glab on this operator machine.
// The loopback hub sees only a locally approved command and the resolved SHA.
mod common;

use anyhow::{ensure, Context, Result};
use common::Fixture;
use serde_json::Value;
use std::{env, fs, process::Command};

fn check(provider: &str, project: &str, number: &str) -> Result<()> {
    let mut fixture = Fixture::candidate()?;
    let _hub = fixture.start()?;
    let _worker = fixture.start_worker(&env::var("HYDRA_TEST_DOCKER")?)?;
    // Fast lookups can finish before the worker advertises workflow support.
    fixture.wait_state("worker registration", 120, |s| {
        s["devices"][0]["online"] == true
    })?;
    let dir = fixture.dir.path();
    fs::write(
        dir.join("check.yml"),
        "jobs:\n  verify:\n    steps:\n      - run: echo verified-{{HYDRA_CHANGE_SHA}}\n",
    )?;
    fs::write(dir.join("empty.yml"), "# {{HYDRA_CHANGE_SHA}}\n")?;
    let invoke = |id: &str, args: &[&str]| {
        Command::new(&fixture.binary)
            .current_dir(dir)
            .args(["integrate", provider, project, id])
            .args(args)
            .output()
    };
    ensure!(!invoke("0", &[])?.status.success());
    // Exercise the real provider's missing-request path before submission.
    ensure!(!invoke(&u32::MAX.to_string(), &[])?.status.success());
    for file in ["empty.yml", "missing.yml"] {
        ensure!(!invoke(number, &["--run", file])?.status.success());
    }
    let run = |args: &[&str]| -> Result<Value> {
        let out = invoke(number, args)?;
        ensure!(
            out.status.success(),
            "{provider} lookup or submission failed"
        );
        Ok(serde_json::from_slice(&out.stdout)?)
    };
    let lookup = run(&[])?;
    let sha = lookup["revision"].as_str().context("Missing SHA")?;
    ensure!(sha.len() == 40 && sha.bytes().all(|c| c.is_ascii_hexdigit()));
    ensure!(lookup["provider"] == provider && lookup["number"] == number.parse::<u64>()?);
    ensure!(lookup["workflow"].is_null());
    ensure!(fixture.api("state", Value::Null)?["jobs"]
        .as_array()
        .is_some_and(Vec::is_empty));
    let submitted = run(&["--run", "check.yml"])?;
    ensure!(submitted["revision"] == sha, "Head changed during check");
    let id = submitted["workflow"]["id"]
        .as_str()
        .context("Missing workflow")?;
    let state = fixture.wait_state("revision job", 120, |s| {
        let job = &s["jobs"][0];
        job["workflow"] == id && job["ended"].is_number()
    })?;
    let job = &state["jobs"][0];
    ensure!(job["status"] == "succeeded" && job["exit"] == 0);
    ensure!(job["log"]
        .as_str()
        .unwrap_or_default()
        .contains(&format!("verified-{sha}")));
    Ok(())
}

#[test]
#[ignore = "requires a private same-project GitHub PR, authenticated gh and an isolated Docker engine"]
fn github() -> Result<()> {
    check(
        "github",
        &env::var("HYDRA_GITHUB_REPO")?,
        &env::var("HYDRA_GITHUB_PR")?,
    )
}

#[test]
#[ignore = "requires a private same-project GitLab MR, authenticated glab and an isolated Docker engine"]
fn gitlab() -> Result<()> {
    check(
        "gitlab",
        &env::var("HYDRA_GITLAB_PROJECT")?,
        &env::var("HYDRA_GITLAB_MR")?,
    )
}
