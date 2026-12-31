use super::*;

fn job(patch: V) -> Result<V> {
    let mut spec = json!({"steps":[{"run":"echo ready"}]});
    spec.as_object_mut()
        .unwrap()
        .extend(patch.as_object().unwrap().clone());
    let plan = parse(&json!({"jobs":{"test":spec}}).to_string(), &json!({}))?;
    Ok(plan["jobs"][0].clone())
}

#[test]
fn matrix_aliases_and_fan_in_keep_user_order() {
    let plan = parse(
        r#"name: Tests
on: workflow_dispatch
jobs:
  end:
    needs: [shards, lint]
    services: &services
      db: { image: "redis:7", options: "--label hydra.reuse=true", env: { LIMIT: 2 } }
    steps: [{run: echo end}]
  lint:
    runs-on: [self-hosted, hydra]
    steps: [{run: echo lint}]
  shards:
    needs: lint
    name: ${{ matrix.os }} ${{ matrix.n }}
    strategy:
      fail-fast: false
      matrix:
        os: [a,b]
        n: [1,2]
        exclude: [{os: a, n: 1}]
        include: [{os: c, n: 3}]
    services: *services
    steps:
      - run: echo ${{ matrix.n }}
"#,
        &json!({}),
    )
    .unwrap();
    let jobs = plan["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 6);
    assert_eq!(
        jobs[0]["needs"],
        json!(["shards[1]", "shards[2]", "shards[3]", "shards[4]", "lint"])
    );
    assert_eq!(jobs[1]["localOnly"], true);
    for (j, name) in jobs[2..].iter().zip(["a 2", "b 1", "b 2", "c 3"]) {
        assert_eq!(j["name"], name);
        assert_eq!(j["needs"], json!(["lint"]));
        assert_eq!(j["services"], jobs[0]["services"]);
        assert_eq!(
            j["services"]["db"],
            json!({"image":"redis:7","env":{"LIMIT":"2"},"reuse":true})
        );
    }
}

#[test]
fn cache_and_shell_escaping() {
    let plan = parse(
        r#"on: push
env: { Z: first, A: global }
jobs:
  build:
    env: { A: job }
    strategy:
      matrix:
        include: [{node: 20}]
    steps:
      - uses: actions/checkout@v4
      - uses: actions/cache@v5
        id: deps
        with:
          path: |
            ~/.npm
            /work/out/${{ matrix.node }}
          key: ${{ runner.os }}-${{runner.arch}}-${{ hashFiles( './package-lock.json' ) }}
          restore-keys: ${{ runner.os }}-${{matrix.node}}
      - if: "${{ steps.deps.outputs.cache-hit != 'true' }}"
        env: { A: "a'b" }
        run: echo ready
      - run: echo ${{ matrix.node }}
"#,
        &json!({"event":"push"}),
    )
    .unwrap();
    let j = &plan["jobs"][0];
    assert_eq!(j["checkout"], true);
    assert_eq!(
        j["caches"],
        json!([{"id":"deps","paths":[".npm","out/20"],"key":"Linux-${{ runner.arch }}-${{ hashFiles('package-lock.json') }}","restoreKeys":["Linux-20"]}])
    );
    assert_eq!(
        j["command"],
        r#"set -e
if [ "$HYDRA_CACHE_HIT_0" != 'true' ]; then env 'Z=first' 'A=a'\''b' /bin/sh -ec 'echo ready'; fi
env 'Z=first' 'A=job' /bin/sh -ec 'echo 20'"#
    );
}

#[test]
fn revision_keys_require_a_signed_checkout() {
    let source = |on: &str, checkout: &str, key: &str, restore: &str| {
        format!("on: {on}\njobs:\n  build:\n    steps:\n{checkout}      - uses: actions/cache@v5\n        with: {{path: lib, key: '{key}', restore-keys: '{restore}'}}\n      - run: echo ready\n")
    };
    let (checkout, key) = ("      - uses: actions/checkout@v4\n", "lib-${{github.sha}}");
    for event in ["push", "pull_request"] {
        let raw = source(event, checkout, key, "lib-");
        let plan = parse(&raw, &json!({"event":event})).unwrap();
        assert_eq!(
            plan["jobs"][0]["caches"][0],
            json!({"paths":["lib"],"key":"lib-${{ github.sha }}","restoreKeys":["lib-"]})
        );
    }
    let long = format!("{}${{{{ github.sha }}}}", "k".repeat(473));
    for (on, options, raw) in [
        ("workflow_dispatch", json!({}), ["", key, "lib-"]),
        (
            "workflow_dispatch",
            json!({"event":"workflow_dispatch"}),
            [checkout, key, "lib-"],
        ),
        ("push", json!({"event":"push"}), ["", key, "lib-"]),
        ("push", json!({"event":"push"}), [checkout, "lib", key]),
    ] {
        let error = parse(&source(on, raw[0], raw[1], raw[2]), &options).unwrap_err();
        assert!(
            error.to_string().contains("github.sha only in key"),
            "{error}"
        );
    }
    assert!(parse(
        &source("push", checkout, &long, "k"),
        &json!({"event":"push"})
    )
    .is_err());
    assert!(parse(
        &source("push", checkout, &long[1..], "k"),
        &json!({"event":"push"})
    )
    .is_ok());
}

#[test]
fn local_secrets_and_trigger_constraints() {
    let spec = r#"on:
  schedule:
    - cron: '47 5 * * *'
jobs:
  build:
    runs-on: [self-hosted, hydra]
    secrets: [KEY, TARGET]
    steps:
      - uses: actions/checkout@v6
      - run: echo ready
"#;
    let opts = json!({"event":"schedule"});
    let plan = parse(spec, &opts).unwrap();
    assert_eq!(plan["schedule"], 347);
    assert_eq!(plan["jobs"][0]["secrets"], json!(["KEY", "TARGET"]));
    for patch in [
        spec.replace("47 5", "60 1"),
        spec.replace("TARGET", "KEY"),
        spec.replace("[self-hosted, hydra]", "ubuntu-latest"),
        spec.replace("    steps:", "    volumes: ['x:/x:ro']\n    steps:"),
    ] {
        assert!(parse(&patch, &opts).is_err());
    }
    let pr = spec.replace("\n  schedule:\n    - cron: '47 5 * * *'", " pull_request");
    assert!(parse(&pr, &json!({"event":"pull_request"})).is_err());
    assert!(parse(spec, &json!({})).is_err());
}

#[test]
fn constrained_macos_gpu_and_native_model() {
    let mac=job(json!({"runs-on":"macos-latest","requires":{"arch":"arm64","xcode":">=26.1"},"volumes":["code:/Volumes/code:ro"]})).unwrap();
    assert_eq!(mac["os"], "macos");
    assert_eq!(mac["cpu"], 2);
    assert_eq!(mac["ram"], 4);
    assert_eq!(mac["requires"]["xcode"], "26.1");
    let cuda = job(json!({"requires":{"gpu-memory":">=24GiB"}})).unwrap();
    assert_eq!(cuda["requires"], json!({"gpuMemory":24,"gpu":"cuda"}));
    let model = |o: &str| {
        job(
            json!({"services":{"model":{"image":"native://llama","volumes":["models:/weights:ro"],"requires":{"gpu-memory":"24G"},"options":o}}}),
        )
    };
    let j = model("--model /weights/sub/name.gguf --parallel=1 --ctx-size 1024").unwrap();
    assert_eq!(j["services"]["model"]["model"], "models:/sub/name.gguf");
    for bad in [
        "--model /weights/../name.gguf",
        "--model /weights/name.gguf --port 90",
        "--model /weights/name.gguf --parallel 17",
        "--model /weights/name-00001-of-00003.gguf",
    ] {
        assert!(model(bad).is_err());
    }
}

#[test]
fn process_limit_is_a_bounded_opt_in_for_linux_jobs() {
    let plain = job(json!({})).unwrap();
    assert!(plain["requires"].get("pids").is_none());
    for value in [json!(1), json!(512), json!("512"), json!(2048)] {
        let j = job(json!({"requires":{"pids":value}})).unwrap();
        let expected: u32 = value.to_string().trim_matches('"').parse().unwrap();
        assert_eq!(j["requires"], json!({"pids":expected}));
    }
    let matrix = json!({"requires":{"pids":"${{ matrix.n }}"},"strategy":{"matrix":{"n":[300]}}});
    assert_eq!(job(matrix).unwrap()["requires"]["pids"], 300);
    for bad in [
        json!(0),
        json!(-1),
        json!(2049),
        json!(99999),
        json!(1.5),
        json!(">=512"),
        json!("512G"),
        json!("0512"),
        json!(""),
        json!("unlimited"),
        json!(true),
        json!(null),
        json!([512]),
    ] {
        assert!(job(json!({"requires":{"pids":bad}})).is_err(), "{bad}");
    }
    for patch in [
        json!({"runs-on":"macos-latest","requires":{"pids":512}}),
        json!({"services":{"db":{"image":"db","requires":{"pids":512}}}}),
    ] {
        let error = job(patch).unwrap_err().to_string();
        assert!(error.contains("pids"), "{error}");
    }
}

#[test]
fn a_job_can_be_limited_to_one_event() {
    let source = |condition: &str| {
        json!({"on":["pull_request","push"],"jobs":{
            "test":{"steps":[{"run":"test"}]},
            "long":{"if":condition,"needs":"test","runs-on":["self-hosted","hydra"],"secrets":["KEY"],
                "steps":[{"uses":"actions/checkout@v4"},{"run":"long"}]},
            "end":{"needs":["long","test"],"steps":[{"run":"end"}]},
        }})
        .to_string()
    };
    let needs = |condition, event| -> Vec<(String, V)> {
        let plan = parse(&source(condition), &json!({"event":event})).unwrap();
        let jobs = plan["jobs"].as_array().unwrap();
        jobs.iter()
            .map(|j| (j["key"].as_str().unwrap().into(), j["needs"].clone()))
            .collect()
    };
    let push = "github.event_name == 'push'";
    let all = [
        ("test".into(), json!([])),
        ("long".into(), json!(["test"])),
        ("end".into(), json!(["long", "test"])),
    ];
    let rest = [("test".into(), json!([])), ("end".into(), json!(["test"]))];
    assert_eq!(needs(push, "push"), all);
    assert_eq!(needs("${{ github.event_name=='push' }}", "push"), all);
    assert_eq!(needs(push, "pull_request"), rest);
    // Whatever needs a skipped job waits for what that job needed.
    let chain = r#"{"on":["pull_request","push"],"jobs":{
        "c":{"needs":"b","steps":[{"run":"c"}]},
        "b":{"needs":"a","if":"github.event_name == 'pull_request'","steps":[{"run":"b"}]},
        "a":{"steps":[{"run":"a"}]}}}"#;
    let plan = parse(chain, &json!({"event":"push"})).unwrap();
    assert_eq!(plan["jobs"].as_array().unwrap().len(), 2);
    assert_eq!(plan["jobs"][0]["needs"], json!(["a"]));
    // A skipped job is checked all the same, and no other expression is guessed at.
    let secret_on_pr = source("github.event_name == 'pull_request'");
    assert!(parse(&secret_on_pr, &json!({"event":"push"})).is_err());
    for other in [
        json!("github.event_name != 'push'"),
        json!("github.event_name == 'schedule'"),
        json!("github.event_name == 'push' || always()"),
        json!("github.ref == 'refs/heads/main'"),
        json!(""),
        json!(true),
    ] {
        let error = job(json!({"if":other})).unwrap_err().to_string();
        assert!(error.contains("github.event_name == 'push'"), "{error}");
    }
    let error = job(json!({"if":push})).unwrap_err().to_string();
    assert_eq!(error, "No job runs for this event");
}

