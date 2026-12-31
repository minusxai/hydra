// The workload fingerprint keys every recorded observation. Changing what goes
// into it discards what the hub has learned.
use super::*;
use crate::job::{Allocation, AllocationMode, AllocationOption};
pub fn identity(j: &Job, d: &Value) -> String {
    let work = json!([
        j.source.source_id.or(j.source.repo_id),
        j.source.repo,
        j.source.event,
        j.spec.step.key,
        j.spec.constraints.os,
        j.spec.command,
        j.spec.budget.cpu.map(num),
        j.spec.budget.ram.map(num),
        j.spec.constraints.requires,
        j.spec.environment.services
    ]);
    digest(&json!([work, d["id"], arch(d, j).map_or("", Arch::as_str)]))
}
fn arch_code(cpu: Option<Arch>) -> u32 {
    match cpu {
        None => 0,
        Some(Arch::X64) => 1,
        Some(Arch::Arm64) => 2,
        Some(Arch::Arm) => 3,
    }
}
pub(super) fn throttle(request: f64, remaining: f64) -> f64 {
    fn units(v: f64) -> u32 {
        let u = (v * 100.).round();
        if !(0.0..=u32::MAX as f64).contains(&u) {
            return 0;
        }
        u as u32 - u32::from(u / 100. > v)
    }
    scheduler::throttle(units(request), units(remaining)) as f64 / 100.
}
#[derive(Clone, Copy)]
pub(super) struct Admission {
    required: u32,
    arch: u32,
    gpu: u32,
    available: u32,
    cpu: u32,
    usable: u32,
    service: u32,
    permanent: u32,
    ram: u32,
    memory: u32,
    disk: u32,
    storage: u32,
}
impl Admission {
    fn check(self, ready: bool, compatible: bool) -> scheduler::AdmitCheck {
        scheduler::AdmitCheck {
            ready,
            compatible,
            required: self.required,
            arch: self.arch,
            gpu: self.gpu,
            available: self.available,
            cpu: self.cpu,
            usable: self.usable,
            service: self.service,
            permanent: self.permanent,
            ram: self.ram,
            memory: self.memory,
            disk: self.disk,
            storage: self.storage,
        }
    }
}
pub(super) fn admit(
    d: &Value,
    gpu: f64,
    (required, actual): (Option<Arch>, Option<Arch>),
    live: bool,
    ready: bool,
    compatible: bool,
    amounts: [f64; 8],
) -> Option<Admission> {
    let required = arch_code(required);
    let actual = arch_code(actual);
    if std::iter::once(&gpu)
        .chain(amounts.iter())
        .any(|v| v.fract() != 0. || !(0.0..=u32::MAX as f64).contains(v))
    {
        return None;
    }
    let metric = d["capabilities"]["accelerator"][if live { "freeGpuMemory" } else { "gpuMemory" }]
        .as_f64()
        .filter(|v| v.fract() == 0. && (0.0..=u32::MAX as f64).contains(v))
        .map(|v| v as u32);
    let [cpu, usable, service, permanent, ram, memory, disk, storage] = amounts.map(|n| n as u32);
    let gpu = gpu as u32;
    let available = scheduler::distributed::effective_gpu_available(
        live,
        truth(&d["gpuReserved"]),
        gpu,
        metric.is_some(),
        metric.unwrap_or(0),
    );
    let admission = Admission {
        required,
        arch: actual,
        gpu,
        available,
        cpu,
        usable,
        service,
        permanent,
        ram,
        memory,
        disk,
        storage,
    };
    scheduler::admit(admission.check(ready, compatible)).then_some(admission)
}

