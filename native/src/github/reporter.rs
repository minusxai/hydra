// Report a manual workflow's result to the GitHub job that waits for it. The
// runner's label binds it to one run and attempt, so it cannot answer another.
use super::*;

const RUNNER: &str = "ghcr.io/actions/actions-runner:2.339.1";
fn binding(r: &V) -> String {
    format!("{}-{}", r["id"], r["run_attempt"])
}
fn label(r: &V, kind: &str) -> String {
    format!("hydra-{kind}-{}", binding(r))
}
fn runner_name(name: &str) -> String {
    let prefix = &name[..name.len().min(55)];
    format!("{prefix}-{}", &uid()[..8])
}
fn reporter_output(args: &[String], sub: &[&str]) -> Result<String> {
    let mut cmd = Command::new(args.first().context("Reporter unavailable")?);
    cmd.args(&args[1..]).args(sub);
    let output = run_stdout(&mut cmd, None, Duration::from_secs(30), 64 * 1024)
        .map_err(|_| anyhow!("Reporter runtime unavailable"))?;
    ensure!(output.status.success(), "Reporter runtime unavailable");
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Start the single-use runner that a waiting GitHub job asked for, and hand it the result.
pub(super) fn send(c: &V, r: &V, result: &str, kind: &str) -> Result<()> {
    ensure!(
        matches!(result, "success" | "failure" | "error"),
        "Invalid verdict"
    );
    let name = label(r, kind);
    let args = items(&c["reporter"]);
    ensure!(!args.is_empty(), "Reporter unavailable");
    let filter = format!("name=^/{name}$");
    let state = reporter_output(
        &args,
        &["ps", "-a", "--filter", &filter, "--format", "{{.State}}"],
    )?;
    match state.as_str() {
        "" => {}
        "exited" | "dead" => {
            reporter_output(&args, &["rm", &name]).context("Reporter cleanup failed")?;
        }
        _ => bail!("Reporter active"),
    }
    let registration = post(
        c,
        "actions/runners/generate-jitconfig",
        json!({"name":runner_name(&name),"runner_group_id":1,"labels":[name]}),
    )?;
    let secret = text(&registration["encoded_jit_config"]);
    ensure!(
        !secret.is_empty() && !secret.contains(['\r', '\n']),
        "Invalid reporter registration"
    );
    let runner_id =
        positive(&registration["runner"]["id"]).then(|| num(&registration["runner"]["id"]));
    let run_result: Result<()> = (|| {
        let mut cmd = Command::new(&args[0]);
        cmd.args(&args[1..]).args(["run","--rm","-i","--name",&name,"--cpus=1","--memory=2g","--pids-limit=256",
            "--cap-drop=ALL","--security-opt=no-new-privileges","--entrypoint","/bin/bash",
            "-e",&format!("HYDRA_BINDING={}-{}",binding(r),text(&r["head_sha"])),"-e",&format!("HYDRA_RESULT={result}"),
            RUNNER,"-c",r#"IFS= read -r ACTIONS_RUNNER_INPUT_JITCONFIG || exit 1; export ACTIONS_RUNNER_INPUT_JITCONFIG; export PATH="$PWD/externals/node24/bin:$PATH"; exec timeout 600 ./run.sh"#]);
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(mut pipe) = child.stdin.take() {
            let _ = writeln!(pipe, "{secret}");
        }
        let status = child.wait_timeout(Duration::from_secs(660))?;
        if status.is_none() {
            let _ = child.kill();
            let _ = child.wait();
        }
        ensure!(status.is_some_and(|v| v.success()), "Reporter exited");
        Ok(())
    })();
    if let (Err(_), Some(id)) = (&run_result, runner_id) {
        let _ = delete(c, &format!("actions/runners/{id}"));
    }
    run_result
}