#[test]
fn malformed_yaml_cycles_and_bounds() {
    for raw in [
        "",
        "jobs: a\njobs: b",
        "jobs: !custom {}",
        "jobs: &a [*a]",
        "jobs: {}\n---\njobs: {}",
        "jobs: {constructor: {steps: [{run: echo}]}}",
        "jobs: {a: {needs: b, steps: [{run: echo}]}, b: {needs: a, steps: [{run: echo}]}}",
    ] {
        assert!(parse(raw, &json!({})).is_err());
    }
    assert!(parse(&"a".repeat(65537), &json!({})).is_err());
    for patch in [
        json!({"needs":["test","test"]}),
        json!({"strategy":{"matrix":{"x":vec![1;9],"y":vec![1;9]}}}),
        json!({"steps":[{"run":"x".repeat(8193)}]}),
        json!({"steps":[{"run":"echo ${{ matrix.x }}"}],"strategy":{"matrix":{"x":["$(echo unsafe)"]}}}),
        json!({"steps":[{"uses":"actions/cache@v4","with":{"path":"build\nbuild/lib","key":"a"}},{"run":"ok"}]}),
        json!({"volumes":["src:/work:rw"]}),
        json!({"requires":{"gpu":"metal","gpu-memory":24}}),
        json!({"env":{"HYDRA_ARCH":"arm64"},"requires":{"arch":"x64"}}),
        json!({"services":{"db":{"image":"db","options":"--privileged"}}}),
    ] {
        assert!(job(patch).is_err())
    }
}

