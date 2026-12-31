// Containers retain their assignment ID across restarts. No host credentials
// appear in command arguments, logs, or container configuration.
use super::*;

pub(super) fn arch(v: &str) -> &str {
    match v {
        "amd64" | "x86_64" => "x64",
        "aarch64" | "arm64" => "arm64",
        "armv7l" | "arm" => "arm",
        _ => "unsupported",
    }
}

fn image_platform(cpu: &str) -> String {
    format!("linux/{}", if cpu == "x64" { "amd64" } else { cpu })
}

/// A failed probe says only that Docker is unreachable. Permission errors,
/// timeouts and daemon failures can all leave existing containers running.
pub(super) fn probe(cfg: &Value) -> Result<String> {
    let mut info = engine(cfg)?;
    info.args(["info", "--format", "{{.Architecture}}"]);
    checked(command(&mut info, None, 8)?)
}

pub(super) fn unavailable(e: &anyhow::Error) -> String {
    format!("Docker or the Node 22 runtime image is unavailable: {e:#}")
}

pub(super) fn platform(cfg: &Value, cpu: &str) -> Result<Value> {
    let name = arch(cpu);
    ensure!(name != "unsupported", "Unsupported engine");
    let inspect = |image: &str| -> Result<String> {
        let value = docker(
            cfg,
            &[
                "image",
                "inspect",
                "--format",
                "{{.Os}}/{{.Architecture}}",
                image,
            ],
        )?;
        if let Some(cpu) = value.strip_prefix("linux/") {
            if arch(cpu) != "unsupported" {
                return Ok(image_platform(arch(cpu)));
            }
        }
        Ok("unsupported".into())
    };
    let mut tools = json!({});
    for repo in list(&cfg["repositories"]) {
        if let Some(image) = repo["image"].as_str() {
            tools[repo["id"].to_string()] =
                json!(inspect(image).unwrap_or_else(|_| "missing".into()))
        }
    }
    Ok(json!({"arch":name,"runtime":inspect(IMAGE)?,"tools":tools}))
}

fn volume_exists(cfg: &Value, name: &str) -> Result<bool> {
    Ok(docker(
        cfg,
        &["volume", "ls", "-q", "--filter", &format!("name=^{name}$")],
    )?
    .lines()
    .any(|line| line == name))
}

pub(super) fn volume(cfg: &Value, w: &Value, volumes: &mut Value) -> Result<()> {
    let id = s(&w["id"]);
    let name = tag("w", id)?;
    match s(&w["status"]) {
        "deleting" => {
            if volume_exists(cfg, &name)? {
                if let Err(e) = docker(cfg, &["volume", "rm", &name]) {
                    if !volume_exists(cfg, &name).is_ok_and(|exists| !exists) {
                        return Err(e);
                    }
                }
            }
            volumes[id] = json!({"removed":true});
        }
        "creating" if volumes[id]["ready"] != true => {
            docker(cfg, &["volume", "create", "--label", "hydra=volume", &name])?;
            docker(
                cfg,
                &[
                    "run",
                    "--rm",
                    "--network=none",
                    "--cap-drop=ALL",
                    "--cap-add=CHOWN",
                    "-v",
                    &format!("{name}:/work"),
                    IMAGE,
                    "chown",
                    "1000:1000",
                    "/work",
                ],
            )?;
            volumes[id] = json!({"ready":true});
        }
        "ready" => {
            if let Some(map) = volumes.as_object_mut() {
                map.remove(id);
            }
        }
        "error" if volumes[id]["ready"] != true => {
            if let Some(map) = volumes.as_object_mut() {
                map.remove(id);
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn absent(cfg: &Value, name: &str) -> bool {
    let filter = format!("name=^/{name}$");
    docker(cfg, &["ps", "-aq", "--filter", &filter]).is_ok_and(|out| out.is_empty())
}

pub(super) fn logs(cfg: &Value, name: &str, count: &str) -> Result<String> {
    let out = command(engine(cfg)?.args(["logs", "--tail", count, name]), None, 25)?;
    ensure!(out.status.success(), "Docker logs unavailable");
    Ok(format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ))
}

fn to_centis(limit: f64) -> u32 {
    if !limit.is_finite() || limit <= 0.0 {
        0
    } else {
        (limit * 100.0).round().min(u32::MAX as f64) as u32
    }
}

fn pids_limit(j: &Value) -> Result<u32> {
    let asked = &j["requires"]["pids"];
    if asked.is_null() {
        return Ok(scheduler::worker::container_pids(0));
    }
    let pids = asked
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0);
    ensure!(
        scheduler::worker::job_pids_ok(j["os"] == "linux", pids),
        "Invalid process limit"
    );
    Ok(scheduler::worker::container_pids(pids))
}

/// None when the call ran out of time. On a disk that another job keeps busy,
/// Docker can take longer than a call may last, which is no fault of this job.
fn patient<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Err(e) if e.is::<crate::proc::TimedOut>() => Ok(None),
        other => other.map(Some),
    }
}

