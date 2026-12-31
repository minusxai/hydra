// Symmetrical one-shot change lookup and explicit local workflow submission
// for private GitHub pull requests and GitLab merge requests.
use crate::{proc::read_stdout, util::valid_hex_lower};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::fs;

const USAGE: &str = "hydra integrate github|gitlab OWNER/PROJECT NUMBER [--run LOCAL_WORKFLOW]";
pub(super) const REVISION_PLACEHOLDER: &str = "{{HYDRA_CHANGE_SHA}}";
const MAX_REPO_LEN: usize = 256;
const MAX_WORKFLOW_BYTES: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Provider {
    Github,
    Gitlab,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Request {
    pub provider: Provider,
    pub repo: String,
    pub number: u64,
    pub workflow: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Change {
    pub provider: Provider,
    pub repo: String,
    pub number: u64,
    pub revision: String,
}

impl Provider {
    pub(super) fn parse(raw: &str) -> Result<Self> {
        match raw {
            "github" => Ok(Self::Github),
            "gitlab" => Ok(Self::Gitlab),
            _ => bail!("Expected github or gitlab"),
        }
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Gitlab => "gitlab",
        }
    }

    fn cli(self) -> &'static str {
        match self {
            Self::Github => "gh",
            Self::Gitlab => "glab",
        }
    }

    fn validate_target(self, repo: &str, number: u64) -> Result<()> {
        let segments: Vec<&str> = repo.split('/').collect();
        let depth_ok = match self {
            Self::Github => segments.len() == 2,
            Self::Gitlab => segments.len() >= 2,
        };
        let parts_ok = segments.iter().all(|part| {
            !part.is_empty()
                && !part.starts_with(['.', '-'])
                && !part.ends_with('.')
                && !part.contains("..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        });
        ensure!(
            number > 0 && repo.len() <= MAX_REPO_LEN && depth_ok && parts_ok,
            "Expected a repository path and positive request number"
        );
        Ok(())
    }

    fn endpoints(self, repo: &str, number: u64) -> (String, String) {
        match self {
            Self::Github => {
                let base = format!("repos/{repo}");
                let change = format!("{base}/pulls/{number}");
                (base, change)
            }
            Self::Gitlab => {
                let encoded = repo.replace('/', "%2F").replace('.', "%2E");
                let base = format!("projects/{encoded}");
                let change = format!("{base}/merge_requests/{number}");
                (base, change)
            }
        }
    }

    fn verify_project(self, repo: &str, project: &Value) -> Result<u64> {
        ensure!(
            project.is_object(),
            "Expected the requested private project"
        );
        let private_and_matching = match self {
            Self::Github => {
                project["private"] == true
                    && project
                        .get("visibility")
                        .is_none_or(|v| v.is_null() || v == "private")
                    && project["full_name"]
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case(repo))
            }
            Self::Gitlab => {
                project["visibility"] == "private"
                    && project["path_with_namespace"]
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case(repo))
            }
        };
        ensure!(
            private_and_matching,
            "Expected the requested private project"
        );
        project["id"]
            .as_u64()
            .filter(|&id| id > 0)
            .context("No project ID")
    }

    fn verify_change(self, repo: &str, id: u64, number: u64, change: &Value) -> Result<String> {
        ensure!(
            change.is_object(),
            "Expected an open request from this same private project"
        );
        let (trusted, sha) = match self {
            Self::Github => (
                change["state"] == "open"
                    && change
                        .get("merged")
                        .is_none_or(|v| v.is_null() || v == false)
                    && change["number"].as_u64() == Some(number)
                    && same_github_repo(&change["base"]["repo"], id, repo)
                    && same_github_repo(&change["head"]["repo"], id, repo),
                change["head"]["sha"].as_str(),
            ),
            Self::Gitlab => {
                let sha = change["sha"].as_str();
                let diff_head_ok = change
                    .pointer("/diff_refs/head_sha")
                    .is_none_or(|v| v.is_null() || (sha.is_some() && v.as_str() == sha));
                (
                    change["state"] == "opened"
                        && change["iid"].as_u64() == Some(number)
                        && change["target_project_id"].as_u64() == Some(id)
                        && change["source_project_id"].as_u64() == Some(id)
                        && change
                            .get("project_id")
                            .is_none_or(|v| v.is_null() || v.as_u64() == Some(id))
                        && diff_head_ok,
                    sha,
                )
            }
        };
        ensure!(
            trusted,
            "Expected an open request from this same private project"
        );
        Ok(sha
            .filter(|v| valid_hex_lower(v, 40))
            .context("Invalid revision")?
            .to_owned())
    }

    pub(super) fn fetch(
        self,
        repo: &str,
        number: u64,
        get: impl Fn(&str, &str) -> Result<Value>,
    ) -> Result<Change> {
        self.validate_target(repo, number)?;
        let (project_path, change_path) = self.endpoints(repo, number);
        let project = get(self.cli(), &project_path)?;
        let id = self.verify_project(repo, &project)?;
        let change = get(self.cli(), &change_path)?;
        let revision = self.verify_change(repo, id, number, &change)?;
        Ok(Change {
            provider: self,
            repo: repo.to_owned(),
            number,
            revision,
        })
    }
}

fn same_github_repo(node: &Value, id: u64, repo: &str) -> bool {
    node["id"].as_u64() == Some(id)
        && node.get("private").is_none_or(|v| v.is_null() || v == true)
        && node
            .get("visibility")
            .is_none_or(|v| v.is_null() || v == "private")
        && node.get("full_name").is_none_or(|v| {
            v.is_null()
                || v.as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(repo))
        })
}

