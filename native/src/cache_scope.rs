// Cache scope names are written by the hub and read back by the worker. Both
// sides ask the verified kernel here, so placement and restore cannot disagree.
use scheduler::services::{cache_scope_equal, cache_scope_readable, CacheScope};

// Stays unresolved in the job, so successive revisions share one template.
pub(crate) const REVISION: &str = "${{ github.sha }}";
// The revision the worker verifies and checks out: a pull request's merge.
pub(crate) fn revision<'a>(
    event: Option<&str>,
    checkout: Option<bool>,
    sha: Option<&'a str>,
    merge: Option<&'a str>,
) -> &'a str {
    let commit = match event {
        Some("pull_request") => merge,
        Some("push") => sha,
        _ => None,
    };
    commit
        .filter(|id| id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .filter(|_| checkout == Some(true))
        .unwrap_or(REVISION)
}

fn parse(raw: &str) -> Option<(&str, CacheScope)> {
    let (prefix, arch) = raw.rsplit_once("/linux/")?;
    let arch = match arch {
        "" => 0,
        "x64" => 1,
        "arm64" => 2,
        "arm" => 3,
        _ => return None,
    };
    let mut scope = CacheScope {
        manual: true,
        source_id: 0,
        is_pr: false,
        pr_number: 0,
        arch,
    };
    if prefix == "manual" {
        return Some(("", scope));
    }
    let (repo, rest) = prefix.rsplit_once('#')?;
    let (id, branch) = rest.split_once('/')?;
    scope.manual = false;
    scope.source_id = id.parse().ok()?;
    if branch != "main" {
        scope.is_pr = true;
        scope.pr_number = branch.strip_prefix("pr-")?.parse().ok()?;
    }
    Some((repo, scope))
}
fn check(job: &str, entry: &str, allowed: fn(CacheScope, CacheScope) -> bool) -> bool {
    match (parse(job), parse(entry)) {
        (Some((a, job)), Some((b, entry))) => a == b && allowed(job, entry),
        _ => job == entry,
    }
}
// The only scope a job may save into.
pub(crate) fn same(job: &str, entry: &str) -> bool {
    check(job, entry, cache_scope_equal)
}
// A pull request may also restore from its own repository's main scope.
pub(crate) fn readable(job: &str, entry: &str) -> bool {
    check(job, entry, cache_scope_readable)
}