fn has_secrets(j: &Value) -> bool {
    match &j["secrets"] {
        Value::Array(keys) => !keys.is_empty(),
        other => truth(other),
    }
}

/// False while this or an earlier call is still at work. Docker carries on, and
/// until it is done only the name is taken.
fn create(cfg: &Value, j: &Value, name: &str, p: &Value, gpu: &[String]) -> Result<bool> {
    if truth(&j["volume"]) {
        docker(cfg, &["volume", "inspect", &tag("w", s(&j["volume"]))?])?;
    }
    let ram = j["ram"].as_f64().context("No memory budget")?;
    let cpu =
        scheduler::worker::container_cpu_centis(to_centis(j["limit"].as_f64().unwrap_or_default()))
            as f64
            / 100.0;
    let mut c = engine(cfg)?;
    c.args([
        "create",
        "--name",
        name,
        "--label",
        "hydra=job",
        &format!("--network={}", p["network"].as_str().context("No network")?),
        "--read-only",
        "--tmpfs",
        "/tmp:rw,size=128m",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--user",
        "1000:1000",
        &format!("--pids-limit={}", pids_limit(j)?),
        &format!("--memory={ram}g"),
        &format!("--memory-swap={ram}g"),
        &format!("--cpus={cpu}"),
        &format!("--cpu-shares={}", scheduler::worker::container_shares()),
    ]);
    // Its pages count toward the memory limit above.
    if let Some(shm) = j["requires"]["shm"].as_u64() {
        c.arg(format!("--shm-size={shm}g"));
    }
    if !has_secrets(j) {
        c.args([
            "--log-driver=json-file",
            "--log-opt=max-size=1m",
            "--log-opt=max-file=1",
        ]);
    }
    c.args(strings(&p["args"])?);
    if let Some(cpu) = j["executionArch"].as_str() {
        c.arg(format!("--platform={}", image_platform(cpu)));
    }
    c.args(strings(&p["mount"])?)
        .args(gpu)
        .args(["-w", "/work", "-e", "HOME=/work", "--init"])
        .args(strings(&p["runtime"])?)
        .args(["-c", p["command"].as_str().context("Missing command")?]);
    let Some(output) = patient(command(&mut c, None, 25))? else {
        return Ok(false);
    };
    if String::from_utf8_lossy(&output.stderr).contains("is already in use by container") {
        return Ok(false);
    }
    checked(output)?;
    Ok(true)
}

