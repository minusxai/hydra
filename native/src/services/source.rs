// Only authenticated, pinned repository objects cross the checkout boundary.
// The guest gets a plain archive, without tokens, remotes or host Git config.
use super::*;
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::{OnceLock, Weak},
};
use tempfile::TempDir;
use wait_timeout::ChildExt;

fn valid_repo(c: &Value) -> bool {
    c["id"].as_u64().is_some_and(|id| id > 0)
        && matches(
            r"^[a-zA-Z0-9_-]+/[a-zA-Z0-9_-][a-zA-Z0-9_.-]*$",
            s(&c["repo"]),
        )
        && ["root", "git", "gh"]
            .iter()
            .all(|k| Path::new(s(&c[k])).is_absolute())
}
fn verify_fields(c: &Value, j: &Value) -> Result<()> {
    let id = if j["sourceId"].is_null() {
        &j["repoId"]
    } else {
        &j["sourceId"]
    };
    let sha = |v: &Value| matches(r"^[a-f0-9]{40}$", s(v));
    ensure!(
        valid_repo(c)
            && c["id"] == *id
            && c["repo"] == j["repo"]
            && uuid(s(&j["id"]))
            && sha(&j["sha"])
            && matches!(
                s(&j["event"]),
                "push" | "pull_request" | "workflow_dispatch" | "schedule"
            )
            && (j["event"] != "pull_request"
                || (j["number"].as_u64().is_some_and(|n| n > 0)
                    && sha(&j["merge"])
                    && sha(&j["base"]))),
        "Invalid repository assignment"
    );
    Ok(())
}
pub(super) fn repository<'a>(cfg: &'a Value, j: &Value) -> Result<&'a Value> {
    let c = arr(&cfg["repositories"])
        .iter()
        .find(|c| c["id"] == j["sourceId"])
        .context("No source grant")?;
    verify_fields(c, j)?;
    Ok(c)
}
fn valid_files(g: &Value) -> bool {
    g["files"].as_object().is_some_and(|files| {
        (1..=16).contains(&files.len())
            && files.iter().all(|(k, v)| {
                matches("^[A-Z_][A-Z0-9_]{0,63}$", k) && Path::new(s(v)).is_absolute()
            })
    })
}
pub fn capabilities(cfg: &Value) -> Value {
    let mut lane_ids = vec![];
    let mut source_ids = vec![];
    let mut secrets = vec![];
    let mut builds = json!({});
    let mut guest = json!({});
    for c in arr(&cfg["repositories"]).iter().filter(|c| valid_repo(c)) {
        source_ids.push(&c["id"]);
        if !arr(&c["builds"]).is_empty() {
            builds[c["id"].to_string()] = c["builds"].clone();
        }
        if !s(&c["distro"]).is_empty()
            && !s(&c["users"]["pull_request"]).is_empty()
            && !s(&c["users"]["push"]).is_empty()
            && !arr(&c["lanes"]).is_empty()
        {
            lane_ids.push(&c["id"]);
            guest[c["id"].to_string()] = c["lanes"].clone();
        }
        for g in arr(&c["secretJobs"]).iter().filter(|g| valid_files(g)) {
            for k in g["files"].as_object().unwrap().keys() {
                secrets.push(digest(&json!([
                    c["id"],
                    c["repo"],
                    g["workflow"],
                    g["job"],
                    k
                ])));
            }
        }
    }
    let volumes: Vec<_> = cfg["volumes"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| {
            let p = Path::new(s(v));
            (p.is_absolute() && p.is_dir()).then_some(k)
        })
        .collect();
    let writable: Vec<_> = volumes
        .iter()
        .filter(|k| {
            arr(&cfg["writableVolumes"])
                .iter()
                .any(|v| s(v) == k.as_str())
        })
        .collect();
    json!({"volumes":volumes,"writableVolumes":writable,"sourceIds":source_ids,"secretJobs":secrets,"imageBuilds":builds,"guestLanes":guest,"repositoryIds":lane_ids})
}
pub fn mounts(cfg: &Value, spec: &Value, mac: bool) -> Result<Vec<String>> {
    ensure!(
        spec.is_null() || spec.is_array() && arr(spec).len() <= 8,
        "Invalid mount list"
    );
    let mut seen = Vec::<String>::new();
    let mut out = Vec::new();
    for item in arr(spec) {
        let raw = s(item);
        ensure!(
            matches(
                r"^[a-z][a-z0-9_-]{0,62}:/[A-Za-z0-9_-]+(/[A-Za-z0-9_-]+)*:(ro|rw)$",
                raw
            ),
            "Invalid mount"
        );
        let mut fields = raw.split(':');
        let (key, target, mode) = (
            fields.next().unwrap(),
            fields.next().unwrap(),
            fields.next().unwrap(),
        );
        let mac_ok = matches(r"^/Volumes/[a-zA-Z0-9_-]+$", target);
        let linux_ok = !matches(
            r"^/(bin|dev|etc|lib[0-9]*|proc|root|run|sbin|sys|tmp|usr|var|work)(/|$)",
            target,
        );
        let overlaps_prior = seen.iter().any(|a| overlap(a, target));
        let path = Path::new(s(&cfg["volumes"][key]));
        let host_dir_valid = path.is_absolute() && path.is_dir();
        let is_ro = mode == "ro";
        let in_writable = arr(&cfg["writableVolumes"]).iter().any(|k| k == key);
        if !scheduler::services::mount_admit(scheduler::services::MountInput {
            count: out.len() as u32,
            is_mac: mac,
            mac_volumes_ok: mac_ok,
            linux_safe_target: linux_ok,
            overlaps_prior,
            host_dir_valid,
            is_ro,
            in_writable,
        }) {
            ensure!(
                if mac { mac_ok } else { linux_ok },
                "Invalid guest mount point"
            );
            ensure!(!overlaps_prior, "Overlapping mounts");
            bail!("Volume unavailable");
        }
        seen.push(target.into());
        out.push(raw.to_string());
    }
    Ok(out)
}
pub(super) fn docker_mounts(cfg: &Value, spec: &Value) -> Result<Vec<String>> {
    let mut args = vec![];
    for raw in mounts(cfg, spec, false)? {
        let mut parts = raw.split(':');
        let (key, target, mode) = (
            parts.next().unwrap(),
            parts.next().unwrap(),
            parts.next().unwrap(),
        );
        let path = fs::canonicalize(s(&cfg["volumes"][key]))?;
        let from = path
            .to_str()
            .context("Invalid bind mount")?
            .trim_start_matches(r"\\?\");
        ensure!(!from.contains(','), "Invalid bind mount");
        let ro = if mode == "ro" { ",readonly" } else { "" };
        args.extend([
            "--mount".into(),
            format!("type=bind,source={from},target={target}{ro}"),
        ]);
    }
    Ok(args)
}
pub(super) fn runtime(cfg: &Value, j: &Value, built: Option<&str>) -> Result<Vec<String>> {
    let mut args = vec![];
    if j["checkout"] == true {
        let c = repository(cfg, j)?;
        args.extend(["-e".into(), format!("HYDRA_EVENT_NAME={}", s(&j["event"]))]);
        if !j["receivedAt"].is_null() {
            let when = &j["receivedAt"];
            args.extend([
                "-e".into(),
                format!(
                    "HYDRA_STARTED_AT={}",
                    when.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| when.to_string())
                ),
            ]);
        }
        let has_image = built.is_some() || !c["image"].is_null();
        let image = built.unwrap_or(s(&c["image"]));
        let valid_image = has_image && matches("^[a-z0-9][a-zA-Z0-9./:@_-]{0,511}$", image);
        if j["localOnly"] == true && has_image {
            ensure!(valid_image, "Invalid runtime image");
        }
        if scheduler::services::use_repo_image(
            j["checkout"] == true,
            j["localOnly"] == true,
            has_image,
            valid_image,
        ) {
            args.extend(strings(&["--pull=never", "--entrypoint", "/bin/sh", image]));
            return Ok(args);
        }
    }
    args.extend(strings(&[IMAGE, "sh"]));
    Ok(args)
}

