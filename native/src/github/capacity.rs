// All constraints of the private dispatch workflow live beside its adapter.
use crate::{
    job::{Arch, Job, Kind},
    util::{as_str as s, truthy as truth, valid_hex_lower as valid_hex, valid_text as text},
};
use serde_json::Value;

pub(crate) const HOSTED_ID: &str = "github";

pub(crate) fn capacity(config: &Value) -> Option<crate::fleet::Overflow> {
    config.is_object().then(|| crate::fleet::Overflow {
        id: HOSTED_ID,
        arch: Arch::X64,
        slots: config["concurrency"]
            .as_u64()
            .unwrap_or(2)
            .min(u32::MAX as u64) as u32,
        accepts: std::sync::Arc::new({
            let config = config.clone();
            move |job| accepts(&config, job)
        }),
    })
}

pub(super) fn accepts(c: &Value, j: &Job) -> bool {
    let val = |v: &Value, default| v.as_f64().unwrap_or(default);
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let enabled = s(&c["repo"]).split_once('/').is_some_and(|(owner, repo)| {
        !owner.is_empty()
            && !repo.is_empty()
            && owner.bytes().all(word)
            && !repo.starts_with('.')
            && repo.bytes().all(|b| word(b) || b == b'.')
    });
    let r = j.spec.constraints.resources();
    let disallowed_kind = !matches!(j.kind(), Kind::Step | Kind::Shell) || j.volume_id().is_some();
    let event = j.source.event.as_deref();
    let target_ok = j.allows(HOSTED_ID)
            && matches!(j.placement.device.as_str(), "" | HOSTED_ID)
            // GitHub stops every job after six hours.
            && j.spec.timeout_minutes.unwrap_or(0) <= 360
            && j.source.repo.as_ref().is_none_or(|repo| c["repo"] == *repo)
            && j.source.source_id
                .is_none_or(|id| j.source.repo.is_some() && (!truth(&c["id"]) || c["id"] == id));
    let revision = if event == Some("pull_request") {
        &j.source.merge
    } else {
        &j.source.sha
    };
    let checkout_ok = j.source.checkout != Some(true)
        || (j.source.repo.is_some()
            && j.source.source_id.is_some_and(|id| id > 0)
            && matches!(event, Some("push" | "pull_request"))
            && revision.as_ref().is_some_and(|sha| valid_hex(sha, 40)));
    let whole = |v: Option<f64>| v.filter(|v| v.fract() == 0.).unwrap_or(0.) as u32;
    let max_cpu = val(&c["cpu"], 2.).floor().clamp(0., 2.) as u32;
    let max_ram = val(&c["ram"], 5.).floor().clamp(0., 5.) as u32;
    let disk_f = r.disk.map(f64::from).or(j.spec.budget.disk).unwrap_or(1.);
    let disk = if disk_f <= 1. { 1 } else { 2 };
    scheduler::github::can_host_github(scheduler::github::HostedEligibility {
        enabled,
        has_secrets: !j.spec.environment.secrets.is_empty(),
        local_only: j.spec.constraints.local_only == Some(true),
        disallowed_kind,
        target_ok,
        checkout_ok,
        is_linux: matches!(j.spec.constraints.os, None | Some(crate::job::Os::Linux)),
        is_x64: matches!(j.required_arch(), Ok(None | Some(Arch::X64))),
        // The hosted executor has fixed limits, so pids and shm stay local too.
        needs_gpu_or_xcode: r.gpu.is_some()
            || r.gpu_memory.is_some()
            || r.xcode.is_some()
            || r.pids.is_some()
            || r.shm.is_some(),
        has_volumes_or_services: j.spec.environment.volumes.iter().flatten().next().is_some()
            || j.spec.environment.services().next().is_some(),
        cpu: whole(j.spec.budget.cpu),
        max_cpu,
        ram: whole(j.spec.budget.ram),
        max_ram,
        disk,
    }) && j.spec.command.as_ref().is_some_and(|c| text(c, 8192))
        && f64::from(r.cpu.unwrap_or(1)) <= j.spec.budget.cpu.unwrap_or(0.)
        && f64::from(r.ram.unwrap_or(1)) <= j.spec.budget.ram.unwrap_or(0.)
}