// After hub recovery a delivered assignment can arrive before its service
// credentials. Reconcile or cancel existing work, but defer creation and start.
fn waiting_for_services(j: &Value) -> bool {
    j["leases"].as_object().is_some_and(|leases| {
        leases
            .keys()
            .any(|alias| !j["endpoints"][alias].is_object())
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn reconcile(
    cfg: &Value,
    j: &Value,
    name: &str,
    marker: &Path,
    r: &mut Value,
    runtime: &mut Runtime,
    services: &mut Services,
    metrics: &mut metrics::Metrics,
    limits: &mut HashMap<String, f64>,
) -> Result<()> {
    set_running(r, false);
    let state = docker(
        cfg,
        &[
            "ps",
            "-a",
            "--filter",
            &format!("name=^/{name}$"),
            "--format",
            "{{.State}}",
        ],
    )?;
    let mut phase = match state.as_str() {
        "" => 0,
        "created" => 1,
        "running" => 2,
        "paused" => 3,
        "exited" | "dead" => 4,
        _ => 5,
    };
    // A start that ran out of time took its marker back, and may still have worked.
    if phase >= 2 && !marker.exists() {
        claim(marker)?;
    }
    let is_listener = truth(&j["runner"]);
    let (retire, stale) = if is_listener {
        listener::check_retirement(cfg, j, name, marker, phase, r)
    } else {
        (false, false)
    };
    let limit = j["limit"].as_f64().unwrap_or_default();
    loop {
        match scheduler::worker_action(
            phase,
            j["status"] == "cancelling",
            phase <= 1 && marker.exists(),
            limit > 0.,
            retire,
        ) {
            // CPU can be reclaimed between assignment and the first launch.
            // Starting and immediately pausing would still execute user code.
            1 | 2 if limit <= 0. || waiting_for_services(j) => return Ok(()),
            1 => {
                if is_listener {
                    if services.sweeping() {
                        return Ok(());
                    }
                    claim(marker)?;
                    let start = Instant::now();
                    if listener::enroll(cfg, j, name, services).is_err() {
                        let _ = docker(cfg, &["rm", "-f", name]);
                        r["error"] = json!("Runner enrollment failed. Check the runner image, broker connectivity and repository permissions.")
                    }
                    stamp(r, "createMs", start);
                    return Ok(());
                }
                let Some(prepared) = services.prepare(j, r)? else {
                    return Ok(());
                };
                let gpu = if truth(&j["requires"]["gpuMemory"]) {
                    match runtime.check_gpu(j) {
                        Ok(args) => args,
                        Err(_) => {
                            r["error"] = json!("GPU unavailable at start");
                            return Ok(());
                        }
                    }
                } else {
                    vec![]
                };
                let start = Instant::now();
                let created = create(cfg, j, name, &prepared, &gpu);
                stamp(r, "createMs", start);
                if !created? {
                    return Ok(());
                }
                phase = 1;
            }
            2 => {
                claim(marker)?;
                if has_secrets(j) {
                    if crate::services::start_secret(cfg, j, name).is_err() {
                        let _ = docker(cfg, &["rm", "-f", name]);
                        r["error"] = json!("Secret delivery failed. Check worker grant and files.");
                        return Ok(());
                    }
                } else if patient(docker(cfg, &["start", name]))?.is_none() {
                    fs::remove_file(marker)?;
                    return Ok(());
                }
                phase = 2;
            }
            3 => {
                r["error"] = json!("Interrupted assignment. Verify before retrying.");
                return Ok(());
            }
            4 => {
                r["exit"] = json!(137);
                return Ok(());
            }
            action @ (5 | 6) => {
                docker(cfg, &[if action == 5 { "kill" } else { "pause" }, name])?;
                if retire && action == 5 {
                    r["runnerRetired"] = json!(true);
                    r["log"] = json!(if stale {
                        "Replaced offline GitHub listener"
                    } else {
                        "Disabled idle GitHub listener"
                    });
                }
                return Ok(());
            }
            7 => {
                docker(cfg, &["unpause", name])?;
                phase = 2
            }
            action => {
                if phase == 2 {
                    metrics.sample(cfg, name, j);
                }
                let next_centis = scheduler::worker::container_cpu_centis(to_centis(limit));
                let cached_centis = limits
                    .get(name)
                    .map(|&v| scheduler::worker::container_cpu_centis(to_centis(v)))
                    .unwrap_or(0);
                if scheduler::worker::should_update_limit(phase, cached_centis, next_centis) {
                    docker(
                        cfg,
                        &[
                            "update",
                            &format!("--cpus={}", next_centis as f64 / 100.0),
                            name,
                        ],
                    )?;
                    limits.insert(name.into(), limit);
                }
                if has_secrets(j) {
                    r["log"] = json!("Output disabled for secret jobs.")
                } else if !is_listener {
                    r["log"] = json!(tail(&logs(cfg, name, "200")?, 12000))
                }
                if action == 8 {
                    let summary = docker(
                        cfg,
                        &[
                            "inspect",
                            "-f",
                            "{{.State.ExitCode}}|{{.State.StartedAt}}|{{.State.FinishedAt}}",
                            name,
                        ],
                    )?;
                    let exit = metrics::exit(r, &summary)?;
                    if !list(&j["caches"]).is_empty() {
                        services.finish(j, r, exit)?
                    } else {
                        r["exit"] = json!(exit)
                    }
                } else if state == "running" {
                    // A successful start or unpause alone is not a live observation.
                    set_running(r, true);
                }
                return Ok(());
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_container_still_being_created_is_no_failure() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let engine = tmp.path().join("docker");
        let prepared =
            json!({"network":"none","args":[],"mount":[],"runtime":[IMAGE,"sh"],"command":"true"});
        let create = |says: &str| {
            std::fs::write(&engine, format!("#!/bin/sh\necho '{says}' >&2\nexit 1\n"))?;
            std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o700))?;
            let cfg = json!({"docker":engine,"args":[]});
            create(&cfg, &json!({"ram":1,"limit":1}), "job", &prepared, &[])
        };
        let taken = "Error response from daemon: Conflict. The container name \"/job\" is already in use by container \"01eb\".";
        assert!(!create(taken)?);
        assert!(create("Error response from daemon: No such image").is_err());
        Ok(())
    }
    #[test]
    fn a_call_that_ran_out_of_time_is_no_failure() -> Result<()> {
        let run = |script: &str| {
            let mut cmd = Command::new("sh");
            patient(command(cmd.args(["-c", script]), None, 1).and_then(checked))
        };
        assert_eq!(run("sleep 5")?, None);
        assert_eq!(run("echo up")?.as_deref(), Some("up"));
        assert!(run("exit 1").is_err());
        Ok(())
    }
    #[test]
    fn only_the_process_limit_follows_the_request() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let engine = tmp.path().join("docker");
        std::fs::write(&engine, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$0.log\"\n")?;
        std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o700))?;
        let cfg = json!({"docker":engine,"args":[]});
        let prepared =
            json!({"network":"none","args":[],"mount":[],"runtime":[IMAGE,"sh"],"command":"true"});
        let args = |requires: Value| -> Result<Vec<String>> {
            let j = json!({"os":"linux","ram":1,"limit":1,"requires":requires});
            create(&cfg, &j, "job", &prepared, &[])?;
            let log = std::fs::read_to_string(tmp.path().join("docker.log"))?;
            Ok(log.lines().map(str::to_owned).collect())
        };
        let default = args(Value::Null)?;
        assert_eq!(default, args(json!({"cpu":1}))?);
        for fixed in [
            "--pids-limit=128",
            "--read-only",
            "--network=none",
            "1000:1000",
            "/tmp:rw,size=128m",
        ] {
            assert!(default.iter().any(|a| a == fixed), "{fixed}");
        }
        for pids in [1, 512, 2048] {
            let raised = args(json!({"pids":pids}))?;
            let expected: Vec<_> = default
                .iter()
                .map(|a| a.replace("--pids-limit=128", &format!("--pids-limit={pids}")))
                .collect();
            assert_eq!(raised, expected);
        }
        for bad in [
            json!(0),
            json!(-1),
            json!(2049),
            json!(1.5),
            json!("512"),
            json!(1u64 << 32),
        ] {
            assert!(args(json!({"pids":bad})).is_err(), "{bad}");
        }
        let shared = args(json!({"shm":4}))?;
        assert!(shared.contains(&"--shm-size=4g".into()));
        assert_eq!(shared.len(), default.len() + 1);
        assert!(pids_limit(&json!({"os":"macos","requires":{"pids":512}})).is_err());
        Ok(())
    }

    #[test]
    fn volume_create_ready_ack_and_crash_recovery() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let engine = root.join("docker");
        fs::write(
            &engine,
            format!(
                r#"#!/bin/sh
echo "$*" >> "{log}"
case "$1 $2" in
  "volume create") touch "{exists}" ;;
  "run --rm") [ ! -f "{fail_chown}" ] || exit 1 ;;
  *) exit 1 ;;