// A lock per repository serializes updates. Only overlapping requests with
// identical workflow, trigger and parent IDs may reuse one verified commit.
type Mirror = Mutex<Option<(Value, String)>>;
static MIRRORS: OnceLock<Mutex<HashMap<String, Weak<Mirror>>>> = OnceLock::new();
pub fn verified_revision(c: &Value, j: &Value) -> Result<(String, String)> {
    verify_fields(c, j)?;
    let dir = Path::new(s(&c["root"]))
        .join(format!("repository-{}.git", c["id"]))
        .to_string_lossy()
        .into_owned();
    let mirror = {
        let mut all = MIRRORS.get_or_init(Default::default).lock().unwrap();
        let slot = all.entry(dir.clone()).or_default();
        slot.upgrade().unwrap_or_else(|| {
            let m = Arc::new(Mirror::default());
            *slot = Arc::downgrade(&m);
            m
        })
    };
    let mut guard = mirror.lock().unwrap();
    let key = json!([
        c["repo"],
        j["workflow"],
        j["event"],
        j["number"],
        j["base"],
        j["merge"],
        j["sha"]
    ]);
    if let Some((prev, commit)) = guard.as_ref() {
        if !j["workflow"].is_null() && *prev == key {
            return Ok((dir, commit.clone()));
        }
    }
    let git = |args: &[&str]| -> Result<String> {
        let output = command(
            Command::new(s(&c["git"]))
                .env("GIT_TERMINAL_PROMPT", "0")
                .args(args),
            None,
            120,
        )?;
        ensure!(
            output.status.success(),
            "Could not fetch or verify repository revision"
        );
        Ok(String::from_utf8(output.stdout)?.trim().into())
    };
    git(&["init", "--bare", &dir])?;
    let pr = j["event"] == "pull_request";
    let branch = if pr {
        format!("refs/pull/{}/merge", j["number"])
    } else {
        "refs/heads/main".into()
    };
    let target = "refs/hydra/latest";
    git(&[
        "-C",
        &dir,
        "-c",
        "credential.helper=",
        "-c",
        &format!(
            "credential.helper={} auth git-credential",
            s(&c["gh"]).replace('\\', "/")
        ),
        "fetch",
        "--no-tags",
        "--no-auto-maintenance",
        "--no-write-fetch-head",
        &format!("https://github.com/{}.git", s(&c["repo"])),
        &format!("+{branch}:{target}"),
    ])?;
    let (commit, pr_exact_parents, main_is_ancestor) = if pr {
        let merge = s(&j["merge"]);
        let exact = git(&["-C", &dir, "show", "-s", "--format=%H %P", target])?
            == format!("{merge} {} {}", s(&j["base"]), s(&j["sha"]));
        (merge, exact, false)
    } else {
        let anc = git(&[
            "-C",
            &dir,
            "merge-base",
            "--is-ancestor",
            s(&j["sha"]),
            target,
        ])
        .is_ok();
        (s(&j["sha"]), false, anc)
    };
    ensure!(
        scheduler::services::revision_verified(pr, pr_exact_parents, main_is_ancestor),
        if pr {
            "Pull request merge or parents changed"
        } else {
            "Could not fetch or verify repository revision"
        }
    );
    *guard = Some((key, commit.to_owned()));
    Ok((dir, commit.to_owned()))
}