pub(super) struct Candidate<'a> {
    pub d: &'a Value,
    pub args: Admission,
    pub services: Vec<ServiceLease>,
}
impl Fleet {
    pub(super) fn choose(
        &self,
        j: &Job,
        candidates: &[Candidate],
        seed: &Value,
    ) -> Option<(usize, Allocation)> {
        if candidates.is_empty() {
            return None;
        }
        let rows: Vec<_> = candidates
            .iter()
            .map(|c| {
                let id = identity(j, c.d);
                let history = self.learning.get(&id).unwrap_or(&Value::Null);
                (id, history)
            })
            .collect();
        let known: Vec<_> = rows.iter().filter(|(_, h)| truth(&h["runtime"])).collect();
        let mean = |field: &str, default: u32| {
            if known.is_empty() {
                default
            } else {
                (known.iter().map(|(_, h)| n(&h[field])).sum::<f64>() / known.len() as f64).round()
                    as u32
            }
        };
        let (prior, delay) = (mean("runtime", 10000), mean("wait", 0));
        let learned = rows.iter().any(|(_, h)| truth(&h["samples"]));
        let draw = u32::from_str_radix(&digest(seed)[..8], 16).ok()?;
        let explore = scheduler::explore(learned, rows.len() > 1, draw);
        let mut counts: Vec<_> = rows
            .iter()
            .map(|(_, h)| h["samples"].as_u64().unwrap_or(0))
            .collect();
        counts.sort_unstable();
        counts.dedup();
        let mut details = Vec::new();
        let mut scores = Vec::new();
        for (i, c) in candidates.iter().enumerate() {
            let d = c.d;
            let h = rows[i].1;
            let to_centis = |v: f64| {
                if v <= 0. || !v.is_finite() {
                    0
                } else {
                    (v * 100.).round().min(u32::MAX as f64) as u32
                }
            };
            let pressure = scheduler::distributed::pressure_pct(
                to_centis(n(&d["used"])),
                to_centis(n(&d["cpu"])),
            );
            let cache = scheduler::distributed::cache_discount(warmth(d, j));
            let runtime = val(&h["runtime"], prior as f64) as u32;
            let wait = val(&h["wait"], delay as f64) as u32;
            let failures = n(&h["failures"]) as u32;
            let cost = if learned {
                scheduler::estimate(runtime, wait, failures, pressure, cache)
            } else {
                i as u32
            };
            let samples = h["samples"].as_u64().unwrap_or(0);
            let rank = if explore {
                (counts.binary_search(&samples).ok()? as u32) << 16
                    | u32::from_str_radix(&digest(&json!([seed, d["id"]]))[..4], 16).ok()?
            } else {
                0
            };
            scores.push((cost, rank));
            details.push(AllocationOption {
                device: s(&d["id"]).to_owned(),
                samples: Some(samples),
                runtime: Some(runtime),
                wait: Some(wait),
                failures: Some(failures),
                pressure: Some(pressure),
                cache: Some(cache),
                cost: Some(cost),
                rank: Some(rank),
                other: Default::default(),
            });
        }
        let winner = |fastest: Option<u32>| {
            let mut best: Option<usize> = None;
            for (i, c) in candidates.iter().enumerate() {
                let (cost, rank) = scores[i];
                if fastest.is_some_and(|v| !scheduler::near(cost, v)) {
                    continue;
                }
                let (best_cost, best_rank) = best.map(|b| scores[b]).unwrap_or_default();
                if scheduler::replace(scheduler::ReplaceCheck {
                    candidate: c.args.check(true, true),
                    occupied: best.is_some(),
                    explore: fastest.is_some(),
                    cost,
                    best: best_cost,
                    rank,
                    best_rank,
                }) {
                    best = Some(i)
                }
            }
            best
        };
        let mut index = winner(None)?;
        if explore {
            index = winner(Some(scores[index].0))?
        }
        let mode = if rows.len() == 1 {
            AllocationMode::Only
        } else if !learned {
            AllocationMode::Policy
        } else if explore {
            AllocationMode::Explore
        } else {
            AllocationMode::Estimate
        };
        Some((
            index,
            Allocation {
                mode: Some(mode),
                draw: Some(draw),
                profile: Some(rows[index].0.clone()),
                options: Some(details),
                other: Default::default(),
            },
        ))
    }
}