esac
"#,
                log = root.join("docker.log").display(),
                exists = root.join("exists").display(),
                fail_chown = root.join("fail_chown").display(),
            ),
        )?;
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700))?;
        let cfg = json!({"docker": engine, "args": []});
        let id = crate::util::new_id();
        let creating = json!({"id": id, "status": "creating"});
        let ready = json!({"id": id, "status": "ready"});

        // Failing chown never marks volume ready.
        fs::write(root.join("fail_chown"), "")?;
        let mut reported = json!({});
        assert!(volume(&cfg, &creating, &mut reported).is_err());
        assert!(reported[&id].is_null());

        // Worker crash recovery (empty inventory) or retry over stale error re-initializes cleanly.
        fs::remove_file(root.join("fail_chown"))?;
        reported[&id] = json!({"error": "prior failure"});
        volume(&cfg, &creating, &mut reported)?;
        assert_eq!(reported[&id], json!({"ready": true}));

        // Repeated creating offer while ready is pending must not re-run Docker.
        let before = fs::read_to_string(root.join("docker.log"))?;
        volume(&cfg, &creating, &mut reported)?;
        assert_eq!(fs::read_to_string(root.join("docker.log"))?, before);

        // Once hub acknowledges ready, clear the report so it is not replayed forever.
        volume(&cfg, &ready, &mut reported)?;
        assert!(reported.as_object().unwrap().is_empty());
        assert_eq!(fs::read_to_string(root.join("docker.log"))?, before);
        Ok(())
    }

    #[test]
    fn volume_delete_handles_errors_races_crashes_and_clears_ack_error() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let engine = root.join("docker");
        let id = crate::util::new_id();
        let name = format!("hydra-w-{id}");
        fs::write(
            &engine,
            format!(
                r#"#!/bin/sh
echo "$*" >> "{log}"
case "$1 $2" in
  "volume ls") [ -f "{exists}" ] && echo "{name}" || true ;;
  "volume rm")
    if [ -f "{busy}" ]; then exit 1; fi
    rm -f "{exists}"
    if [ -f "{race}" ]; then exit 1; fi
    ;;
  *) exit 1 ;;