fn archive(c: &Value, j: &Value, path: &Path) -> Result<()> {
    let (dir, commit) = verified_revision(c, j)?;
    let output = command(
        Command::new(s(&c["git"]))
            .args(["-C", &dir, "archive", "--output"])
            .arg(path)
            .arg(format!("{commit}^{{tree}}")),
        None,
        120,
    )?;
    ensure!(output.status.success(), "Could not archive verified source");
    Ok(())
}
pub fn stage_guest(cfg: &Value, j: &Value) -> Result<TempDir> {
    ensure!(j["checkout"] == true, "Checkout required");
    let c = repository(cfg, j)?;
    let root = std::path::absolute(s(&cfg["root"]))?;
    let dir = tempfile::Builder::new()
        .prefix(&format!("hydra-src-{}-", s(&j["id"])))
        .rand_bytes(36)
        .tempdir_in(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
    }
    archive(c, j, &dir.path().join("source.tar"))?;
    Ok(dir)
}
/// The files a pull request changes on its base, one per line. A renamed file is
/// listed under both names. None for other events, and for a list too long to
/// pass on a command line.
pub(super) fn changed_files(
    cfg: &Value,
    j: &Value,
    (dir, commit): &(String, String),
) -> Result<Option<String>> {
    if j["event"] != "pull_request" {
        return Ok(None);
    }
    let out = command(
        Command::new(s(&repository(cfg, j)?["git"])).args([
            "-C",
            dir,
            "diff",
            "--name-only",
            "--no-renames",
            &format!("{commit}^1"),
            commit,
        ]),
        None,
        120,
    )?;
    ensure!(out.status.success(), "Could not list the changed files");
    let files = String::from_utf8(out.stdout)?.trim_end().to_owned();
    Ok((files.len() <= 8192).then_some(files))
}
pub(super) fn stage_linux(
    cfg: &Value,
    j: &Value,
    label: &str,
    (dir, commit): &(String, String),
) -> Result<String> {
    let c = repository(cfg, j)?;
    let name = format!("hydra-src-{}-{}", s(&j["id"]), Uuid::new_v4());
    let owner = source_label(label);
    docker(cfg, &["volume", "create", "--label", &owner, &name])?;
    let mut helper = docker_command(cfg);
    helper.args(["run","--rm","-i","--name",&name,"--label",&owner,"--network=none","--read-only",
        "--security-opt=no-new-privileges","--cpus=1","--memory=1g","--cap-drop=ALL","--cap-add=CHOWN",
        "--cap-add=SETUID","--cap-add=SETGID","-v",&format!("{name}:/work:nocopy"),IMAGE,"sh","-ec",
        "chown 1000:1000 /work && exec setpriv --reuid=1000 --regid=1000 --clear-groups tar -C /work --extract --ignore-zeros --no-same-owner --no-same-permissions"])
        .stdout(Stdio::null()).stderr(Stdio::null());
    // Pipe the archive directly into the guest, so large repositories are
    // never buffered in worker memory or materialized on the host.
    let stream = (|| -> Result<()> {
        let mut git = Command::new(s(&c["git"]));
        crate::proc::hide_window(&mut git);
        let mut archive = git
            .args(["-C", dir, "archive", &format!("{commit}^{{tree}}")])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let staged = (|| -> Result<()> {
            let mut child = helper.stdin(archive.stdout.take().unwrap()).spawn()?;
            // Command keeps the parent descriptor alive until it is dropped.
            drop(helper);
            let exit = child.wait_timeout(Duration::from_secs(DOCKER_LIMIT));
            if !matches!(exit,Ok(Some(status)) if status.success()) {
                let _ = child.kill();
                let _ = child.wait();
                bail!("Source extraction failed");
            }
            ensure!(
                archive
                    .wait_timeout(Duration::from_secs(5))?
                    .is_some_and(|x| x.success()),
                "Archive failed"
            );
            Ok(())
        })();
        if staged.is_err() {
            let _ = archive.kill();
            let _ = archive.wait();
        }
        staged
    })();
    if stream.is_err() {
        let _ = docker(cfg, &["rm", "-f", &name]);
        let _ = docker(cfg, &["volume", "rm", &name]);
        bail!("Failed to stage source");
    }
    Ok(name)
}
fn source_label(label: &str) -> String {
    format!(
        "hydra.source={}",
        hex::encode(Sha256::digest(label.as_bytes()))
    )
}
fn keeps_source(j: &Value) -> bool {
    j["checkout"] == true || (j["status"] == "cancelling" && j["checkout"].is_null())
}

