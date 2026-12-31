// Build the image a repository's workflow declares. Its tag is a digest of what
// goes in, so jobs share one build until a declared file changes, and a pull
// request can only ever get an image made from the very files it names.
use super::*;
use std::io::Read;

const KEEP: usize = 4;
const LIMIT: Duration = Duration::from_secs(1800);
static BUILDS: Mutex<()> = Mutex::new(());

// Main never uses an image that a pull request built.
fn name(c: &Value, j: &Value) -> String {
    format!("hydra-image-{}-{}", c["id"], trust(s(&j["event"])))
}
/// Work on main opts in under one name, whichever event started it.
pub(crate) fn trust(event: &str) -> &'static str {
    if event == "pull_request" {
        "pull_request"
    } else {
        "push"
    }
}
fn inputs(j: &Value) -> Vec<&str> {
    let spec = &j["image"];
    std::iter::once(&spec["dockerfile"])
        .chain(arr(&spec["inputs"]))
        .map(s)
        .collect()
}
fn git(c: &Value, dir: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(s(&c["git"]));
    hide_window(&mut cmd);
    cmd.args(["-C", dir]).args(args);
    cmd
}
/// The tag names every declared file by mode, content and path, and the
/// attributes files, which change what `git archive` puts in the context.
pub(super) fn tag(c: &Value, j: &Value, dir: &str, commit: &str) -> Result<String> {
    let paths = inputs(j);
    let mut args = vec!["ls-tree", "-r", commit, "--"];
    args.extend(&paths);
    let out = command(&mut git(c, dir, &args), None, 30)?;
    ensure!(out.status.success(), "Could not list the image inputs");
    let listing = String::from_utf8(out.stdout)?;
    for path in &paths {
        ensure!(
            listing
                .lines()
                .filter_map(|line| line.split_once('\t'))
                .any(|(_, file)| overlap(file, path)),
            "Image input {path} is not in this revision"
        );
    }
    let out = command(&mut git(c, dir, &["ls-tree", "-r", commit]), None, 30)?;
    ensure!(out.status.success(), "Could not list the image inputs");
    let all = String::from_utf8(out.stdout)?;
    let attributes: Vec<_> = all
        .lines()
        .filter(|line| line.ends_with("\t.gitattributes") || line.ends_with("/.gitattributes"))
        .collect();
    let key = digest(&json!([
        s(&j["image"]["dockerfile"]),
        s(&j["executionArch"]),
        listing,
        attributes
    ]));
    Ok(format!("{}:{key}", name(c, j)))
}
fn present(cfg: &Value, tag: &str) -> bool {
    docker(cfg, &["image", "inspect", "--format", "{{.Id}}", tag]).is_ok()
}
/// The image's tag, with the directory and commit it was built from.
pub(super) fn ensure(ctx: &ContextData, j: &Value) -> Result<Option<(String, (String, String))>> {
    if j["image"].is_null() {
        return Ok(None);
    }
    let cfg = &ctx.cfg;
    let c = source::repository(cfg, j)?;
    ensure!(
        j["localOnly"] == true && j["checkout"] == true && j["os"] == "linux",
        "Invalid image job"
    );
    ensure!(
        arr(&c["builds"]).iter().any(|v| v == trust(s(&j["event"]))),
        "This device does not build images for {} jobs",
        trust(s(&j["event"]))
    );
    let (dir, commit) = verified_revision(c, j)?;
    let tag = tag(c, j, &dir, &commit)?;
    // From here on no other build may prune it.
    ctx.images
        .lock()
        .unwrap()
        .insert(s(&j["id"]).to_owned(), tag.clone());
    let _turn = loop {
        ensure!(ctx.active(j), "Cancelled");
        if present(cfg, &tag) {
            return Ok(Some((tag, (dir, commit))));
        }
        match BUILDS.try_lock() {
            Ok(turn) => break turn,
            Err(std::sync::TryLockError::Poisoned(turn)) => break turn.into_inner(),
            Err(_) => thread::sleep(Duration::from_millis(250)),
        }
    };
    // The build this one waited for may have been the same.
    if !present(cfg, &tag) {
        build(ctx, c, j, &dir, &commit, &tag)?;
        prune(ctx, &tag);
    }
    Ok(Some((tag, (dir, commit))))
}
fn build(
    ctx: &ContextData,
    c: &Value,
    j: &Value,
    dir: &str,
    commit: &str,
    tag: &str,
) -> Result<()> {
    let mut args = vec!["archive", commit, "--"];
    args.extend(inputs(j));
    let mut context = git(c, dir, &args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut cmd = docker_command(&ctx.cfg);
    cmd.env("BUILDKIT_PROGRESS", "plain").arg("build");
    if !s(&j["executionArch"]).is_empty() {
        cmd.arg(format!(
            "--platform={}",
            network::platform(s(&j["executionArch"]))
        ));
    }
    let child = cmd
        .args(["--tag", tag, "--file", s(&j["image"]["dockerfile"]), "-"])
        .stdin(context.stdout.take().unwrap())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    drop(cmd);
    let result = child.map_err(Into::into).and_then(|mut child| {
        let mut stderr = child.stderr.take().unwrap();
        let said = Arc::new(Mutex::new(Vec::new()));
        let heard = said.clone();
        thread::spawn(move || {
            let mut chunk = [0; 4096];
            while let Ok(n @ 1..) = stderr.read(&mut chunk) {
                let mut said = heard.lock().unwrap();
                said.extend_from_slice(&chunk[..n]);
                let extra = said.len().saturating_sub(1500);
                said.drain(..extra);
            }
        });
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            let late = start.elapsed() > LIMIT;
            if late || !ctx.active(j) {
                let _ = child.kill();
                let _ = child.wait();
                bail!(if late {
                    "Image build took over 30 minutes"
                } else {
                    "Cancelled"
                });
            }
            thread::sleep(Duration::from_millis(250));
        };
        ensure!(
            status.success(),
            "Image build failed\n{}",
            String::from_utf8_lossy(&said.lock().unwrap()).trim()
        );
        Ok(())
    });
    if result.is_err() {
        let _ = context.kill();
    }
    let sent = context.wait()?;
    result?;
    ensure!(sent.success(), "Could not read the image inputs");
    Ok(())
}
// Docker refuses to remove an image that a container still uses. A job that is
// being prepared has no container yet.
fn prune(ctx: &ContextData, current: &str) {
    let cfg = &ctx.cfg;
    let used: Vec<_> = {
        let current = ctx.current.lock().unwrap();
        let mut images = ctx.images.lock().unwrap();
        images.retain(|id, _| arr(&current["jobs"]).iter().any(|j| j["id"] == id.as_str()));
        images.values().cloned().collect()
    };
    let name = current.split(':').next().unwrap_or(current);
    let list = ["image", "ls", "--format", "{{.Repository}}:{{.Tag}}", name];
    let Ok(tags) = docker(cfg, &list) else { return };
    for old in tags.lines().filter(|t| *t != current).skip(KEEP - 1) {
        if !used.iter().any(|t| t == old) {
            let _ = docker(cfg, &["image", "rm", old]);
        }
    }
}