#[test]
fn push_concurrency_and_cooldown_policy() {
    let yaml = |push: &str| {
        format!(
            "name: Verify\non:\n  pull_request:\n  push:\n{push}\njobs:\n  check:\n    steps:\n      - run: echo ok\n"
        )
    };
    let plan = parse(
        &yaml("    cancel-in-progress: false\n    cooldown: 5m"),
        &json!({"event": "push"}),
    )
    .unwrap();
    assert_eq!(
        plan["pushPolicy"],
        json!({"cancelInProgress": false, "cooldownMs": 300_000})
    );
    // Pull requests accept and validate the same workflow with on.push policy.
    let pr_plan = parse(
        &yaml("    cancel-in-progress: false\n    cooldown: 5m"),
        &json!({"event": "pull_request"}),
    )
    .unwrap();
    assert_eq!(
        pr_plan["pushPolicy"],
        json!({"cancelInProgress": false, "cooldownMs": 300_000})
    );
    for (spec, expected_ms) in [
        ("    cancel-in-progress: false", 0),
        ("    cancel-in-progress: false\n    cooldown: 0", 0),
        ("    cancel-in-progress: false\n    cooldown: '0'", 0),
        ("    cancel-in-progress: false\n    cooldown: 30s", 30_000),
        (
            "    cancel-in-progress: false\n    cooldown: 24h",
            86_400_000,
        ),
    ] {
        let p = parse(&yaml(spec), &json!({"event": "push"})).unwrap();
        assert_eq!(
            p["pushPolicy"],
            json!({"cancelInProgress": false, "cooldownMs": expected_ms})
        );
    }
    // Explicit default omits pushPolicy.
    let default_plan = parse(
        &yaml("    cancel-in-progress: true\n    cooldown: 0"),
        &json!({"event": "push"}),
    )
    .unwrap();
    assert!(default_plan["pushPolicy"].is_null());
    // Manual dispatch still rejects non-dispatch triggers.
    assert!(parse(&yaml("    cancel-in-progress: false"), &json!({})).is_err());
    // Invalid push policy combinations and bounds are rejected on both push and pull_request.
    for bad in [
        "    cooldown: 5m",
        "    cancel-in-progress: true\n    cooldown: 5m",
        "    cancel-in-progress: false\n    cooldown: 25h",
        "    cancel-in-progress: false\n    cooldown: 86401s",
        "    cancel-in-progress: false\n    cooldown: 5d",
        "    cancel-in-progress: false\n    cooldown: -5m",
        "    cancel-in-progress: false\n    cooldown: 0m",
        "    cancel-in-progress: 'false'",
        "    branches: [main]",
    ] {
        for event in ["push", "pull_request"] {
            assert!(
                parse(&yaml(bad), &json!({"event": event})).is_err(),
                "expected failure for {bad} on {event}"
            );
        }
    }
    // Filters on pull_request remain unsupported.
    assert!(parse(
        "on:\n  pull_request:\n    branches: [main]\n  push:\njobs:\n  check:\n    steps:\n      - run: echo ok\n",
        &json!({"event": "pull_request"})
    )
    .is_err());
}