pub(super) fn sweep(cfg: &Value, jobs: &[Value], label: &str) -> Result<()> {
    let filter = format!("label={}", source_label(label));
    let stale = |name: &str| {
        matches(r"^hydra-src-[a-f0-9-]{36}-[a-zA-Z0-9_-]{36}$", name)
            && !jobs
                .iter()
                .any(|j| keeps_source(j) && s(&j["id"]) == &name[10..46])
    };
    for name in docker(
        cfg,
        &["ps", "-a", "--filter", &filter, "--format", "{{.Names}}"],
    )?
    .lines()
    .filter(|v| stale(v))
    {
        docker(cfg, &["rm", "-f", name])?;
    }
    for name in docker(cfg, &["volume", "ls", "--filter", &filter, "-q"])?
        .lines()
        .filter(|v| stale(v))
    {
        docker(cfg, &["volume", "rm", name])?;
    }
    for item in fs::read_dir(s(&cfg["root"]))? {
        let path: PathBuf = item?.path();
        if stale(s_path(&path)) && path.is_dir() {
            fs::remove_dir_all(path)?
        }
    }
    Ok(())
}
fn s_path(path: &Path) -> &str {
    path.file_name().and_then(|v| v.to_str()).unwrap_or("")
}

fn secret_grant<'a>(cfg: &'a Value, j: &Value) -> Result<&'a Value> {
    let c = repository(cfg, j)?;
    let g = arr(&c["secretJobs"])
        .iter()
        .find(|g| valid_files(g) && g["workflow"] == j["workflowPath"] && g["job"] == j["key"]);
    let keys = arr(&j["secrets"]);
    let unique_keys = keys.iter().map(s).collect::<HashSet<_>>().len() == keys.len();
    let all_keys_granted =
        unique_keys && g.is_some_and(|grant| keys.iter().all(|k| !grant["files"][s(k)].is_null()));
    ensure!(
        scheduler::services::secret_job_admit(scheduler::services::SecretJobInput {
            has_repo_grant: true,
            has_job_grant: g.is_some(),
            checkout: j["checkout"] == true,
            local_only: j["localOnly"] == true,
            is_linux: j["os"] == "linux",
            has_volume: !s(&j["volume"]).is_empty(),
            pr_number: j["number"].as_u64().unwrap_or_default(),
            has_merge: !s(&j["merge"]).is_empty(),
            allowed_event: matches!(s(&j["event"]), "push" | "schedule"),
            no_caches: arr(&j["caches"]).is_empty(),
            no_volumes: arr(&j["volumes"]).is_empty(),
            no_services: j["services"].as_object().is_none_or(|m| m.is_empty()),
            key_count: keys.len() as u32,
            all_keys_granted,
        }),
        "Secret job not granted"
    );
    Ok(g.unwrap())
}
pub(super) fn secret_runtime(cfg: &Value, j: &Value) -> Result<(String, Vec<String>, String)> {
    let grant = secret_grant(cfg, j)?;
    let args = strings(&[
        "-i",
        "--log-driver=none",
        "--tmpfs",
        "/run/secrets:rw,noexec,nosuid,nodev,size=2m,uid=1000,gid=1000,mode=0700",
        "-e",
        &format!("HYDRA_SHA={}", s(&j["sha"])),
    ]);
    let script = format!(
        r#"set -e
umask 077
for file in {}; do
  IFS= read -r line
  printf '%s' "$line" | base64 -d > "/run/secrets/$file"
  test -s "/run/secrets/$file"
done
unset line file
printf R
exec </dev/null >/dev/null 2>&1
{}"#,
        arr(&j["secrets"])
            .iter()
            .map(s)
            .collect::<Vec<_>>()
            .join(" "),
        s(&j["command"])
    );
    Ok((
        if grant["network"] == true {
            "bridge"
        } else {
            "none"
        }
        .into(),
        args,
        script,
    ))
}
pub fn start_secret(cfg: &Value, j: &Value, name: &str) -> Result<()> {
    use base64::Engine;
    use std::io::Read;
    let grant = secret_grant(cfg, j)?;
    let mut input = Vec::new();
    for key in arr(&j["secrets"]) {
        let path = s(&grant["files"][s(key)]);
        let info = fs::metadata(path)?;
        ensure!(
            scheduler::services::valid_secret_file_len(info.is_file(), info.len()),
            "Invalid secret file"
        );
        let file = fs::read(path)?;
        ensure!(
            scheduler::services::valid_secret_file_len(true, file.len() as u64),
            "Invalid secret file"
        );
        input.extend(
            base64::engine::general_purpose::STANDARD
                .encode(file)
                .as_bytes(),
        );
        input.push(b'\n');
    }
    let mut child = docker_command(cfg)
        .args(["start", "-ai", name])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut b = [0];
        let ok = stdin.write_all(&input).is_ok();
        drop(stdin);
        let _ = tx.send(ok && stdout.read_exact(&mut b).is_ok() && b[0] == b'R');
    });
    if !rx.recv_timeout(Duration::from_secs(15)).unwrap_or(false) {
        let _ = child.kill();
        let _ = child.wait();
        bail!("Secret delivery failed")
    }
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn sweep_keeps_staged_sources_for_active_and_pending_stop_assignments() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let containers = root.join("containers");
        let volumes = root.join("volumes");
        fs::create_dir(&containers)?;
        fs::create_dir(&volumes)?;
        let engine = root.join("docker");
        fs::write(
            &engine,
            format!(
                r#"#!/bin/sh
set -eu
case "$1 $2" in
  "ps -a") ls "{containers}" ;;
  "rm -f") rm "{containers}/$3" ;;
  "volume ls") ls "{volumes}" ;;
  "volume rm") rm "{volumes}/$3" ;;
  *) exit 1 ;;
