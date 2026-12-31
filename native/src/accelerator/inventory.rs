// Keep operator paths local and measure card zero, the only card exposed by Docker.
use super::*;
use std::path::PathBuf;
pub(super) fn clean(binary: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(binary);
    cmd.env_clear().envs(std::env::vars_os().filter(|(key, _)| {
        matches!(
            key.to_string_lossy().to_ascii_uppercase().as_str(),
            "SYSTEMROOT"
                | "WINDIR"
                | "PROGRAMFILES"
                | "PROGRAMW6432"
                | "TEMP"
                | "TMP"
                | "TMPDIR"
                | "PATH"
                | "LOCALAPPDATA"
                | "USERPROFILE"
                | "HOME"
        )
    }));
    crate::proc::hide_window(&mut cmd);
    cmd
}
fn query(file: &str, args: &[&str]) -> Result<String> {
    let out = command(clean(file).args(args), None, 5)?;
    ensure!(out.status.success(), "Device probe failed");
    Ok(String::from_utf8(out.stdout)?)
}
fn metal_free(stat: &str) -> u64 {
    let count = |field: &str| {
        stat.split_once(field).and_then(|(_, s)| {
            s.split_whitespace()
                .next()?
                .trim_end_matches('.')
                .parse::<u64>()
                .ok()
        })
    };
    let (Some(size), Some(free), Some(inactive)) = (
        count("page size of"),
        count("Pages free:"),
        count("Pages inactive:"),
    ) else {
        return 0;
    };
    scheduler::worker::metal_free_mib(
        size,
        free,
        inactive,
        count("File-backed pages:").unwrap_or(0),
    )
}
fn select(text: &str, available: u64) -> Option<Value> {
    let re = Regex::new(r"(?m)^\s*(CUDA0|MTL0):.*\(([0-9]+) MiB, ([0-9]+) MiB free\)").unwrap();
    let c = re.captures(text)?;
    let is_metal = &c[1] == "MTL0";
    let total = c[2].parse::<u64>().ok()?;
    let free = c[3].parse::<u64>().ok()?;
    let (gpu_mem, free_mem) = scheduler::worker::gpu_budget_gib(is_metal, total, free, available);
    let gpu = if is_metal { "metal" } else { "cuda" };
    Some(json!({"id":&c[1],"gpu":gpu,"gpuMemory":gpu_mem,"freeGpuMemory":free_mem,"llama":true}))
}
pub(super) fn fit_tool(file: &str) -> PathBuf {
    Path::new(file).with_file_name(if cfg!(windows) {
        "llama-fit-params.exe"
    } else {
        "llama-fit-params"
    })
}
fn executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    meta.is_file()
}
pub(super) fn device(cfg: &Value) -> Result<Value> {
    let mac = cfg!(target_os = "macos");
    let available = if mac {
        metal_free(&query("/usr/bin/vm_stat", &[])?)
    } else {
        u64::MAX
    };
    if let Some(file) = cfg["llama"]
        .as_str()
        .filter(|s| Path::new(s).is_absolute() && executable(&fit_tool(s)))
    {
        if let Some(d) = query(file, &["--list-devices"])
            .ok()
            .and_then(|s| select(&s, available))
        {
            return Ok(d);
        }
    }
    if mac {
        let bytes=query("/usr/bin/osascript",&["-l","JavaScript","-e","ObjC.import('Metal'); $.MTLCreateSystemDefaultDevice().recommendedMaxWorkingSetSize"])?;
        let total_mib = bytes.trim().parse::<u64>()? >> 20;
        let (total, free_mem) =
            scheduler::worker::gpu_budget_gib(true, total_mib, total_mib, available);
        ensure!(total > 0, "No Metal device");
        Ok(json!({"gpu":"metal","gpuMemory":total,"freeGpuMemory":free_mem,"llama":false}))
    } else {
        let cards = query(
            "nvidia-smi",
            &[
                "--query-gpu=memory.total,memory.free",
                "--format=csv,noheader,nounits",
            ],
        )?;
        let (total, free) = cards
            .trim()
            .lines()
            .next()
            .and_then(|s| s.split_once(','))
            .context("No CUDA device")?;
        let total = total.trim().parse::<u64>()?;
        let free = free.trim().parse::<u64>()?;
        let (gpu_mem, free_mem) = scheduler::worker::gpu_budget_gib(false, total, free, 0);
        Ok(json!({"gpu":"cuda","gpuMemory":gpu_mem,"freeGpuMemory":free_mem,"llama":false}))
    }
}