esac
"#,
                log = root.join("docker.log").display(),
                exists = root.join("exists").display(),
                busy = root.join("busy").display(),
                race = root.join("race").display(),
            ),
        )?;
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700))?;
        let cfg = json!({"docker": engine, "args": []});
        let deleting = json!({"id": id, "status": "deleting"});

        // Reject invalid volume IDs without touching Docker.
        let mut reported = json!({});
        assert!(volume(
            &cfg,
            &json!({"id": "bad", "status": "deleting"}),
            &mut reported
        )
        .is_err());
        assert!(!root.join("docker.log").exists());

        // In-use volume fails without marking removed; hub error ack clears stale error.
        fs::write(root.join("exists"), "")?;
        fs::write(root.join("busy"), "")?;
        assert!(volume(&cfg, &deleting, &mut reported).is_err());
        assert!(reported[&id].is_null());
        reported[&id] = json!({"error": "Docker could not initialize or remove this volume"});
        volume(&cfg, &json!({"id": id, "status": "error"}), &mut reported)?;
        assert!(reported.as_object().unwrap().is_empty());

        // Raced removal where rm returns error after volume disappears still reports removed.
        fs::remove_file(root.join("busy"))?;
        fs::write(root.join("race"), "")?;
        volume(&cfg, &deleting, &mut reported)?;
        assert_eq!(reported[&id], json!({"removed": true}));

        // Worker crash after removal (empty local report, absent Docker volume) stays idempotent.
        let mut restarted = json!({});
        volume(&cfg, &deleting, &mut restarted)?;
        assert_eq!(restarted[&id], json!({"removed": true}));
        Ok(())
    }

    #[test]
    fn empty_secrets_do_not_silence_logs_while_secret_jobs_stay_protected() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let engine = root.join("docker");
        let log_file = root.join("docker.log");
        fs::write(
            &engine,
            format!(
                r#"#!/bin/sh
printf '%s\n' "$*" >> "{log}"
case "$1" in
  create) exit 0 ;;
  ps) echo "exited" ;;
  logs) echo "container output" ;;
  inspect) echo "137|2026-01-01T00:00:00Z|2026-01-01T00:00:05Z" ;;
  *) exit 1 ;;
