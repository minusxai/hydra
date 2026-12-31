// Docker engine selection for packaged client installs
// and manual `setup join`. Rejects explicit remote DOCKER_HOST endpoints before
// any native or Windows WSL fallback, and always verifies a Linux engine.
use crate::proc::read_stdout as read_process;
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::env;

pub(crate) struct Engine {
    pub docker: String,
    pub args: Vec<String>,
    pub cores: u64,
    pub bytes: u64,
    pub arch: &'static str,
}

pub(super) type Invoke<'a> = dyn Fn(&str, &[&str], u64) -> Result<String> + 'a;

fn is_local_socket(host: &str) -> bool {
    host.strip_prefix("unix://")
        .or_else(|| host.strip_prefix("npipe://"))
        .is_some_and(|rest| !rest.is_empty())
}

fn probe(docker: String, args: Vec<String>, call: &Invoke) -> Result<Engine> {
    let mut info = args.iter().map(String::as_str).collect::<Vec<_>>();
    info.extend(["info", "--format", "{{json .}}"]);
    let data: Value = serde_json::from_str(&call(&docker, &info, 15)?)?;
    ensure!(
        data["OSType"] == "linux",
        "A Linux Docker engine is required"
    );
    let arch = match data["Architecture"].as_str() {
        Some("x86_64" | "amd64") => "x64",
        Some("aarch64" | "arm64") => "arm64",
        _ => bail!("Unsupported Docker engine architecture"),
    };
    Ok(Engine {
        arch,
        docker,
        args,
        cores: data["NCPU"]
            .as_u64()
            .filter(|&n| n > 0)
            .context("Docker CPU count unavailable")?,
        bytes: data["MemTotal"]
            .as_u64()
            .filter(|&n| n > 0)
            .context("Docker memory unavailable")?,
    })
}

fn select(
    docker: Result<String>,
    context: Option<&str>,
    host: Option<&str>,
    windows: bool,
    call: &Invoke,
    resolve: &dyn Fn(&str) -> Result<String>,
) -> Result<Engine> {
    let context = context.map(str::trim).filter(|s| !s.is_empty());
    let host = host.filter(|s| !s.is_empty());
    // Named non-default contexts take precedence over DOCKER_HOST; Docker's
    // built-in "default" context still honors DOCKER_HOST.
    let effective_host = host.filter(|_| context.is_none_or(|c| c == "default"));
    let local_sock = effective_host.is_some_and(is_local_socket);
    let policy = scheduler::network::docker_host_policy(effective_host.is_some(), local_sock);
    if matches!(policy, scheduler::network::HostPolicy::RejectRemote) {
        bail!("Use a named Docker context or a local socket");
    }

    let native = docker.and_then(|docker| {
        let args = match policy {
            scheduler::network::HostPolicy::UseLocalHost => {
                vec!["--host".into(), effective_host.unwrap().into()]
            }
            scheduler::network::HostPolicy::RejectRemote => unreachable!(),
            scheduler::network::HostPolicy::UseContext => {
                let name = match context {
                    Some(ctx) => ctx.to_owned(),
                    None => call(&docker, &["context", "show"], 15)?.trim().to_owned(),
                };
                ensure!(!name.is_empty(), "Docker context name unavailable");
                vec!["--context".into(), name]
            }
        };
        probe(docker, args, call)
    });

    match scheduler::network::setup_join_docker(native.is_ok(), windows) {
        scheduler::network::JoinDocker::WslFallback => probe(
            resolve("wsl")?,
            vec!["--exec".into(), "docker".into()],
            call,
        ),
        scheduler::network::JoinDocker::Native | scheduler::network::JoinDocker::Fail => native,
    }
}

pub(crate) fn engine() -> Result<Engine> {
    let env = |k| env::var(k).ok().filter(|s| !s.is_empty());
    let context = env("DOCKER_CONTEXT");
    let host = env("DOCKER_HOST");
    let executable = |name: &str| crate::proc::find_executable(name, []);
    select(
        executable("docker"),
        context.as_deref(),
        host.as_deref(),
        cfg!(windows),
        &read_process,
        &executable,
    )
    .context(
        "Start a Linux Docker engine and check the selected Docker context or Windows WSL distribution",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn info(os: &str) -> String {
        json!({"OSType":os, "Architecture":"x86_64","NCPU":4,"MemTotal":4294967296u64}).to_string()
    }

    #[test]
    fn rejected_host_never_invokes_docker_or_wsl() {
        for remote in [
            "tcp://example.invalid:2375",
            "ssh://remote",
            "unix://",
            "npipe://",
        ] {
            for context in [None, Some("default")] {
                for docker in [Ok("docker".to_owned()), Err(anyhow::anyhow!("missing"))] {
                    let failed = select(
                        docker,
                        context,
                        Some(remote),
                        true,
                        &|_, _, _| panic!("unexpected probe"),
                        &|_| panic!("unexpected WSL fallback"),
                    );
                    assert!(failed.is_err());
                }
            }
        }
    }

    #[test]
    fn saved_arguments_match_the_probed_context_or_socket() {
        let call = |_: &str, args: &[&str], _: u64| {
            Ok(if args == ["context", "show"] {
                "active\n".into()
            } else {
                info("linux")
            })
        };
        for (context, host, expected) in [
            (None, None, ["--context", "active"]),
            (
                Some("desktop-linux"),
                Some("tcp://unused"),
                ["--context", "desktop-linux"],
            ),
            (
                Some("default"),
                Some("unix:///tmp/test.sock"),
                ["--host", "unix:///tmp/test.sock"],
            ),
            (
                None,
                Some("npipe:////./pipe/docker_engine"),
                ["--host", "npipe:////./pipe/docker_engine"],
            ),
        ] {
            let engine = select(Ok("docker".into()), context, host, true, &call, &|_| {
                panic!("unexpected WSL fallback")
            })
            .unwrap();
            assert_eq!(engine.args, expected);
        }
    }

    #[test]
    fn windows_fallback_must_itself_be_a_reachable_linux_engine() {
        for fallback in ["windows", "unreachable", "linux"] {
            let result = select(
                Ok("docker".into()),
                Some("desktop"),
                None,
                true,
                &|program, args, _| {
                    if program == "docker" {
                        return Ok(info("windows"));
                    }
                    assert_eq!(program, "wsl");
                    assert_eq!(args, ["--exec", "docker", "info", "--format", "{{json .}}"]);
                    ensure!(fallback != "unreachable", "offline");
                    Ok(info(fallback))
                },
                &|exe| Ok(exe.to_owned()),
            );
            if fallback == "linux" {
                let engine = result.unwrap();
                assert_eq!(engine.docker, "wsl");
                assert_eq!(engine.arch, "x64");
                assert_eq!(engine.args, ["--exec", "docker"]);
            } else {
                assert!(result.is_err());
            }
        }
    }
}