pub(super) fn root(cfg: &Value, name: &str) -> Result<PathBuf> {
    let path = Path::new(string(&cfg["volumes"][name])?);
    let is_abs = path.is_absolute();
    let is_dir = path.is_dir();
    ensure!(
        scheduler::worker::model_root_ok(is_abs, is_dir, false),
        "Invalid model volume"
    );
    let root = path.canonicalize()?;
    let mut overlaps = false;
    for entry in items(&cfg["writableVolumes"]) {
        if let Some(p) = cfg["volumes"][string(entry)?].as_str() {
            let writable = Path::new(p).canonicalize()?;
            if root.starts_with(&writable) || writable.starts_with(&root) {
                overlaps = true;
                break;
            }
        }
    }
    ensure!(
        scheduler::worker::model_root_ok(is_abs, is_dir, overlaps),
        "Writable model volume"
    );
    Ok(root)
}
pub(super) fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s.bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_alphanumeric() || b == b'_' || i > 0 && b".+-".contains(&b))
}
pub(super) fn gguf(s: &str) -> bool {
    static SHARD: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"-[0-9]{5}-of-[0-9]{5}\.gguf$").unwrap());
    s.ends_with(".gguf") && !SHARD.is_match(s)
}
fn models(cfg: &Value) -> Vec<String> {
    fn scan(dir: &Path, prefix: &str, depth: u8, left: &mut usize, files: &mut Vec<String>) {
        if depth > 8 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for item in entries.flatten() {
            if *left == 0 || files.len() >= 256 {
                break;
            }
            *left -= 1;
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            if !valid_name(&name) {
                continue;
            }
            let Ok(kind) = item.file_type() else { continue };
            if kind.is_dir() {
                scan(
                    &item.path(),
                    &format!("{prefix}{name}/"),
                    depth + 1,
                    left,
                    files,
                )
            } else if kind.is_file() && gguf(&name) {
                files.push(format!("{prefix}{name}"))
            }
        }
    }
    let mut files = vec![];
    let mut left = 4096;
    if let Some(volumes) = cfg["volumes"].as_object() {
        for name in volumes.keys() {
            if let Ok(dir) = root(cfg, name) {
                scan(&dir, &format!("{name}:/"), 0, &mut left, &mut files)
            }
        }
    }
    files.sort();
    files
}
pub(super) fn probe(cfg: &Value) -> Result<Value> {
    let mut d = device(cfg)?;
    d.as_object_mut().unwrap().remove("id");
    d["models"] = if d["llama"] == true {
        json!(models(cfg))
    } else {
        json!([])
    };
    Ok(d)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn device_limits() {
        let a = select(
            "CUDA1: other (4096 MiB, 4096 MiB free)\n CUDA0: one (24576 MiB, 8192 MiB free)",
            0,
        )
        .unwrap();
        assert_eq!(a["freeGpuMemory"], 8);
        let free=metal_free("page size of 16384 bytes\nPages free: 65536.\nPages inactive: 1572864.\nFile-backed pages: 80000.");
        assert_eq!(free, 24 * 1024);
        assert_eq!(
            select("MTL0: one (38338 MiB, 38337 MiB free)", free).unwrap()["freeGpuMemory"],
            24
        );
    }
    #[test]
    fn model_inventory() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("sub");
        fs::create_dir(&sub).unwrap();
        for file in ["model.gguf", ".hidden.gguf", "weights-00001-of-00002.gguf"] {
            fs::write(sub.join(file), "").unwrap()
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&sub, tmp.path().join("alias")).unwrap();
        let mut cfg = json!({"volumes":{"models":tmp.path()}});
        assert_eq!(models(&cfg), ["models:/sub/model.gguf"]);
        cfg["volumes"]["cache"] = json!(sub);
        cfg["writableVolumes"] = json!(["cache"]);
        assert!(models(&cfg).is_empty());
    }
}
