# Running a workflow in Hydra

This guide covers YAML that the Hydra hub schedules on your devices. For a workflow in `.github/workflows/` assigned by GitHub Actions, use [the runner guide](https://minusxai.github.io/hydra/docs/runner.html#workflow). The syntax restrictions below apply only to Hydra-scheduled workflows.

Open **Workflows** in the private dashboard and submit trusted YAML. This runs once on your enrolled devices. It does not enable a GitHub trigger or modify the repository’s existing CI.

```yaml
name: Parallel smoke test
on: workflow_dispatch
jobs:
  test:
    runs-on: ubuntu-latest
    strategy:
      fail-fast: false
      matrix:
        shard: [1, 2]
    env:
      HYDRA_CPU: 1
      HYDRA_RAM: 1
    steps:
      - run: echo "Testing shard ${{ matrix.shard }}"
  finish:
    runs-on: ubuntu-latest
    needs: test
    steps:
      - run: echo "Both shards passed"
```

Commands execute inside the job environment. The default Linux image, `node:22.23.4-bookworm-slim`, provides a shell and Node.js for the examples below. The Hydra worker runs as a native executable. A [repository image](#linux-toolchains) supplies its own tools.

Hydra schedules each shard independently. `finish` waits for both to succeed. A failure skips dependent jobs while independent jobs continue. `needs` can name one job or a list. Every job has a fresh working directory. Dependencies carry completion status only.

## Reuse files across Linux jobs

In **Workflows**, run this twice. On the first run the job builds a file. On a matching worker the next run restores it, skips the build step and still checks the result.

```yaml
name: Reuse a built file
jobs:
  check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/cache@v4
        id: tools
        with:
          path: .tools
          key: tools-${{ runner.os }}-${{ runner.arch }}-v1
      - if: steps.tools.outputs.cache-hit != 'true'
        run: mkdir -p .tools && echo ready > .tools/status
      - run: grep ready .tools/status
```

**Choose the inputs.** Change the key when the inputs or toolchain change. For a verified repository checkout, place the cache after checkout and before the first command. A package download cache can use these inputs in `with`.

```yaml
path: ~/.npm
key: npm-${{ runner.os }}-${{ runner.arch }}-${{ hashFiles('package-lock.json') }}
restore-keys: |
  npm-${{ runner.os }}-${{ runner.arch }}-
```

For downloads always run the install step. An exact key only establishes which files were restored. A prefix match supplies a starting point for an incremental build. Hydra tries prefixes in order, newest creation first within a prefix, and finishes its own scope before main’s. Each job gets a private writable copy. Success can save a new key. Existing snapshots stay immutable.

**Keep a snapshot fresh.** A saved key is never written again, so a fixed key keeps its first snapshot. For an incremental build let every push save its own with `github.sha` and start from the newest.

```yaml
path: target
key: build-${{ runner.os }}-${{ runner.arch }}-${{ github.sha }}
restore-keys: |
  build-${{ runner.os }}-${{ runner.arch }}-
```

`github.sha` is the verified revision of the checkout, which for a PR is its merge commit. It works only in `key`, after checkout, in signed push and pull request runs. Manual and scheduled runs reject it.

**Scope.** Each worker stores its own snapshots. Linux snapshots are automatically separated by execution architecture, even with a literal key or a broad restore prefix. Older untyped entries expire normally. Manual jobs share a scope, each repository has a main scope, and each PR has a separate scope. A PR job can also restore from its own repository’s main scope. It tries the exact key in its own scope, the exact key in main, its own prefix matches, then main’s prefix matches. It saves only to its own scope, and an exact hit from main saves nothing. Main never reads PR snapshots and PRs never read each other’s. Never cache credentials. Jobs using secret files cannot use caches. Among eligible workers, Hydra prefers exact keys, then likely matches, then the device with the most free CPU. The worker verifies file hashes after checkout. A hosted overflow job starts cold and runs the miss path. No snapshot travels to GitHub.

**Supported syntax.** Use up to four `actions/cache@v4` or `@v5` steps with up to eight distinct, nonoverlapping paths total. Use relative paths under the working directory, `~/` or `/work/`. Paths cannot include globs, traversal or symlinks at the cache root. Keys support matrix values, runner OS and architecture, `github.sha` as described above, and a single literal file for `hashFiles`. A missing file produces an empty digest. An empty final key is invalid. A run step can compare `steps.ID.outputs.cache-hit` with `'true'`, `'false'` or `''` using `==` or `!=`. Those values represent exact, prefix and missing respectively. Other action inputs and conditions are unsupported.

**Manage storage.** The Caches tab shows measured snapshot sizes, hits and last use. Each device starts with a 5 GiB budget and can retain up to 256 entries. To fit the limit the worker removes idle entries with a newer snapshot of the same key template, scope and paths, then the least recently used. Setting zero disables caching and removes idle entries. Active entries stay protected. The budget counts retained logical bytes, excluding temporary job copies. Remove a single entry or clear idle entries by age. These controls never prune the entire Docker engine. Images and build cache totals can overlap and include unrelated work. Repository images, persistent volumes and model weights keep their own storage.

## Connect a service

A job’s `services` declaration requests **on-demand** dependencies. Hydra starts them for the consuming jobs and tears them down after the last consumer finishes. For an application that stays up between workflow runs, see [persistent services](docs/integrations.md#run-a-persistent-service).

Replace the first job’s `steps` section with these two fields. The Node command retries while Redis starts, then checks the response.

```yaml
    services:
      cache:
        image: redis:7-alpine
        options: --label hydra.reuse=true
    steps:
      - run: |
          node --input-type=module <<'JS'
          import {connect} from 'node:net'
          import {once} from 'node:events'
          import {setTimeout as sleep} from 'node:timers/promises'
          for (let i = 0; ; i++) {
            const client = connect(6379, 'cache')
            try {
              client.write('PING\r\n')
              const [reply] = await once(client, 'data', {signal: AbortSignal.timeout(1000)})
              if (!reply.toString().startsWith('+PONG')) throw Error('Unexpected reply')
              break
            } catch (error) {
              if (i === 19) throw error
              await sleep(250)
            } finally { client.destroy() }
          }
          JS
```

- The job reaches `cache:6379` on its private Docker network. No host ports are published. Hydra waits for a bundled Docker health check when present. Otherwise the step should check readiness.
- Each Docker service reserves one additional core and 1 GiB per consumer by default, even if reused. Use a trusted image. Service `env` values must fit on one line.
- By default each job gets a fresh service. The optional `reuse: true` field or Docker label permits concurrent jobs in this workflow on one device to reuse an identical alias, image and environment. To copy this definition, change `cache:` to `cache: &cache` and declare `services: {cache: *cache}` in another job. An anchor copies the definition. The label enables reuse.
- Each consumer must work with a fresh instance and isolate its own data on a reused instance. The service can disappear after its last consumer finishes. Docker services are local to the consumer. Native services can run on a different device.
- GitHub passes the label to Docker but still runs separate instances. GitHub runner-hosted steps need different connectivity, such as published ports on localhost. This example uses Hydra’s container network.

## Supported subset

| Field | Behavior |
| --- | --- |
| `on` | Optional only for dashboard runs, which accept `workflow_dispatch`. A repository workflow needs `[pull_request, push]` without filters, or a mapping with `push: {cancel-in-progress: false, cooldown: 5m}` (duration in `s`, `m` or `h` up to `24h`; `cooldown` requires `cancel-in-progress: false`). A separate daily workflow can use one UTC schedule. |
| `runs-on` | `ubuntu-latest` (default) or `[self-hosted, hydra]` selects a Linux container, offline by default. The latter stays local and can use a repository-specific toolchain. `macos-latest` selects an offline disposable Tart clone with the installed guest toolchain. |
| Job `if` | Only `github.event_name == 'push'` or `github.event_name == 'pull_request'`. For any other event, dashboard runs included, the job is left out of the run and counts as passed: a job that needs it still runs, after everything the skipped job itself needed. GitHub would skip such a job too. At least one job must remain. |
| `env` | Workflow, job and step values, with the most specific taking precedence. Treat commands, configuration and logs as visible to operators. Never paste secrets. |
| `secrets` | A job can request named files from an enrolled worker on trusted main pushes and schedules. See [Secret files](#secret-files). |
| Placement | Job or workflow `env` can set `HYDRA_CPU` and `HYDRA_RAM` (positive whole CPUs and GiB, default 1 each, at least 2 CPUs and 4 GiB for macOS jobs), `HYDRA_DEVICE` (the device's key under `devices` in `config-hub.json`) and `HYDRA_ARCH` (`x64`, `arm64` or `arm`). GitHub treats these as ordinary variables. |
| `timeout-minutes` | A whole number of minutes from 1 to 1440 on a job, 360 by default. See [Time limits](#time-limits). |
| `image` | At the top level, the Dockerfile that provides this repository's tools. See [Declare the image in the workflow](#declare-the-image-in-the-workflow). |
| `lane` | In place of `runs-on` and `steps`, a check that runs in the repository’s own Linux guest. See [Run a lane in the guest](#run-a-lane-in-the-guest). |
| `strategy.matrix` | Up to 16 scalar axes, `include` and `exclude`. Use `fail-fast: false` for matching behavior. Hydra always finishes independent jobs. |
| `steps` | Each `run` executes in its own `sh -e` process. Files persist across steps. Use `env` for complex matrix values and quote shell variables. Use `${{ matrix.key }}` in shell steps and the cache conditions described above. |

Use at most 64 KiB of YAML, 64 expanded jobs, 64 steps and eight services per job. All steps of one job together, compiled with their environment assignments, fit in 8,192 characters. Hydra rejects unsupported fields before scheduling, including arbitrary actions, any other `if` expression, arbitrary Docker options, custom triggers, secrets expressions and reusable workflows. Keep repository-specific jobs that require these features in their existing CI lanes.

### Time limits

```yaml
jobs:
  test:
    runs-on: [self-hosted, hydra]
    timeout-minutes: 20
```

Jobs start in the order they arrived. A newer job may start before one that still waits for room, but only on what the older one leaves free, so small jobs never hold up a large one. The clock starts when Hydra gives the job to a device, so preparation counts and waiting in the queue does not. A job over its limit is stopped and ends as failed with “Timed out after 20 minutes”. This also covers macOS guests and jobs that overflow to GitHub, where GitHub itself stops every job after 360 minutes.

## Place the job and its service independently

```yaml
jobs:
  test:
    runs-on: ubuntu-latest
    services:
      model:
        image: native://llama
        volumes: ["models:/models:ro"]
        requires:
          gpu-memory: ">=24GiB"
        options: --model /models/example.gguf --ctx-size 32768 --parallel 1
        reuse: true
    steps:
      - run: node -e "fetch('http://model:8080/v1/models').then(r => { if (!r.ok) process.exit(1) })"
  ios:
    runs-on: macos-latest
    requires:
      xcode: ">=26.5"
      cpu: 4
      memory: 8GiB
    steps:
      - run: xcodebuild -version
```

- Replace the model filename with one on a registered read-only volume. The worker verifies fit before starting the registered binary. It accepts `--model`, `--alias`, `--ctx-size`, `--parallel`, `--batch-size`, `--ubatch-size`, `--ctx-checkpoints`, `--cache-type-k`, `--cache-type-v` and `--flash-attn`. No native shell or arbitrary binary is exposed.
- The Linux consumer receives only its declared aliases. A native Linux relay inside the private Docker network forwards requests over an authenticated private-network connection (cross-device service endpoints require addresses in `100.64.0.0/10`; see [network limits](docs/network.md#limits)). For manual macOS or Windows workers install the [matching Linux relay](README.md#build-for-a-mixed-fleet). The token stays in worker and hub memory. Hydra waits for readiness and releases the GPU after the last consumer exits and the server stops. Reuse requires identical settings within one workflow. A service can disappear between sequential jobs.
- `requires` accepts whole `cpu`, `memory`, `disk` and `gpu-memory` minima (bare quantities, G and GiB for memory and disk, optional >=), `arch` (arm64, arm or x64), `gpu` (cuda or metal) and a minimum `xcode` version on macOS. Omit the GPU backend for portable inference. Request GPU memory directly on a Linux job only for verified CUDA Docker workers. There is one exclusive GPU allocation per device. Memory estimates are admission checks, not a hard GPU limit. Metal shares system RAM. Disk is accounted, not quota-enforced.
- Each Linux job can run 128 processes and threads at once. Add `requires: {pids: 512}` for tools such as Chrome that need more. Use a whole number up to 2048 without `>=`. Services and macOS jobs do not accept it, and a job that sets it never overflows to hosted runners. All other limits stay the same. `/tmp` holds 128 MB, so for larger temporary files set `TMPDIR` to a directory under the working directory, such as `mkdir -p .tmp && export TMPDIR="$PWD/.tmp"` in that step.
- `/dev/shm` holds 64 MB. Add `requires: {shm: 4GiB}` for tools such as Chrome or an in-memory database that need more. It is part of the job’s memory, so it cannot exceed that. The rules for services, macOS jobs and hosted runners are those of `pids`.
- Leave `arch` out for portable commands. Set `requires: {arch: x64}` for a downloaded x86-64 binary. Hydra cannot infer binary requirements from shell scripts. Linux follows the Docker engine, macOS follows the guest. Hosted overflow requires x64 compatibility.
- Docker services run beside the job, so their architecture constraints must agree. Hydra checks local runtime and toolchain images, pulls missing services for the selected platform and verifies them before launching commands. An incompatible image excludes that device for this job. Hydra tries another eligible device without enabling emulation. A cached foreign image stays untouched. Native services match their own host independently.
- Named volumes use `name:/path:ro` or `name:/path:rw`. Use the [named mounts configured on the worker](INSTALL.md), separate from the volumes created for shell jobs in the dashboard. Data stays on its device. The guest path for macOS must be `/Volumes/name`. macOS jobs do not currently consume service aliases.
- GitHub Actions cannot execute the extensions directly. Keep this YAML in `.hydra/`. The normal GitHub workflow is only an executor. Standard Docker service labels still work.

## Connect a trusted repository

Use the [signed repository webhook](README.md#private-repository-checks-on-a-windows-worker) on the hub. Set `workflow` to `.hydra/ci.yml` in its private repository entry instead of `lanes`. A job can still [run a lane in the guest](#run-a-lane-in-the-guest). Set `on: [pull_request, push]`. A repository workflow without `on` is rejected. Use only private repositories whose writers may run trusted workflows and access registered volumes. Enable the hook only when both main and incoming branches contain the workflow. Existing lane repositories stay unchanged.

By default a new push to `main` cancels an in-progress `main` run, just like a new commit on a pull request. To finish an active `main` run instead and coalesce any pushes that land in the meantime into one follow-up run (with an optional post-finish gap), set `on.push`:

```yaml
on:
  pull_request:
  push:
    cancel-in-progress: false
    cooldown: 5m
```

Pull requests still cancel in-progress runs. Intermediate commits folded into a follow-up `main` run do not receive a commit status. Manually cancelling a `main` run in the dashboard skips the cooldown so a waiting push can start right away.

For source access, allow the numeric repository ID in the hub device’s `repositoryIds` and add a worker `repositories` entry with `id`, `repo`, and absolute paths for `git`, `gh` and the private mirror directory `root`. Start the steps with `- uses: actions/checkout@v4` (also v5 or v6). This exports the verified PR merge or push tree without credentials, Git metadata, submodule contents or LFS downloads. Dependencies carry status only.

For hosted capacity install the supplied `.github/workflows/hydra.yml` on the private repository’s main branch and configure `hosted` in the hub with `repo`, numeric `id`, `gh` and optional `concurrency` (default 2). The hub identity needs Actions write and contents read. Eligible Linux x64 workflow jobs can overflow to that repository, including workflows submitted in the dashboard, so use a trusted private destination. Pin `HYDRA_DEVICE: github` to test it. The executor handles at most 2 CPUs, 5 GiB of RAM and 1 GiB of temporary disk, without services, GPU or named volumes. It uses the same offline image. Outputs and logs are visible to that repository. GitHub bills runner usage. The hub follows the exact run and links its logs. It never resends an ambiguous dispatch or silently replays a started job.

### Run a lane in the guest

Some checks need Docker, a browser or a network of their own, which an offline container cannot give them. If the worker has a [guest](README.md#private-repository-checks-on-a-windows-worker) for the repository, a job can name one of its lanes.

```yaml
jobs:
  unit:
    runs-on: [self-hosted, hydra]
    steps:
      - uses: actions/checkout@v4
      - run: npm test
  integration:
    if: github.event_name == 'push'
    lane: integration
    timeout-minutes: 20
    env: {HYDRA_CPU: 8, HYDRA_RAM: 12}
```

Hydra unpacks the verified revision in the guest and runs `bash tools/ci/run.sh integration` as the account for that event. Schedules use the `push` account. The script receives `HYDRA_SHA`, `HYDRA_EVENT_NAME`, `HYDRA_CPU` and `HYDRA_RAM`. Of the other job fields only `name`, `needs`, `if`, `timeout-minutes`, `sources` and `env` apply, and `env` accepts `HYDRA_CPU`, `HYDRA_RAM` and `HYDRA_DEVICE`.

A lane can also name up to four other repositories that it needs. Each is unpacked in a directory of the checkout, at a commit of its main branch that the workflow pins. `revision: submodule` takes the commit of the checkout’s submodule in that directory.

```yaml
  integration:
    if: github.event_name == 'push'
    lane: integration
    sources:
      product: {repository: example/product, revision: 1f0c7a4b9d2e3f5a6b7c8d9e0f1a2b3c4d5e6f70}
```

The operator allows this per repository, with `"sources": ["example/product"]` in the worker’s `repositories` entry of the repository that asks. The other repository needs an entry on that worker too. Pull requests need `pullRequestSources`, a list of its own, since their code then reads those repositories before review.

A device runs one of these lanes at a time, whichever repository it is from, since they share the guest’s ports and Docker. Other jobs run beside it as long as the device has room, so state what the lane really uses. Hydra counts this budget but does not enforce it. Containers that the script starts belong to the script, which must remove them.

### Linux toolchains

A signed push or pull request checkout on Linux receives `HYDRA_EVENT_NAME` and
`HYDRA_STARTED_AT` (UTC time when the hub received the signed webhook).
The time includes validation, queueing and staging. A workflow can use this
value to enforce its end-to-end budget.

A pull request checkout also receives `HYDRA_CHANGED_FILES`, the files the pull request changes on its base, one per line. A renamed file is listed under both names. The variable is missing when the list is longer than 8 KiB, so a check that depends on it must fail without it.

#### Declare the image in the workflow

Name a Dockerfile and the files it needs at the top level of the workflow.

```yaml
name: Checks
on: [pull_request, push]
image:
  dockerfile: .hydra/Dockerfile
  inputs: [package.json, package-lock.json]
jobs:
  test:
    runs-on: [self-hosted, hydra]
    steps:
      - uses: actions/checkout@v4
      - run: npm test
```

- **When it applies.** Linux jobs with a checkout and `runs-on: [self-hosted, hydra]` use this image. Other jobs keep the standard runtime.
- **What the build sees.** The build context holds only the Dockerfile and the `inputs`, taken from the verified revision. List 1 to 32 files or directories by their path in the repository. The Dockerfile must not copy anything else.
- **When it builds.** A worker reuses the image until the Dockerfile or an input changes. It builds one image at a time, for at most 30 minutes, and keeps the newest four for main and four for pull requests per repository. Cancelling the job stops its build. Build time counts towards the job’s time limit.
- **Who may build.** Builds have network access and run code from the revision. An operator allows them per repository in the worker’s `repositories` entry with `"builds": ["push", "pull_request"]`. `push` also covers scheduled and manual runs, which use main. Jobs that need the image only go to devices that allow it.
- **Pull requests.** A build runs outside the job sandbox: its `RUN` steps can reach whatever the worker’s network can, including the hub and the private network. Allow `pull_request` only where you trust everyone who can open one. Pull requests and main never share a finished image, but they share the Docker engine’s build cache.

The image must provide `/bin/sh` for user 1000. The same network, mount and process restrictions apply when the job runs. Never put credentials in the Dockerfile or its inputs.

#### Install an image yourself

Without `image` in the workflow, set `image` on that repository’s worker configuration
and use `runs-on: [self-hosted, hydra]` with checkout as the first step. Install
the image on each eligible worker before enabling the workflow. The worker
never pulls it. The image must provide `/bin/sh` for user 1000. The same network,
mount and process restrictions apply. Keep credentials out of the image.
Jobs eligible for hosted overflow keep the standard runtime.

### Secret files

For a private repository whose main writers may access the credential, grant
a specific workflow and job access in the worker's private `repositories`
entry. Use absolute paths to nonempty local files up to 64 KiB each. Restrict
access to the worker account. Restart the worker after changing grants.

```json
{"secretJobs":[{"workflow":".hydra/nightly.yml","job":"publish","network":true,"files":{"PUBLISH_KEY":"/private/keys/publish"}}]}
```

Request only the files the job needs. Names start with an uppercase letter
or underscore and contain uppercase letters, digits and underscores only.
For example, after a successful `test` job in the same workflow, run

```yaml
  publish:
    needs: test
    runs-on: [self-hosted, hydra]
    secrets: [PUBLISH_KEY]
    steps:
      - uses: actions/checkout@v4
      - run: node publish.mjs --key-file /run/secrets/PUBLISH_KEY
```

Only verified main pushes and schedules can use this feature. Each job
gets a fresh checkout, its commit in `HYDRA_SHA` and up to 16 files in
memory-backed storage. The worker image must include `/bin/sh` and
`base64 -d`. Outbound networking is disabled unless the grant explicitly
sets `network` to `true`. The grant applies to all code in this job.
Do not copy credentials into the checkout or pass their values as arguments.
The job reports exit status only. Docker logging and hosted overflow are
disabled. Matrices, named volumes, caches and services cannot share this job.

## Daily repository schedules

The hub can schedule a private repository on its own clock. In its
`data/repositories.json` entry, set `schedule` to `.hydra/nightly.yml`. A
schedule-only entry needs `id`, `repo` and access to the authenticated GitHub
CLI. No webhook is needed. To keep push or PR checks, leave their separate
`workflow` and webhook settings in place. Use an identity with repository
read and commit status write permissions, plus Actions read for the optional
main check.

```yaml
on:
  schedule:
    - cron: '47 5 * * *'
jobs:
  integration:
    runs-on: [self-hosted, hydra]
    steps:
      - uses: actions/checkout@v4
      - run: npm run test:integration
```

Use one daily time in UTC, with a numeric minute and hour and three stars.
The hub checks once a minute. At or after that time it records one run for
the current UTC date and pins every job to the same private main revision.
A restart can pick up today's missed run. It never replays previous dates
or starts another nightly while the last is active. GitHub receives a
separate **Hydra nightly** commit status including failed job names.

Set `"requireMain": true` in the hub entry, beside `workflow`, to require that
the push run of that exact main commit passed (its **Hydra CI** status).
The hub waits for an unfinished run and stops on failure. It checks again
before releasing each secret job whose dependencies have passed.

## Manual GitHub jobs

To select a private workflow from GitHub, subscribe the existing signed repository hook to `workflow_job`. Add a `reporter` command array for the hub’s Linux Docker engine (for example `["docker"]`), pull `ghcr.io/actions/actions-runner:2.339.1` on that engine and a `manual` mapping to that repository’s private configuration. Keep the existing automatic workflow or lanes. The hub’s GitHub identity needs permission to read runs and register single-use runners.

```json
{"manual":{"mobile":{"name":"Build mobile","workflow":".hydra/mobile.yml"}}}
```

In `.github/workflows/ci.yml`, use `workflow_dispatch` on main with this job. The name and key must match the mapping. Only trusted writers may dispatch or rerun it. Start a fresh run if main has moved. The hub checks the queued GitHub job and attempt, runs the mapped DAG at that exact commit and starts a disposable reporter to return the verdict. While the hub is offline the request waits. Cancelling the GitHub job also cancels outstanding work.

```yaml
jobs:
  mobile:
    name: Build mobile
    runs-on: ${{ format('hydra-manual-mobile-{0}-{1}', github.run_id, github.run_attempt) }}
    steps:
      - run: |
          test "$HYDRA_BINDING" = "$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT-$GITHUB_SHA"
          test "$HYDRA_RESULT" = success
```

Use `on: workflow_dispatch` in the mapped file. A first step of `uses: actions/checkout@v4` stages the verified source on a granted device. The reporter receives only the verdict. Build products in a disposable guest expire with that guest.

### Whole-PR overflow

A repository with a fixed set of equivalent GitHub checks may set
`prFallback` in its private hub entry to a filename such as `pr-fast.yml`.
For a verified PR targeting main, Hydra first tries all independent local
Linux checkout jobs against the live fleet. If the entire set cannot start,
Hydra dispatches the operator-selected workflow on main once. No local jobs
are offered in that case. Main pushes stay local. Every job needs
`runs-on: [self-hosted, hydra]`. This option is for plain CPU checks without
dependencies, services, named volumes or hardware targets.

The dispatch-only workflow must accept string inputs `nonce`, `pr`, `head`,
`base`, `merge` and `received_at`, use `run-name: Hydra ${{ inputs.nonce }}`,
and check out the exact merge revision. The hub verifies the run identity,
repository, main revision and conclusion. It needs Actions write permission.
Keep the hosted checks equivalent to the local checks before enabling this.