esac
"#,
                log = log_file.display(),
            ),
        )?;
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700))?;
        let cfg = json!({"root": root, "node": "test", "docker": engine, "args": [], "inferenceOnly": true});
        let prepared =
            json!({"network":"none","args":[],"mount":[],"runtime":[IMAGE,"sh"],"command":"true"});

        // Empty secrets array behaves as a non-secret job during create; non-empty omits json-file.
        create(
            &cfg,
            &json!({"ram":1,"limit":1,"secrets":[]}),
            "job",
            &prepared,
            &[],
        )?;
        let create_empty = fs::read_to_string(&log_file)?;
        assert!(
            create_empty.contains("--log-driver=json-file"),
            "{create_empty}"
        );
        fs::write(&log_file, "")?;
        create(
            &cfg,
            &json!({"ram":1,"limit":1,"secrets":["MY_TOKEN"]}),
            "job",
            &prepared,
            &[],
        )?;
        let create_secret = fs::read_to_string(&log_file)?;
        assert!(
            !create_secret.contains("--log-driver=json-file"),
            "{create_secret}"
        );

        let mut runtime = Runtime::new(&cfg)?;
        let mut services = Services::new(&cfg)?;
        let mut metrics = metrics::Metrics::new(&cfg);
        let mut limits = HashMap::new();
        let marker = root.join("marker");
        claim(&marker)?;

        // The worker must never even request logs for secret jobs.
        for (secrets, protected) in [
            (json!([]), false),
            (Value::Null, false),
            (json!(["MY_TOKEN"]), true),
            (json!([""]), true),
            (json!(true), true),
            (json!("TOKEN"), true),
        ] {
            fs::write(&log_file, "")?;
            let job = json!({"status":"cancelling","limit":1,"secrets":secrets});
            let mut run = json!({});
            reconcile(
                &cfg,
                &job,
                "hydra-j-test",
                &marker,
                &mut run,
                &mut runtime,
                &mut services,
                &mut metrics,
                &mut limits,
            )?;
            assert_eq!(run["exit"], json!(137));
            let expected = if protected {
                "Output disabled for secret jobs."
            } else {
                "container output\n"
            };
            assert_eq!(run["log"], expected);
            assert_eq!(
                fs::read_to_string(&log_file)?.contains("logs --tail"),
                !protected
            );
        }
        Ok(())
    }
}
