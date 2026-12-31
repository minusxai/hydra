// Provider adapters normalize private change requests. Only the hub compiles
// workflows and makes placement decisions. No remote YAML reaches this API.
mod changes;
#[cfg(test)]
mod tests;

use crate::job::Job;
use anyhow::Result;

// Stored jobs keep their provider ID even if the operator later disables it.
pub(crate) fn is_hosted(device: &str) -> bool {
    device == crate::github::HOSTED_ID
}

// Older checkpoints used the device slot as the sole provider identifier.
pub(crate) fn restore_providers(fleet: &mut crate::fleet::Fleet) {
    use crate::{github, job::Status, util::now_ms};
    let local = fleet.enrolled(github::HOSTED_ID);
    for job in fleet.jobs_mut() {
        if job.placement.provider.is_none()
            && is_hosted(&job.placement.device)
            && (!local || job.other.contains_key("hosted") || job.other.contains_key("prFallback"))
        {
            job.placement.provider = Some(job.placement.device.clone());
        }
        if job.active()
            && job.placement.provider.as_deref() == Some(github::HOSTED_ID)
            && github::validate_dispatch(job).is_err()
        {
            job.end(Status::Interrupted, now_ms());
            job.output.error =
                Some("Invalid stored dispatch. Check the original run before retrying.".into());
        }
    }
}

pub(crate) fn listener_request(runner: &str, os: crate::job::Os, device: &str) -> Option<Job> {
    if !crate::github::valid_repository_name(runner) {
        return None;
    }
    let mut job = Job::new();
    job.placement.device = device.to_owned();
    job.listener.runner = Some(runner.to_owned());
    job.spec.name = Some(format!("GitHub runner · {runner}"));
    job.spec.command = Some("Single-use Actions runner".into());
    job.spec.constraints.os = Some(os);
    match os {
        crate::job::Os::Linux => {
            job.spec.budget.cpu = Some(1.);
            job.spec.budget.ram = Some(2.);
        }
        crate::job::Os::Macos => {
            job.spec.budget.cpu = Some(2.);
            job.spec.budget.ram = Some(4.);
            job.spec.budget.disk = Some(4.);
        }
        crate::job::Os::Windows => {
            job.spec.budget.cpu = Some(1.);
            job.spec.budget.ram = Some(2.);
            job.spec.budget.disk = Some(4.);
        }
    }
    Some(job)
}

pub(crate) fn confirmed_completion(job: &Job) -> bool {
    job.placement.provider.as_deref() == Some(crate::github::HOSTED_ID)
        && crate::github::confirmed_completion(job)
}

pub fn run(args: &[String]) -> Result<()> {
    changes::run(args)
}