#[test]
fn a_time_limit_is_a_whole_number_of_minutes_up_to_a_day() {
    let with = |limit: V| job(json!({"timeout-minutes":limit}));
    assert_eq!(with(json!(5)).unwrap()["timeoutMinutes"], 5);
    assert_eq!(with(json!(1440)).unwrap()["timeoutMinutes"], 1440);
    assert!(job(json!({})).unwrap()["timeoutMinutes"].is_null());
    for bad in [
        json!(0),
        json!(1441),
        json!(-1),
        json!(1.5),
        json!("soon"),
        V::Null,
    ] {
        assert!(with(bad.clone()).is_err(), "{bad}");
    }
}

#[test]
fn a_declared_image_names_repository_files_for_local_checkouts() {
    let yaml = |image: &str, runs: &str| {
        format!("on: push\nimage: {image}\njobs:\n  test:\n    runs-on: {runs}\n    steps:\n      - uses: actions/checkout@v4\n      - run: make test\n")
    };
    let push = json!({"event":"push"});
    let good = "{dockerfile: .hydra/Dockerfile, inputs: [Cargo.lock, crates/a]}";
    let plan = parse(&yaml(good, "[self-hosted, hydra]"), &push).unwrap();
    assert_eq!(
        plan["jobs"][0]["image"],
        json!({"dockerfile":".hydra/Dockerfile","inputs":["Cargo.lock","crates/a"]})
    );
    assert!(parse(&yaml(good, "ubuntu-latest"), &push).is_err());
    // The job that uses the image may be one that this event leaves out.
    let limited = format!(
        "{}    if: github.event_name == 'push'\n  lint:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make lint\n",
        yaml(good, "[self-hosted, hydra]").replace("on: push", "on: [push, pull_request]")
    );
    let plan = parse(&limited, &json!({"event":"pull_request"})).unwrap();
    assert_eq!(plan["jobs"].as_array().unwrap().len(), 1);
    assert!(plan["jobs"][0]["image"].is_null());
    for bad in [
        "node:22",
        "{dockerfile: Dockerfile}",
        "{dockerfile: Dockerfile, inputs: []}",
        "{dockerfile: ../Dockerfile, inputs: [a]}",
        "{dockerfile: Dockerfile, inputs: [/etc/passwd]}",
        "{dockerfile: Dockerfile, inputs: [.git/config]}",
        "{dockerfile: Dockerfile, inputs: [--output=x]}",
        "{dockerfile: Dockerfile, inputs: [a], args: [b]}",
    ] {
        assert!(
            parse(&yaml(bad, "[self-hosted, hydra]"), &push).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn a_lane_job_runs_in_the_guest_within_a_budget() {
    let plan = |job: V, event: &str| {
        let source = json!({"on":["pull_request","push"],"jobs":{"main":job}}).to_string();
        parse(&source, &json!({ "event": event }))
    };
    let lane = json!({"lane":"main-batch","if":"github.event_name == 'push'","timeout-minutes":20,
        "env":{"HYDRA_CPU":10,"HYDRA_RAM":12}});
    let j = plan(lane.clone(), "push").unwrap()["jobs"][0].clone();
    assert_eq!(
        json!([
            j["key"],
            j["lane"],
            j["cpu"],
            j["ram"],
            j["timeoutMinutes"],
            j["checkout"],
            j["localOnly"]
        ]),
        json!(["main", "main-batch", 10, 12, 20, true, true])
    );
    assert!(plan(lane.clone(), "pull_request").is_err());
    for (key, value) in [
        ("lane", json!("../x")),
        ("steps", json!([{"run":"true"}])),
        ("runs-on", json!("ubuntu-latest")),
        ("strategy", json!({"matrix":{"n":[1,2]}})),
        ("secrets", json!(["TOKEN"])),
        ("timeout-minutes", json!(0)),
        ("env", json!({"MODE":"fast"})),
    ] {
        let mut bad = lane.clone();
        bad[key] = value;
        assert!(plan(bad, "push").is_err(), "{key}");
    }
    let source = json!({"repository":"org/product","revision":"a".repeat(40)});
    let mut with = lane.clone();
    with["sources"] = json!({"product":source});
    assert_eq!(
        plan(with.clone(), "push").unwrap()["jobs"][0]["sources"]["product"],
        source
    );
    for bad in [
        json!({}),
        json!({"../up":source}),
        json!({"product":{"repository":"org/product","revision":"main"}}),
        json!({"product":{"repository":"https://example.org/x","revision":"a".repeat(40)}}),
    ] {
        with["sources"] = bad;
        assert!(plan(with.clone(), "push").is_err());
    }
    with = json!({"lane":"main-batch","sources":{"product":{"repository":"org/product","revision":"submodule"}}});
    assert!(plan(with, "pull_request").is_ok());
    let manual = json!({"jobs":{"main":{"lane":"main"}}}).to_string();
    assert!(parse(&manual, &json!({})).is_err());
}

#[test]
fn shared_memory_is_part_of_a_linux_job() {
    let ask = |shm: V| job(json!({"requires":{"memory":4,"shm":shm}}));
    assert_eq!(ask(json!("2GiB")).unwrap()["requires"]["shm"], 2);
    assert!(ask(json!(4)).is_ok());
    assert!(ask(json!(5)).is_err() && ask(json!(0)).is_err());
    assert!(job(json!({"runs-on":"macos-latest","requires":{"shm":1}})).is_err());
    assert!(job(json!({"services":{"db":{"image":"db","requires":{"shm":1}}}})).is_err());
}