esac
"#,
                containers = containers.display(),
                volumes = volumes.display(),
            ),
        )?;
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700))?;
        let cfg = json!({"root": root, "docker": engine, "args": []});

        let make_staged = |job_id: &str| -> Result<String> {
            let name = format!("hydra-src-{job_id}-{}", Uuid::new_v4());
            fs::write(containers.join(&name), "")?;
            fs::write(volumes.join(&name), "")?;
            let dir = root.join(&name);
            fs::create_dir(&dir)?;
            fs::write(dir.join("source.tar"), "archive")?;
            Ok(name)
        };
        let present = |name: &str| {
            (
                containers.join(name).exists(),
                volumes.join(name).exists(),
                root.join(name).is_dir(),
            )
        };

        let running_id = Uuid::new_v4().to_string();
        let new_stop_id = Uuid::new_v4().to_string();
        let legacy_stop_id = Uuid::new_v4().to_string();
        let no_checkout_stop_id = Uuid::new_v4().to_string();
        let finished_id = Uuid::new_v4().to_string();

        let running_src = make_staged(&running_id)?;
        let new_stop_src = make_staged(&new_stop_id)?;
        let legacy_stop_src = make_staged(&legacy_stop_id)?;
        let no_checkout_stop_src = make_staged(&no_checkout_stop_id)?;
        let finished_src = make_staged(&finished_id)?;

        let jobs = vec![
            json!({"id": running_id, "status": "running", "checkout": true}),
            json!({"id": new_stop_id, "status": "cancelling", "checkout": true}),
            // Legacy pendingStops entry persisted before checkout was included.
            json!({"id": legacy_stop_id, "status": "cancelling"}),
            json!({"id": no_checkout_stop_id, "status": "cancelling", "checkout": false}),
        ];
        sweep(&cfg, &jobs, "worker-label")?;

        assert_eq!(present(&running_src), (true, true, true));
        assert_eq!(present(&new_stop_src), (true, true, true));
        assert_eq!(present(&legacy_stop_src), (true, true, true));
        assert_eq!(present(&no_checkout_stop_src), (false, false, false));
        assert_eq!(present(&finished_src), (false, false, false));

        // Once the pending stops are acknowledged and leave the offer, sweep removes them.
        sweep(&cfg, &jobs[..1], "worker-label")?;
        assert_eq!(present(&running_src), (true, true, true));
        assert_eq!(present(&new_stop_src), (false, false, false));
        assert_eq!(present(&legacy_stop_src), (false, false, false));
        Ok(())
    }
}
