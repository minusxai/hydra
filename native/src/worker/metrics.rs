// Only numeric samples are retained. Measurement failures never fail a job.
use super::*;
use std::{
    collections::HashSet,
    sync::mpsc::{self, Receiver, Sender},
};
use sysinfo::{Disks, System};
fn bytes(text: &str) -> Option<u64> {
    let text = text.trim();
    let n = text.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let value = text[..n].parse::<f64>().ok()?;
    let unit = text[n..].split_whitespace().next()?.strip_suffix('B')?;
    let base: f64 = if unit.ends_with('i') { 1024. } else { 1000. };
    let power = match unit.trim_end_matches('i').to_uppercase().as_str() {
        "" => 0,
        "K" => 1,
        "M" => 2,
        "G" => 3,
        "T" => 4,
        "P" => 5,
        "E" => 6,
        _ => return None,
    };
    let value = value * base.powi(power);
    (value < 9007199254740992.).then(|| value.round() as u64)
}
fn timestamp(text: &str) -> Option<i64> {
    text.parse::<jiff::Timestamp>()
        .ok()
        .map(|d| d.as_millisecond())
}
pub(super) fn exit(r: &mut Value, summary: &str) -> Result<i64> {
    let mut fields = summary.split('|');
    let exit = fields.next().context("Missing exit code")?.parse()?;
    if let (Some(start), Some(end)) = (
        fields.next().and_then(timestamp),
        fields.next().and_then(timestamp),
    ) {
        let (ok, ms) = scheduler::telemetry::compute_execution_ms(
            start,
            end,
            !r["telemetry"]["executionMs"].is_null(),
        );
        if ok {
            r["telemetry"]["executionMs"] = json!(ms);
            r["telemetry"]["sampledAt"] = json!(now())
        }
    }
    Ok(exit)
}
fn sample_row(r: &mut Value, row: &Value) {
    let Some((used, limit)) = s(&row["MemUsage"]).split_once('/') else {
        return;
    };
    let Some(used) = bytes(used) else { return };
    let limit = bytes(limit).unwrap_or_default();
    let cpu_opt = s(&row["CPUPerc"])
        .strip_suffix('%')
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n >= 0.);
    let to_bps = |v: f64| (v * 100.0).round().min(u32::MAX as f64) as u32;
    let upd = scheduler::telemetry::sample_row_update(scheduler::telemetry::SampleRowInput {
        limit,
        used,
        samples: r["telemetry"]["samples"].as_u64().unwrap_or_default(),
        peak_mem: r["telemetry"]["peakMemoryBytes"]
            .as_u64()
            .unwrap_or_default(),
        cpu_ok: cpu_opt.is_some(),
        cpu_bps: cpu_opt.map(to_bps).unwrap_or(0),
        peak_cpu_bps: r["telemetry"]["peakCpuPct"]
            .as_f64()
            .map(to_bps)
            .unwrap_or(0),
    });
    if !upd.accepted {
        return;
    }
    let t = &mut r["telemetry"];
    t["sampledAt"] = json!(now());
    t["samples"] = json!(upd.samples);
    t["memoryBytes"] = json!(used);
    t["peakMemoryBytes"] = json!(upd.peak_mem);
    for (key, a, b) in [
        ("BlockIO", "readBytes", "writeBytes"),
        ("NetIO", "rxBytes", "txBytes"),
    ] {
        if let Some((x, y)) = s(&row[key]).split_once('/') {
            if let Some(n) = bytes(x) {
                t[a] = json!(n)
            }
            if let Some(n) = bytes(y) {
                t[b] = json!(n)
            }
        }
    }
    if let Some(cpu) = cpu_opt {
        t["cpuPct"] = json!(cpu);
        t["peakCpuPct"] = json!(upd.peak_cpu_bps as f64 / 100.0);
    }
}
fn gpu() -> Result<Value> {
    let mut result = json!({});
    if cfg!(target_os = "macos") {
        let raw = checked(command(
            Command::new("/usr/sbin/ioreg").args(["-r", "-c", "IOAccelerator", "-d1", "-w0"]),
            None,
            3,
        )?)?;
        for (label, key) in [
            ("Device Utilization %", "gpuPct"),
            ("In use system memory", "gpuMemoryBytes"),
        ] {
            if let Some(m) = regex::Regex::new(&format!(r#""{label}"\s*=\s*(\d+)"#))?.captures(&raw)
            {
                result[key] = json!(m[1].parse::<u64>()?);
            }
        }
    } else {
        let raw = checked(command(
            Command::new("nvidia-smi").args([
                "-i",
                "0",
                "--query-gpu=utilization.gpu,memory.used,memory.total",
                "--format=csv,noheader,nounits",
            ]),
            None,
            3,
        )?)?;
        for ((key, scale), n) in [
            ("gpuPct", 1u64),
            ("gpuMemoryBytes", 1 << 20),
            ("gpuTotalBytes", 1 << 20),
        ]
        .into_iter()
        .zip(raw.split(','))
        {
            if let Ok(value) = n.trim().parse::<u64>() {
                result[key] = json!(value.saturating_mul(scale))
            }
        }
    }
    ensure!(result != json!({}), "No GPU samples");
    result["gpuSampledAt"] = json!(now());
    Ok(result)
}
fn storage(cfg: &Value) -> Result<Value> {
    let mut result = json!({"sampledAt":now()});
    for line in docker(cfg, &["system", "df", "--format", "{{json .}}"])?.lines() {
        let row: Value = serde_json::from_str(line)?;
        let key = match s(&row["Type"]) {
            "Images" => "imagesBytes",
            "Build Cache" => {
                if let Some(n) = bytes(s(&row["Reclaimable"])) {
                    result["buildReclaimableBytes"] = json!(n)
                }
                "buildCacheBytes"
            }
            _ => continue,
        };
        if let Some(n) = bytes(s(&row["Size"])) {
            result[key] = json!(n)
        }
    }
    Ok(result)
}
pub(super) struct Metrics {
    sys: System,
    tx: Sender<(String, Value)>,
    rx: Receiver<(String, Value)>,
    pending: HashSet<String>,
    latest: Arc<Mutex<Value>>,
    measured: bool,
}
impl Metrics {
    pub(super) fn new(cfg: &Value) -> Self {
        let (tx, rx) = mpsc::channel();
        let latest = Arc::new(Mutex::new(json!({})));
        let data = Arc::downgrade(&latest);
        let cfg = cfg.clone();
        thread::spawn(move || {
            let mut disk_at = 0u64;
            let mut storage_at = 0u64;
            let mut gpu_at = 0u64;
            while let Some(shared) = data.upgrade() {
                let t = now().max(0) as u64;
                let (disk_due, next_disk) =
                    scheduler::telemetry::poll_schedule(t, disk_at, 30_000, 30_000, true);
                if disk_due {
                    disk_at = next_disk;
                    let root = Path::new(s(&cfg["root"]))
                        .canonicalize()
                        .unwrap_or_default();
                    let disks = Disks::new_with_refreshed_list();
                    if let Some(disk) = disks
                        .iter()
                        .filter(|d| root.starts_with(d.mount_point()))
                        .max_by_key(|d| d.mount_point().as_os_str().len())
                    {
                        shared.lock().unwrap()["disk"] = json!({"diskTotalBytes":disk.total_space(),"diskFreeBytes":disk.available_space()});
                    }
                }
                if scheduler::telemetry::poll_schedule(t, gpu_at, 10_000, 60_000, true).0 {
                    let sample = gpu();
                    let (_, next_gpu) = scheduler::telemetry::poll_schedule(
                        t,
                        gpu_at,
                        10_000,
                        60_000,
                        sample.is_ok(),
                    );
                    gpu_at = next_gpu;
                    shared.lock().unwrap()["gpu"] = sample.unwrap_or_default()
                }
                if cfg["inferenceOnly"] != true {
                    let (storage_due, next_storage) =
                        scheduler::telemetry::poll_schedule(t, storage_at, 300_000, 300_000, true);
                    if storage_due {
                        storage_at = next_storage;
                        let value = storage(&cfg).unwrap_or_default();
                        shared.lock().unwrap()["storage"] = value
                    }
                }
                drop(shared);
                thread::sleep(Duration::from_secs(5))
            }
        });
        Self {
            sys: System::new(),
            tx,
            rx,
            pending: HashSet::new(),
            latest,
            measured: false,
        }
    }
    pub(super) fn report(&mut self) -> Value {
        self.sys.refresh_memory();
        self.sys.refresh_cpu_all();
        let total = self.sys.total_memory();
        let free = self.sys.available_memory();
        let raw_pct = self
            .sys
            .global_cpu_usage()
            .max(0.0)
            .round()
            .min(u32::MAX as f32) as u32;
        let (load, include_cpu) = scheduler::telemetry::host_cpu_report(self.measured, raw_pct);
        let mut telemetry = json!({
            "sampledAt": now(),
            "memoryTotalBytes": total,
            "memoryBytes": scheduler::telemetry::mem_used(total, free)
        });
        if include_cpu {
            telemetry["cpuPct"] = json!(load)
        }
        self.measured = true;
        let latest = self.latest.lock().unwrap();
        merge(&mut telemetry, latest["gpu"].clone());
        merge(&mut telemetry, latest["disk"].clone());
        let gib = 1073741824.;
        let mut out = json!({"hardware":{"cores":self.sys.cpus().len(),"ram":(total as f64/gib).round() as u64,"free":(free as f64*10./gib).round()/10.,"load":load},
        "model":self.sys.cpus().first().map(|c|c.brand()).unwrap_or_default(),"telemetry":telemetry});
        if !latest["storage"].is_null() {
            out["storage"] = latest["storage"].clone()
        }
        out
    }
    pub(super) fn sample(&mut self, cfg: &Value, name: &str, j: &Value) {
        let id = s(&j["id"]).to_owned();
        if self.pending.contains(&id) {
            return;
        }
        self.pending.insert(id.clone());
        let cfg = cfg.clone();
        let name = name.to_owned();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let row = docker(
                &cfg,
                &["stats", "--no-stream", "--format", "{{json .}}", &name],
            )
            .ok()
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or_default();
            let _ = tx.send((id, row));
        });
    }
    pub(super) fn collect(&mut self, runs: &mut Value) {
        while let Ok((id, row)) = self.rx.try_recv() {
            self.pending.remove(&id);
            if !runs[&id].is_null() {
                sample_row(&mut runs[&id], &row)
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numeric_metrics() {
        let mut result = json!({});
        sample_row(
            &mut result,
            &json!({"MemUsage":"1.5MiB / 1GiB","CPUPerc":"212.01%","NetIO":"1kB / 2GB"}),
        );
        assert_eq!(result["telemetry"]["memoryBytes"], 1572864);
        assert_eq!(result["telemetry"]["rxBytes"], 1000);
        assert_eq!(result["telemetry"]["cpuPct"], 212.01);
        assert_eq!(
            exit(
                &mut result,
                "2|2026-01-01T01:00:00.300Z|2026-01-01T01:00:02.600Z"
            )
            .unwrap(),
            2
        );
        assert_eq!(result["telemetry"]["executionMs"], 2300);
    }
}