fn parse_number(raw: &str) -> Result<u64> {
    ensure!(
        !raw.is_empty() && !raw.starts_with('0') && raw.bytes().all(|b| b.is_ascii_digit()),
        "Expected a positive request number"
    );
    raw.parse().context("Expected a positive request number")
}

pub(super) fn parse_args(args: &[String]) -> Result<Option<Request>> {
    if matches!(args, [a] if a == "--help") {
        return Ok(None);
    }
    let [provider, repo, number, rest @ ..] = args else {
        bail!("{USAGE}")
    };
    let provider = Provider::parse(provider)?;
    let number = parse_number(number)?;
    provider.validate_target(repo, number)?;
    let workflow = match rest {
        [] => None,
        [flag, file] if flag == "--run" && !file.is_empty() => Some(file.clone()),
        _ => bail!("Expected --run LOCAL_WORKFLOW"),
    };
    Ok(Some(Request {
        provider,
        repo: repo.clone(),
        number,
        workflow,
    }))
}

fn template_references_revision(source: &str) -> bool {
    source.lines().any(|line| {
        let trimmed = line.trim_start();
        !trimmed.starts_with('#') && trimmed.contains(REVISION_PLACEHOLDER)
    })
}

pub(super) fn validate_template(source: &str) -> Result<()> {
    ensure!(
        !source.trim().is_empty() && !source.contains('\0') && source.len() <= MAX_WORKFLOW_BYTES,
        "Expected a YAML workflow up to 64 KiB"
    );
    ensure!(
        template_references_revision(source),
        "Reference {REVISION_PLACEHOLDER} in the local workflow"
    );
    Ok(())
}

pub(super) fn render_workflow(source: &str, revision: &str) -> Result<String> {
    validate_template(source)?;
    ensure!(valid_hex_lower(revision, 40), "Invalid revision");
    let rendered = source.replace(REVISION_PLACEHOLDER, revision);
    ensure!(
        rendered.len() <= MAX_WORKFLOW_BYTES,
        "Expected a YAML workflow up to 64 KiB"
    );
    Ok(rendered)
}

fn hub_url(cfg: &Value) -> Result<String> {
    let url = cfg["url"]
        .as_str()
        .map(|s| s.trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .context("Missing hub URL")?;
    Ok(url.to_owned())
}

pub(super) fn execute(
    request: &Request,
    read_file: impl Fn(&str) -> Result<String>,
    get: impl Fn(&str, &str) -> Result<Value>,
    verify: impl Fn(&Value) -> Result<String>,
    post: impl Fn(&str, &Value) -> Result<Value>,
) -> Result<Value> {
    let pending = match request.workflow.as_deref() {
        Some(file) => {
            let template = read_file(file)?;
            validate_template(&template)?;
            let raw_cfg = read_file("config-worker.json")?;
            let cfg: Value =
                serde_json::from_str(&raw_cfg).context("Invalid worker configuration")?;
            let url = hub_url(&cfg)?;
            Some((template, cfg, url))
        }
        None => None,
    };
    let change = request.provider.fetch(&request.repo, request.number, get)?;
    let mut result = json!({
        "provider": change.provider.as_str(),
        "repo": change.repo,
        "number": change.number,
        "revision": change.revision,
    });
    if let Some((template, cfg, url)) = pending {
        let source = render_workflow(&template, &change.revision)?;
        verify(&cfg)?;
        result["workflow"] = post(&format!("{url}/api/workflow"), &json!({"source": source}))?;
    }
    Ok(result)
}

pub(super) fn run(args: &[String]) -> Result<()> {
    let Some(request) = parse_args(args)? else {
        println!("{USAGE}");
        return Ok(());
    };
    let result = execute(
        &request,
        |path| fs::read_to_string(path).with_context(|| format!("Read {path}")),
        |cli, path| {
            serde_json::from_str(&read_stdout(cli, &["api", path], 20)?)
                .context("Invalid provider API response")
        },
        crate::worker::verify,
        crate::post,
    )?;
    println!("{result}");
    Ok(())
}
