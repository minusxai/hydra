# Integrations and services

An integration translates between Hydra and another system. A service is a running application. The same Rust executable contains the built-in adapters. No plugin installation or additional language runtime is required for the hub.

| Use case | Who chooses the work? | What Hydra does |
| --- | --- | --- |
| [Watch Actions](../README.md#github-options) | GitHub | Display history. Watching schedules nothing. |
| [Private repository CI](../SYNTAX.md#connect-a-trusted-repository) | Hydra | Validate the signed GitHub event, compile the configured workflow and place jobs. |
| [Self-hosted Actions runner](../README.md#github-options) | GitHub | Reserve one listener slot on your node (`--os linux`, `macos` or `windows`). GitHub sends it one matching Actions job. |
| [GitHub-hosted overflow](../SYNTAX.md#connect-a-trusted-repository) | Hydra | Dispatch an eligible job to a trusted private workflow when local placement fails. The adapter tracks the run and limits concurrency. Hosted minutes can cost money. |
| GitHub PR or GitLab MR lookup | Operator | Resolve a revision and optionally submit a local workflow once. |
| [Network identity](network.md) | Operator | Enroll and verify peers through Tailscale (default), NetBird or direct WireGuard (one provider per hub). |

## GitHub-assigned Actions runner boundaries

`setup runner OWNER/REPO [--os linux|macos|windows]` is GitHub-only (it does not change Hydra’s own workflow parser) and enables one single-use runner slot per worker. Run it from the worker directory containing `config-worker.json` (on packaged clients: `~/.hydra/client` with `./current/hydra`, or `$HOME\.hydra\client` with `.\current\hydra.exe` in PowerShell) after `gh auth login` as the worker’s OS user with **admin** access to the trusted private repository, keeping `gh` on the worker service’s `PATH`. Enrollment (`hydra setup join` / `client install`) still requires a Linux Docker engine, while at runtime only `--os linux` runs inside Docker. All runner modes have outbound internet access and are for trusted private repositories only:

- **Linux (`--os linux`, default):** Fresh non-root Linux Docker container (matching Docker’s arch) on any supported host (`macOS`, `Windows x64`, `Linux`), no host mounts or Docker socket (1 CPU, 2 GiB RAM, 1 GiB disk + image space; `runs-on: [self-hosted, hydra, linux]`).
- **macOS (`--os macos`):** Apple Silicon (`arm64`) host; complete `tart-setup`, merge `"tart"` into `config-worker.json` and restart the worker before enabling the runner. Fresh internet-accessible `arm64` macOS Tart clone per job; holds the device exclusively while active; Xcode is present only if provisioned in the base; no Docker needed at runtime (2 CPU, 4 GiB RAM, 4 GiB disk from hub `"guest"` budget when set, otherwise device budget; `runs-on: [self-hosted, hydra, macOS]`).
- **Windows (`--os windows`):** Native Windows x64 execution **as the worker’s signed-in user** from a freshly unpacked runner directory per job with Job Object process cleanup only — **not a sandbox** (no Docker needed at runtime). Use a dedicated non-admin Windows account for trusted jobs only (1 CPU, 2 GiB RAM, 4 GiB disk; `runs-on: [self-hosted, hydra, windows]`).

Migrate any existing workflow using unqualified `runs-on: [self-hosted, hydra]` to a platform-qualified label before mixing runner platforms on a repository, because `[self-hosted, hydra]` matches every Hydra runner OS.

When a runner stops, Hydra removes its registration only after confirming local teardown and matching the saved GitHub runner ID. If the worker loses the response during registration, GitHub may show an unused offline runner. Hydra cannot safely identify it by name alone. [GitHub automatically removes unused just-in-time runners](https://docs.github.com/en/actions/how-tos/manage-runners/self-hosted-runners/remove-runners).

## Try the same workflow with two providers

Sign in to the relevant CLI, `gh` or `glab`. Both providers share the same `hydra integrate` surface and enforce symmetrical same-project privacy and revision checks before any workflow is submitted:

- The target project must be **private** and its canonical path must match the requested path (stopping redirects before querying requests). GitHub uses `OWNER/REPO`; GitLab supports `GROUP/PROJECT` and nested subgroups such as `GROUP/SUBGROUP/PROJECT`.
- The request must be **open**, match the positive request number, and belong to the **same private project** on both head/source and base/target. Forks, cross-project requests and closed or merged requests are rejected.
- The head commit must be a validated 40-character lowercase hexadecimal SHA (and match `diff_refs.head_sha` when GitLab reports it).

Without `--run`, each command performs a read-only lookup, prints normalized JSON (`provider`, `repo`, `number`, `revision`) and exits without touching the hub.

```sh
hydra integrate github OWNER/REPO 12
hydra integrate gitlab GROUP/PROJECT 34
```

To run a trusted local workflow, save this as `check.yml` next to `config-worker.json` on an enrolled operator device (worker-only devices cannot submit workflows). The template must reference `{{HYDRA_CHANGE_SHA}}` on an active, non-comment line.

```yaml
jobs:
  verify:
    runs-on: ubuntu-latest
    steps:
      - run: echo {{HYDRA_CHANGE_SHA}}
```

Run `hydra integrate gitlab GROUP/PROJECT 34 --run check.yml` or `hydra integrate github OWNER/REPO 12 --run check.yml`. Hydra validates the local template and configuration first, verifies the hub identity against `config-worker.json`, substitutes the validated 40-character head SHA and submits the local YAML to `/api/workflow`, adding `workflow` to the JSON output.

The command runs once. It does not monitor changes, check out the source, execute remote YAML or publish a status. Normal placement rules apply, including configured hosted overflow. Use the [signed GitHub workflow](../SYNTAX.md#connect-a-trusted-repository) for automatic checkout and status reporting.

To test both providers, set `HYDRA_GITHUB_REPO`, `HYDRA_GITHUB_PR`, `HYDRA_GITLAB_PROJECT` and `HYDRA_GITLAB_MR` to disposable private test projects and open request numbers. Set `HYDRA_TEST_DOCKER` to an isolated Docker context with the standard worker image. The tests use the authenticated CLIs, launch a loopback hub and worker, and verify that the resolved revision appears in real job output. The projects are read-only during these tests.

```sh
cargo test --locked --manifest-path native/Cargo.toml --test changes -- --ignored --test-threads=1
```

### Test files from a private change

For an offline Docker check, give a worker a read-only directory of approved source archives. Use a separate directory for each project. Any workload allowed to mount it can see **all** its archives. Keep credentials and the Git working directory outside it.

1. Configure `"volumes": {"snapshots": "/absolute/path/to/snapshots"}` on the worker and restart it. Leave `snapshots` out of `writableVolumes`. The worker and the Docker engine must see the same absolute path. With a VM, check the resolved path on both sides.
2. Stage the archive on that worker. Choose one lookup and download below, using Bash, `jq` and the provider CLI. Use the actual directory in place of `/absolute/path/to/snapshots`.

```sh
set -euo pipefail
dest=/absolute/path/to/snapshots
tmp=$(mktemp "$dest/.download.XXXXXX")
trap 'rm -f "$tmp"' EXIT
sha=$(hydra integrate github OWNER/REPO 12 | jq -er .revision)
gh api "repos/OWNER/REPO/tarball/$sha" > "$tmp"
chmod 644 "$tmp"
mv "$tmp" "$dest/$sha.tar.gz"
```

For GitLab replace the two lines starting with `sha=` and `gh api` with the following. Encode each slash in the project path as `%2F` for the API call.

```sh
sha=$(hydra integrate gitlab GROUP/PROJECT 34 | jq -er .revision)
glab api "projects/GROUP%2FPROJECT/repository/archive.tar.gz?sha=$sha" > "$tmp"
```

3. From the enrolled operator device, use the same `--run` command with this local workflow. It opens the exact revision that Hydra resolved at submission. If the branch moved and that archive is missing, the job fails. Stage the new revision before retrying.

```yaml
jobs:
  verify:
    volumes: ["snapshots:/snapshots:ro"]
    steps:
      - run: |
          tar -xzf /snapshots/{{HYDRA_CHANGE_SHA}}.tar.gz --strip-components=1
          test -s README.md
          sha256sum README.md
```

Replace the file check with your project's offline tests. The operator supplies the archive. The job receives no provider token.

## Service lifetimes

| Lifetime | Who requests it | When it stops |
| --- | --- | --- |
| Persistent | An operator runs `hydra service start` on the volume’s node | The operator runs `hydra service stop` |
| On demand | A workflow declares a [service dependency](../SYNTAX.md#connect-a-service) | The last job using that instance releases it |

For example, choose a persistent PostgreSQL database to keep data between sessions, or declare a test database in a workflow for isolated checks. With `reuse: true`, concurrent jobs in the same workflow can share matching dependencies. A later job must tolerate getting a new instance.

## Run a persistent service

In the dashboard, open **Volumes**, create a volume and wait for it to be ready. Copy its UUID from the volume row. On the node that owns the volume, use the same Linux Docker engine as the worker and run the commands below from the checkout with `hydra` on PATH. Each service needs a unique name on that engine. CPU and RAM come from the node's available budget. The volume reserves only disk.

| Example | Build or request | Service budget |
| --- | --- | --- |
| T3 | `apps/dev/start.sh VOLUME_UUID` builds the image and requests T3 | 3 cores, 4 GiB |
| Pi | `docker build -t hydra-pi:local -f apps/dev/Pi.Dockerfile apps/dev` | 2 cores, 2 GiB |
| PostgreSQL | `docker build -t hydra-postgres:local -f apps/dev/Postgres.Dockerfile apps/dev` | 1 core, 1 GiB |

After building Pi, substitute the volume ID for `VOLUME_UUID`.

```sh
hydra service start apps/dev/pi.yaml VOLUME_UUID
hydra service inspect apps/dev/pi.yaml VOLUME_UUID
```

The start command creates a stopped Docker container. The worker reports it to the hub and starts it only after the hub reserves CPU and RAM for that container. If it stays pending, check the node’s free capacity, volume status and worker connection. Once the dashboard shows the service as ready, check the application separately. For Pi, run `docker exec hydra-pi pi --version`.

To stop Pi or cancel a pending start, run `hydra service stop apps/dev/pi.yaml VOLUME_UUID`. Use `postgres.yaml` or `t3.yaml` for the other services.

- Docker supervises restarts. Repeating the start request for a pending or running service reuses the container. If it has exited or its definition changes, stop the old service before requesting it again.
- Stop removes the managed container and retains the work and home volumes. The hub releases capacity when the worker confirms removal. Stop attached services and finish jobs before deleting a volume.
- These are trusted programs with outbound networking and writable access to `/work`. T3 publishes only on loopback and reuses `hydra-dev-home`. The image keeps the pinned runtime outside that volume so upgrades preserve account data. See [pairing](../README.md#optional-persistent-t3-host). Pi runs in RPC mode with stdin open. Supply provider credentials privately.
- The PostgreSQL example listens on a container-local Unix socket with local trust. Check it with `docker exec hydra-postgres psql -U postgres -c 'select 1'`. Use [workflow services](../SYNTAX.md#connect-a-service) for a database that jobs must reach over the network.

## Pair a service

For a service that issues one-time tokens, configure a fixed command in the hub’s private `config-hub.json`. The hub runs it directly on the hub machine when an operator requests a token. Use an executable and arguments you trust. The command must exit successfully within 15 seconds and print a line like `Token: VALUE`. Keep the value private.

For [T3 with the private dashboard alias](../README.md#optional-persistent-t3-host), merge these fields into the existing configuration and restart the hub.

```json
{
  "pair": ["docker", "exec", "hydra-t3", "t3", "pair", "--ttl", "5m"],
  "pairDisplay": {"name": "T3", "port": 3030, "aliasHost": "hydra"}
}
```

If Docker runs inside WSL, prefix the command with the same WSL executable and arguments as the worker. Use your own alias hostname. Omit `port` and `aliasHost` if you have no private proxy. These fields only display a link and never start a listener.

Only `pair` enables the action. Without `pairDisplay`, the dashboard shows **Pair service** with no link. With a name, it shows **Pair T3** in this example. The service name and link are visible to dashboard viewers. Command arguments stay on the hub.
