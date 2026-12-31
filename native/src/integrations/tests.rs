use super::changes::{execute, parse_args, render_workflow, Provider, REVISION_PLACEHOLDER};
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::cell::Cell;

#[test]
fn change_lookup_requires_the_requested_private_project_and_an_open_local_revision() {
    let sha = "f".repeat(40);
    for (provider, path, cli, base, endpoint, project, change, fields) in [
        (
            Provider::Github,
            "org/repo",
            "gh",
            "repos/org/repo",
            "pulls",
            json!({"id":7,"full_name":"Org/Repo","private":true,"visibility":"private"}),
            json!({
                "number":2,"state":"open","merged":false,
                "base":{"repo":{"id":7,"private":true,"visibility":"private","full_name":"Org/Repo"}},
                "head":{"repo":{"id":7,"private":true,"visibility":"private","full_name":"Org/Repo"},"sha":sha}
            }),
            ["/head/repo/id", "/base/repo/id", "/head/sha"],
        ),
        (
            Provider::Gitlab,
            "org/sub/repo",
            "glab",
            "projects/org%2Fsub%2Frepo",
            "merge_requests",
            json!({"id":7,"path_with_namespace":"Org/Sub/Repo","visibility":"private"}),
            json!({
                "iid":2,"state":"opened","project_id":7,"target_project_id":7,"source_project_id":7,
                "sha":sha,"diff_refs":{"head_sha":sha}
            }),
            ["/source_project_id", "/target_project_id", "/sha"],
        ),
    ] {
        let lookup = |name, number, project: &Value, change: &Value| {
            provider.fetch(name, number, |command, url| {
                assert_eq!(command, cli);
                if url == base {
                    return Ok(project.clone());
                }
                assert_eq!(url, format!("{base}/{endpoint}/{number}"));
                Ok(change.clone())
            })
        };
        let resolved = lookup(path, 2, &project, &change).unwrap();
        assert_eq!(resolved.provider, provider);
        assert_eq!(resolved.repo, path);
        assert_eq!(resolved.number, 2);
        assert_eq!(resolved.revision, sha);
        assert!(lookup(path, 3, &project, &change).is_err());

        // Missing required project fields must fail before querying requests.
        for field in [
            "id",
            "private",
            "visibility",
            "full_name",
            "path_with_namespace",
        ] {
            if project.as_object().unwrap().contains_key(field)
                && !(matches!(provider, Provider::Github) && field == "visibility")
            {
                let mut bad = project.clone();
                bad.as_object_mut().unwrap().remove(field);
                assert!(
                    provider
                        .fetch(path, 2, |_, url| {
                            assert!(!url.contains(endpoint));
                            Ok(bad.clone())
                        })
                        .is_err(),
                    "{path} accepted missing project field {field}"
                );
            }
        }

        // Public or internal visibility must fail before reading requests.
        for bad_visibility in ["public", "internal"] {
            let mut bad = project.clone();
            bad["visibility"] = json!(bad_visibility);
            assert!(
                provider
                    .fetch(path, 2, |_, url| {
                        assert!(!url.contains(endpoint));
                        Ok(bad.clone())
                    })
                    .is_err(),
                "{path} accepted {bad_visibility} visibility"
            );
        }

        // A redirect to a different private project must stop before reading its requests.
        assert!(provider
            .fetch("other/repo", 2, |_, url| {
                assert!(!url.contains(endpoint));
                Ok(project.clone())
            })
            .is_err());

        let [head, base_id, revision] = fields;
        for (key, value) in [
            (head, json!(8)),
            (head, Value::Null),
            (base_id, json!(8)),
            ("/state", json!("closed")),
            (revision, json!("bad")),
            (revision, json!("F".repeat(40))),
            (revision, json!("g".repeat(40))),
            (revision, Value::Null),
        ] {
            let mut bad = change.clone();
            *bad.pointer_mut(key).unwrap() = value;
            assert!(
                lookup(path, 2, &project, &bad).is_err(),
                "{path} accepted invalid {key}"
            );
        }
    }
}

#[test]
fn provider_specific_privacy_and_consistency_guards_fail_closed() {
    let sha = "a".repeat(40);
    let other_sha = "b".repeat(40);

    // GitHub: merged PR, public/internal/mismatched nested repo, deleted fork head.repo=null.
    let gh_project = json!({"id": 7, "full_name": "org/repo", "private": true});
    let gh_change = json!({
        "number": 2, "state": "open", "merged": false,
        "base": {"repo": {"id": 7, "private": true, "visibility": "private", "full_name": "org/repo"}},
        "head": {"repo": {"id": 7, "private": true, "visibility": "private", "full_name": "org/repo"}, "sha": sha}
    });
    for (pointer, value) in [
        ("/merged", json!(true)),
        ("/head/repo", Value::Null),
        ("/head/repo/private", json!(false)),
        ("/base/repo/private", json!(false)),
        ("/head/repo/visibility", json!("internal")),
        ("/base/repo/visibility", json!("public")),
        ("/head/repo/full_name", json!("fork/repo")),
        ("/base/repo/full_name", json!("other/repo")),
    ] {
        let mut bad = gh_change.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(
            Provider::Github
                .fetch("org/repo", 2, |_, url| Ok(if url == "repos/org/repo" {
                    gh_project.clone()
                } else {
                    bad.clone()
                }))
                .is_err(),
            "github accepted {pointer}"
        );
    }

    // GitLab: dotted project path encodes '.' as %2E, project_id mismatch & diff_refs mismatch fail.
    let gl_project =
        json!({"id": 9, "path_with_namespace": "team/app.service", "visibility": "private"});
    let gl_change = json!({
        "iid": 4, "state": "opened", "project_id": 9, "target_project_id": 9, "source_project_id": 9,
        "sha": sha, "diff_refs": {"head_sha": sha}
    });
    let ok = Provider::Gitlab
        .fetch("team/app.service", 4, |cli, url| {
            assert_eq!(cli, "glab");
            match url {
                "projects/team%2Fapp%2Eservice" => Ok(gl_project.clone()),
                "projects/team%2Fapp%2Eservice/merge_requests/4" => Ok(gl_change.clone()),
                other => bail!("unexpected path {other}"),
            }
        })
        .unwrap();
    assert_eq!(ok.revision, sha);

    for (pointer, value) in [
        ("/project_id", json!(10)),
        ("/diff_refs/head_sha", json!(other_sha)),
        ("/diff_refs/head_sha", json!("not-a-sha")),
    ] {
        let mut bad = gl_change.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(
            Provider::Gitlab
                .fetch("team/app.service", 4, |_, url| Ok(
                    if url == "projects/team%2Fapp%2Eservice" {
                        gl_project.clone()
                    } else {
                        bad.clone()
                    }
                ))
                .is_err(),
            "gitlab accepted {pointer}"
        );
    }

    // Null diff_refs (e.g. minimal fixture) stays valid when sha is valid.
    let mut no_diff_refs = gl_change;
    no_diff_refs["diff_refs"] = Value::Null;
    assert_eq!(
        Provider::Gitlab
            .fetch("team/app.service", 4, |_, url| Ok(
                if url == "projects/team%2Fapp%2Eservice" {
                    gl_project.clone()
                } else {
                    no_diff_refs.clone()
                }
            ))
            .unwrap()
            .revision,
        sha
    );
}

#[test]
fn malformed_requests_never_contact_a_provider() {
    let unexpected = |_: &str, _: &str| -> Result<Value> { panic!("unexpected lookup") };
    for provider in [Provider::Github, Provider::Gitlab] {
        for repo in [
            "org",
            "org/",
            "/repo",
            "org//project",
            "org/../project",
            "org/./project",
            "org/a..b",
            "org/repo.",
            "org/-repo",
            "org/repo?x",
            "org/repo#1",
            "org/%2F",
        ] {
            assert!(
                provider.fetch(repo, 2, unexpected).is_err(),
                "accepted malformed repo {repo}"
            );
        }
        assert!(provider.fetch("org/repo", 0, unexpected).is_err());
    }
    assert!(Provider::Github
        .fetch("org/sub/repo", 2, unexpected)
        .is_err());
}

#[test]
fn cli_arg_parsing_enforces_strict_numbers_and_flags() {
    let s = |items: &[&str]| items.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
    assert!(parse_args(&s(&["--help"])).unwrap().is_none());

    let gh = parse_args(&s(&["github", "org/repo", "12"]))
        .unwrap()
        .unwrap();
    assert_eq!(gh.provider, Provider::Github);
    assert_eq!(gh.number, 12);
    assert_eq!(gh.workflow, None);

    let gl = parse_args(&s(&["gitlab", "org/sub/proj", "34", "--run", "check.yml"]))
        .unwrap()
        .unwrap();
    assert_eq!(gl.provider, Provider::Gitlab);
    assert_eq!(gl.number, 34);
    assert_eq!(gl.workflow.as_deref(), Some("check.yml"));

    for bad in [
        &[][..],
        &["github", "org/repo"],
        &["bitbucket", "org/repo", "1"],
        &["github", "org/repo", "0"],
        &["github", "org/repo", "01"],
        &["github", "org/repo", "+1"],
        &["github", "org/repo", "-1"],
        &["github", "org/repo", "abc"],
        &["github", "org/sub/repo", "1"],
        &["github", "org/repo", "1", "--run"],
        &["github", "org/repo", "1", "--run", ""],
        &["github", "org/repo", "1", "--other", "check.yml"],
    ] {
        assert!(parse_args(&s(bad)).is_err(), "accepted bad args: {bad:?}");
    }
}

#[test]
fn workflow_template_requires_active_revision_placeholder_and_fails_before_provider_call() {
    let sha = "c".repeat(40);
    let rendered = render_workflow(
        &format!(
            "jobs:\n  check:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo {REVISION_PLACEHOLDER} {REVISION_PLACEHOLDER}\n"
        ),
        &sha,
    )
    .unwrap();
    assert!(rendered.contains(&format!("{sha} {sha}")));
    assert!(!rendered.contains(REVISION_PLACEHOLDER));

    // Missing placeholder, comment-only placeholder, NUL byte, or invalid SHA must fail.
    for bad_template in [
        "",
        "jobs:\n  check:\n    steps: [{run: echo ok}]\n",
        &format!("# {REVISION_PLACEHOLDER}\njobs:\n  check:\n    steps: [{{run: echo ok}}]\n"),
        &format!("jobs:\n  check:\n    steps: [{{run: \"echo {REVISION_PLACEHOLDER}\0\"}}]\n"),
    ] {
        assert!(render_workflow(bad_template, &sha).is_err());
    }
    assert!(render_workflow(&format!("run: echo {REVISION_PLACEHOLDER}"), "bad").is_err());

    // Invalid local template must reject before contacting provider or hub.
    let s = |items: &[&str]| items.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
    let req = parse_args(&s(&["github", "org/repo", "1", "--run", "bad.yml"]))
        .unwrap()
        .unwrap();
    let err = execute(
        &req,
        |_| Ok("jobs:\n  check:\n    steps: [{run: echo unpinned}]\n".into()),
        |_, _| panic!("provider should not be called"),
        |_| panic!("verify should not be called"),
        |_, _| panic!("post should not be called"),
    )
    .unwrap_err();
    assert!(err.to_string().contains(REVISION_PLACEHOLDER));
}

#[test]
fn execute_submits_symmetrically_normalizes_hub_url_and_requires_hub_verification() {
    let sha = "d".repeat(40);
    let s = |items: &[&str]| items.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();

    for (provider, repo, base, change_path, project, change) in [
        (
            "github",
            "org/repo",
            "repos/org/repo",
            "repos/org/repo/pulls/1",
            json!({"id": 1, "private": true, "full_name": "org/repo"}),
            json!({"number": 1, "state": "open", "base": {"repo": {"id": 1}}, "head": {"repo": {"id": 1}, "sha": sha}}),
        ),
        (
            "gitlab",
            "root/app",
            "projects/root%2Fapp",
            "projects/root%2Fapp/merge_requests/1",
            json!({"id": 1, "visibility": "private", "path_with_namespace": "root/app"}),
            json!({"iid": 1, "state": "opened", "source_project_id": 1, "target_project_id": 1, "sha": sha}),
        ),
    ] {
        let req = parse_args(&s(&[provider, repo, "1", "--run", "check.yml"]))
            .unwrap()
            .unwrap();
        let posted = Cell::new(false);
        let reply = execute(
            &req,
            |path| match path {
                "check.yml" => Ok(format!(
                    "jobs:\n  verify:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo {REVISION_PLACEHOLDER}\n"
                )),
                "config-worker.json" => Ok(json!({"url": "http://127.0.0.1:8787/"}).to_string()),
                other => bail!("unexpected file {other}"),
            },
            |_, url| {
                if url == base {
                    Ok(project.clone())
                } else {
                    assert_eq!(url, change_path);
                    Ok(change.clone())
                }
            },
            |_| Ok("127.0.0.1".into()),
            |url, body| {
                assert_eq!(url, "http://127.0.0.1:8787/api/workflow");
                assert!(body["source"].as_str().unwrap().contains(&sha));
                posted.set(true);
                Ok(json!({"id": "wf-1"}))
            },
        )
        .unwrap();
        assert!(posted.get());
        assert_eq!(
            reply,
            json!({
                "provider": provider,
                "repo": repo,
                "number": 1,
                "revision": sha,
                "workflow": {"id": "wf-1"},
            })
        );

        // Hub identity verification failure must block submission.
        let err = execute(
            &req,
            |path| match path {
                "check.yml" => Ok(format!("run: echo {REVISION_PLACEHOLDER}\n")),
                "config-worker.json" => Ok(json!({"url": "http://127.0.0.1:8787"}).to_string()),
                other => bail!("unexpected file {other}"),
            },
            |_, url| {
                Ok(if url == base {
                    project.clone()
                } else {
                    change.clone()
                })
            },
            |_| bail!("Hub identity changed"),
            |_, _| panic!("post should not run when hub verification fails"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("Hub identity changed"));
    }
}
