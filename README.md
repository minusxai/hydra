# Hydra

[Homepage](https://minusxai.github.io/hydra/) · [Docs](https://minusxai.github.io/hydra/docs/index.html) · [Install](#install-hydra) · [Security](SECURITY.md) · [Contribute](CONTRIBUTING.md) · [Releases](https://github.com/minusxai/hydra/releases)

**Turn idle computers into GitHub Actions runners.** Run jobs from a trusted private repository on hardware you already own using zero GitHub-hosted minutes. Jobs default to a fresh Linux Docker container on any host, with optional macOS Tart VMs on Apple Silicon and native Windows x64 runners.

One Rust binary runs the hub and workers over a private network (Tailscale by default, with NetBird and direct WireGuard alternatives). You choose how much CPU, RAM and disk each computer can share. You can also use the same machines for direct jobs, persistent volumes and services.

| I want to… | Start here |
| --- | --- |
| Run a GitHub Actions job on my own machine | [Run your first GitHub Actions job](#run-your-first-github-actions-job) |
| Run a Hydra shell job and keep its output | [Start a hub](#start-on-one-computer) · [Join a hub](INSTALL.md) |
| Split a Hydra workflow across devices | [Workflow examples](SYNTAX.md) |
| Connect GitHub or GitLab, or run T3, Pi or PostgreSQL | [Integrations and services](docs/integrations.md) |
| Understand scheduling, recovery and the four resources | [Architecture](docs/architecture.md) · [Interactive Rust types and state machine](https://minusxai.github.io/hydra/state-model.html) |
| Contribute or audit the decision rules | [Development](#development) · [Test matrix](docs/verification.md) · [Proofs](#verifying-scheduler-changes) · [MIT license](LICENSE) |

Hydra is for **trusted machines and trusted workloads**. An operator can run commands, read logs and delete data. Keep the dashboard private. Start with [Tailscale, NetBird or direct WireGuard](docs/network.md) (one provider per hub).

Open **Setup** on the dashboard for connection status and copyable commands. An agent can follow [the installation guide](AGENTS.md). The live service needs no public domain, inbound internet port or subscription.

The overview shows free and total CPU, RAM, GPU memory and disk side by side. A **+** marks extra CPU available to borrow. Sort by a resource, select a cell for its breakdown or open a workflow to see its jobs. Open **Caches** to inspect hits, adjust each worker’s storage budget or remove idle entries.

## Install Hydra

**macOS or Linux** (Apple Silicon, Intel, x64 or ARM64)

```sh
curl -fsSL https://minusxai.github.io/hydra/install.sh | sh && export PATH="$HOME/.hydra/bin:$PATH"
```

**Windows x64** (PowerShell)

```powershell
Invoke-RestMethod https://minusxai.github.io/hydra/install.ps1 | Invoke-Expression
```

Run `hydra --version` to check for `hydra 0.4.1`. The [shell](docs/install.sh) and [PowerShell](docs/install.ps1) installers check a pinned SHA-256 digest of the release manifest, then verify each archive and put the CLI in `~/.hydra/bin` for your user. No compiler or admin access is needed. In each new terminal, run `export PATH="$HOME/.hydra/bin:$PATH"` or, in PowerShell, `$env:Path = "$HOME\.hydra\bin;$env:Path"`. You can also add that directory to your user PATH once. Direct WireGuard support is not in `v0.4.1` and requires a [source build from `main`](docs/network.md#direct-wireguard).

Upgrading? Follow the [upgrade order](MIGRATION.md#upgrade-order) and stop running Hydra processes before reinstalling.

Prefer a manual install? [Download the archive and checksums](https://github.com/minusxai/hydra/releases/tag/v0.4.1) and follow the [verification instructions](INSTALL.md#verify-a-manual-download). GitHub Actions signs the build provenance with Sigstore. The binaries lack Apple Developer ID and Windows Authenticode signatures. On macOS and Windows, the installers also stage the Linux relay beside the CLI for Docker jobs. On a Mac the installer uses the active Linux Docker engine’s architecture, falling back to the Mac’s own CPU. Windows assumes an x64 engine. For other configurations see [manual relay setup](INSTALL.md#linux-relay-and-windows-handling). [Joining an existing hub](INSTALL.md) and starting background services are separate steps.

## Run your first GitHub Actions job

[Choose your host and workflow OS](https://minusxai.github.io/hydra/docs/runner.html) to get the matching commands and YAML.

Use a **private GitHub repository you administer**. Only run code you trust, including code from pull requests. Every GitHub-assigned runner needs outbound internet access.

[Install Hydra](#install-hydra), the GitHub CLI (`gh`) and a Linux Docker engine. Sign in to Tailscale (default), or [enroll with NetBird or direct WireGuard](docs/network.md) (one provider per hub; direct WireGuard requires a source build from `main`). On macOS with the Tailscale app, put `tailscale` on `PATH` or pass `--cli /Applications/Tailscale.app/Contents/MacOS/Tailscale` to both `hydra setup hub` and `hydra setup join`. On Windows x64, use Docker Desktop in Linux container mode or [Docker in the default WSL distribution](INSTALL.md#linux-relay-and-windows-handling). A standalone hub does not need Docker. Both `hydra setup join` and `hydra client install` require a Linux Docker engine.

**One runner slot per worker, across three GitHub runner platforms.** By default (`--os linux`), any supported host (macOS, Windows x64 or Linux) runs each job in a fresh Linux Docker container matching the Docker engine’s architecture. On Apple Silicon macOS (`arm64`) with a [configured Tart base](INSTALL.md#optional-runtimes), `--os macos` runs each job in a fresh, internet-accessible `arm64` macOS Tart clone (Xcode is available only if provisioned in the base; holds the device exclusively while active). On Windows x64, `--os windows` runs natively **as the worker’s signed-in Windows user** from a freshly unpacked runner directory with Windows Job Object process cleanup only (**not a sandbox** — jobs share that user’s files and credentials; use a dedicated non-admin Windows account for trusted jobs only). At runtime, only `--os linux` uses Docker; `--os macos` and `--os windows` run outside Docker and keep working even if Docker is stopped after enrollment. These options apply to GitHub-assigned runners only and do not change Hydra’s own workflow parser. For offline macOS builds scheduled by Hydra itself, see [Tart guests](SYNTAX.md).

### Start a runner

In the terminal where you installed Hydra, start the hub. Leave it running and note the address printed by setup.

```sh
mkdir -p -m 700 ~/hydra-local
cd ~/hydra-local
hydra setup hub
hydra hub
```

In PowerShell, replace `mkdir -p -m 700 ~/hydra-local` with `New-Item -ItemType Directory -Force -Path "$HOME/hydra-local" | Out-Null`.

In a second terminal, [put Hydra on PATH](#install-hydra). Replace `HUB_IP` with that address and `OWNER/REPO` with your private repository. Run `gh auth login` as the worker’s OS user with **admin** access to that repository, and keep `gh` on the worker service’s `PATH` (not only in an interactive shell). Skip login if that user is already signed in to GitHub.com. On a [packaged client](INSTALL.md#optional-runtimes), run `setup runner` from `~/.hydra/client` with `./current/hydra` (or `$HOME\.hydra\client` with `.\current\hydra.exe` in PowerShell).

```sh
cd ~/hydra-local
gh auth login
hydra setup join HUB_IP
hydra setup runner OWNER/REPO
hydra worker
```

`hydra setup runner OWNER/REPO [--os linux|macos|windows]` defaults to `--os linux`. The default hub device budget (`2 CPU, 2 GiB RAM, 4 GiB disk`) fits `--os linux` and `--os windows`.

- **macOS (`--os macos`, Apple Silicon only):** Complete `hydra setup join HUB_IP` (or `client install`) first so `config-worker.json` exists. Run `hydra tart-setup` (or `~/.hydra/client/current/hydra tart-setup` on a packaged client), merge the printed `"tart"` block into `config-worker.json` (and restart the worker if already running), then update the device in the hub’s `config-hub.json` and restart `hydra hub`: either add `"guest": {"cpu": 2, "ram": 4}` (or larger, keeping device `cpu >= 1`, `ram >= 1`, `disk >= 4` — recommended so Docker’s RAM limit can stay below 4 GiB) or, if `"guest"` is unset, raise `ram` from `2` to at least `4` (keeping `cpu >= 2`, `disk >= 4`, and within Docker’s RAM for packaged installs). When `"guest"` is set, the hub checks `guest.cpu`/`guest.ram` instead of main `cpu`/`ram`. Then run from the worker directory:

```sh
# Apple Silicon Mac with "tart" merged into config-worker.json (2 CPU, 4 GiB RAM, 4 GiB disk)
hydra setup runner OWNER/REPO --os macos
```

- **Windows (`--os windows`, Windows x64 only):** Use a dedicated non-admin Windows account (signed in interactively for the packaged login task) with `gh` authenticated and on the service `PATH`, then run from the worker directory:

```sh
# Windows x64 native as the worker's user — not a sandbox (1 CPU, 2 GiB RAM, 4 GiB disk)
hydra setup runner OWNER/REPO --os windows
```

Wait for **Idle** under **Settings → Actions → Runners** in GitHub. The worker needs outbound HTTPS to GitHub (and container registries for Linux). Keep port 8787 private. You don’t need a public webhook.

### Test it

Save this as `.github/workflows/hello.yml` on your private repository’s default branch.

```yaml
name: Hello Hydra
on: workflow_dispatch
permissions: {}
jobs:
  hello:
    runs-on: [self-hosted, hydra, linux]
    steps:
      - run: uname -sm
```

For macOS or Windows runners, **replace** the `hello` job above (do not keep the Linux job unless a Linux runner is also online, or it will stay queued):

```yaml
# Apple Silicon macOS runner
jobs:
  hello:
    runs-on: [self-hosted, hydra, macOS]
    steps:
      - run: sw_vers && uname -m
```

```yaml
# Windows x64 runner
jobs:
  hello:
    runs-on: [self-hosted, hydra, windows]
    steps:
      - shell: cmd
        run: ver
```

The Windows example uses `cmd` because Windows PowerShell can block workflow scripts under its default execution policy. For PowerShell steps, use a shell and script policy approved for the worker account. Hydra leaves that policy unchanged.

Choose **Actions → Hello Hydra → Run workflow**. Open the job and check the runner name under **Set up job**. After the job finishes, Hydra removes and replaces the runner.

**Migrate old labels before mixing platforms.** Every Hydra runner registers `self-hosted`, `hydra` and its OS label (`linux`, `macOS` or `windows`). An unqualified `runs-on: [self-hosted, hydra]` matches **all** Hydra runners regardless of OS. Update existing workflows to `[self-hosted, hydra, linux]` (or `macOS` / `windows`) before enabling a second runner platform on the same repository.

For an existing workflow, change only the jobs you want to run locally. Each worker offers one runner slot. To stop new enrollments, run `hydra setup runner off` from the worker directory. Let active work finish and check for leftover offline registrations in GitHub.

| Platform | Command | Host and safety | Waiting reservation | GitHub `runs-on` |
| --- | --- | --- | --- | --- |
| Linux (default) | `hydra setup runner OWNER/REPO` (`--os linux`) | Any supported host (`macOS`, `Windows x64`, `Linux`) with Linux Docker. Fresh non-root Linux container matching Docker’s arch; no host mounts or Docker socket; outbound internet. | 1 CPU, 2 GiB RAM, 1 GiB disk (+ space for Docker images) | `[self-hosted, hydra, linux]` |
| macOS | `hydra setup runner OWNER/REPO --os macos` | Apple Silicon (`arm64`) with a configured Tart base. Fresh internet-accessible `arm64` macOS Tart clone per job (holds device exclusively; no Docker needed at runtime; Xcode only if provisioned in the base). | 2 CPU, 4 GiB RAM, 4 GiB disk (`guest` if set, otherwise device budget) | `[self-hosted, hydra, macOS]` |
| Windows | `hydra setup runner OWNER/REPO --os windows` | Windows x64. Runs natively as the worker’s signed-in user from a freshly unpacked directory with Job Object process cleanup only (**not a sandbox**; no Docker needed at runtime). Use a dedicated non-admin account for trusted jobs only. | 1 CPU, 2 GiB RAM, 4 GiB disk | `[self-hosted, hydra, windows]` |

| What to expect | How it works |
| --- | --- |
| Compatibility | Linux jobs use the Docker engine’s architecture; macOS clones use Apple Silicon; Windows runs natively on x64. Install the tools your job needs (Xcode is present on macOS only if provisioned in the Tart base). |
| Queue | GitHub assigns jobs matching all requested labels. If all matching runners are busy, jobs wait. [Hosted overflow](docs/integrations.md) applies separately to work scheduled by Hydra. |
| Costs | Hydra is MIT licensed. You supply the hardware and power. GitHub may charge for [storage and hosted jobs](https://docs.github.com/en/billing/concepts/product-billing/github-actions). |

## Add a device or run a workflow

For a running hub use [the packaged client](INSTALL.md). The same Rust executable installs and runs the worker. The hub serves the dashboard and downloads over the private network. Neither service needs Node.js on the host. Jobs and third-party tools can have their own runtime requirements.

Open **Workflows** to run a [sample workflow](SYNTAX.md). Hydra expands matrices and schedules each ready job independently. Linux jobs use Docker. Apple Silicon workers can offer disposable macOS guests and native model services. For jobs using [workflow caches](SYNTAX.md#reuse-files-across-linux-jobs), eligible workers with matching files take priority. The scheduler also considers free CPU and measured performance. Optional GitHub overflow uses a dispatch-only executor after local placement.

Dashboard submissions are manual. For automatic runs, a trusted private repository can opt into a signed webhook and a single `.hydra/` workflow. A [daily scheduled workflow](SYNTAX.md#daily-repository-schedules) can run alongside it or without a webhook. Other GitHub workflows keep their own triggers. Never put secrets in YAML, including commands and service environment variables.

## Start on one computer

These steps use Tailscale (the default). For NetBird or direct WireGuard follow [private network enrollment](docs/network.md). Install Tailscale with its CLI on `PATH` (on macOS with the Tailscale app, add it to `PATH` or pass `--cli /Applications/Tailscale.app/Contents/MacOS/Tailscale` to both `hydra setup hub` and `hydra setup join`) and sign in. A device that runs a worker needs a Linux Docker engine for enrollment and Linux jobs. [Install the CLI](#install-hydra) and choose a private working directory for service files. The optional GitHub integrations and Tart installer use the GitHub CLI.

To serve downloads to other machines, [verify and extract the client bundle](INSTALL.md#verify-a-manual-download) and copy its `bin/` tree into the hub working directory. For a source build see [Build for a mixed fleet](#build-for-a-mixed-fleet).

1. Run `hydra setup hub`. Review the initial limits in `config-hub.json`, then run `hydra hub` in the foreground.
2. To contribute this computer, open a second terminal in the same directory and run `hydra setup join HUB_IP` using the Tailscale IPv4 address printed at setup. Run `hydra worker`. Setup pulls the default job image if missing. On Windows, the fallback uses Docker in the default WSL distribution.
3. Open the printed dashboard URL. Select **Volumes → + Volume**, choose the worker, enter a name and disk budget, and select **Create volume**. Once ready, choose **Run job** on the volume row and run `echo hello > greeting`. Run `cat greeting` on the same volume in a second job. The second container reads the file left by the first.
4. To add a device, run `hydra setup allow DEVICE_IP` on the hub after verifying the owner and address. Review its budget and restart the hub. Follow [the installer guide](INSTALL.md) on the other device. For a manual worker use `hydra setup join HUB_IP` and `hydra worker` there instead. If a firewall blocks access, allow only the enrolled Tailscale addresses to reach TCP 8787 on the Tailscale interface.

The hub listens on its Tailscale IPv4 address. The default setup pins untagged peers owned by the same account. Treat these peers as operators who can execute commands, read logs and delete volumes. For the separate worker-only roles see [device enrollment](INSTALL.md). Keep secrets out of commands and logs. Do not publish the hub port. A private Tailscale Serve alias is optional (Tailscale only).

### Build for a mixed fleet

To build locally, install Git, stable Rust and a C compiler for bundled SQLite (Xcode Command Line Tools on macOS, Visual Studio C++ Build Tools on Windows or `cc` on Linux). From a checkout, `cargo install --locked --path native` installs the CLI. To stage local downloads from Bash, run `scripts/build-native.sh` followed by `scripts/pack-client.sh`.

Build each required target before running `scripts/pack-client.sh`. It copies available release builds to `bin/TARGET/hydra` (`hydra.exe` on Windows). Use a fresh `CARGO_TARGET_DIR` and a clean staging directory for each rollout so stale executables from earlier builds cannot be packed or served. For Windows, use MSVC on Windows or MinGW when building from macOS or Linux. Use the same release for hub, workers and Linux relays.

| Download target | Rust target |
| --- | --- |
| `darwin-arm64` | `aarch64-apple-darwin` |
| `darwin-x64` | `x86_64-apple-darwin` |
| `win32-x64` | `x86_64-pc-windows-msvc` or `x86_64-pc-windows-gnu` |
| `linux-arm64` | `aarch64-unknown-linux-gnu` |
| `linux-x64` | `x86_64-unknown-linux-gnu` |

For example, on Apple Silicon with all five Rust targets, GNU MinGW or LLVM-MinGW, Zig and cargo-zigbuild installed, run

```sh
stage=$(mktemp -d)
CARGO_TARGET_DIR="$stage/target" scripts/build-native.sh \
  aarch64-apple-darwin \
  x86_64-apple-darwin \
  x86_64-pc-windows-gnu \
  aarch64-unknown-linux-gnu \
  x86_64-unknown-linux-gnu
CARGO_TARGET_DIR="$stage/target" scripts/pack-client.sh "$stage/bin"
```

The client installer on macOS and Windows also downloads the Linux build for the Docker engine's architecture. For a manual worker on these systems, place that Linux executable beside the worker executable as `hydra-relay-linux` (no extension) to use native services from containers. Linux workers reuse their own executable. This private service bridge is separate from the optional GitHub webhook relay.

## What the numbers mean

Host readings use OS CPU counters and free RAM. Device budgets are operator-selected limits for Hydra, potentially smaller than the host or Linux VM. The scheduler uses these budgets for admission and can use CPU pressure for ranking. CPU assigned to jobs counts at the effective limit. Disk reservations count toward the device budget without enforcing a filesystem quota.

| Resource | What it reserves | When the reservation ends |
| --- | --- | --- |
| Volume | Disk on one node | After the worker confirms deletion |
| Shell job | By default, one CPU core and 1 GiB of RAM, plus 1 GiB of disk budget if no volume is mounted | When the job finishes |
| [Persistent service](docs/integrations.md#run-a-persistent-service) | Its own CPU and RAM on the volume's node | After an operator stops it and the worker confirms removal |
| [On-demand service](SYNTAX.md#connect-a-service) | Resources for a workflow dependency | After its last consumer releases it and it stops |

A shell job uses a temporary memory-backed directory unless you select a volume. A volume keeps files in `/work` across jobs. Only one shell job can run on that volume at a time. A persistent service can share those files. Hydra can lend idle service CPU to jobs and throttle them as demand returns. Service RAM stays reserved.

The default node has 2 GiB of RAM and 4 GiB of disk budget. An idle Linux Actions runner reserves both GiB of RAM. Before trying a local job, use `hydra setup runner off` in the worker directory and wait for the slot to stop, or use another node with free capacity.

From an enrolled operator device, send `POST /api/volumes` with `{"name":"build","device":"DEVICE_ID","disk":1}`. Use a real device ID and include the `X-Hydra: 1` header on each request. Wait for the returned volume ID to show `ready` in `GET /api/resources`, then send `POST /api/jobs` with `{"volume":"VOLUME_UUID","command":"echo hello > greeting","cpu":1,"ram":1}`, substituting that ID.

Only run trusted commands. Regular jobs run as a non-root Linux user with no network, no host mounts and a read-only root filesystem. The default Docker image provides Node 22 and a shell inside the container. A dropped connection preserves the assignment until the same worker reconnects. Avoiding automatic replays prevents duplicate side effects. A workflow job ends as failed when it passes its [time limit](SYNTAX.md#time-limits), even if its worker never returns.

## GitHub options

On the worker, sign in with `gh auth login` as the worker’s OS user and keep `gh` on the worker service’s `PATH`. Run the commands below from the worker directory containing `config-worker.json` (for a packaged client, `~/.hydra/client` with `./current/hydra` or `$HOME\.hydra\client` with `.\current\hydra.exe` in PowerShell). Each option is independent except that webhook refresh requires watch.

- **History.** Run `hydra setup watch OWNER/REPO` on one worker and restart it. This reads recent Actions metadata once per minute. Placement is inferred from workflow evidence and may be unknown. It never changes CI.
- **Fast job dispatch.** Follow [the first runner walkthrough](#run-your-first-github-actions-job) for the full setup. For one private repository with trusted workflow authors, run `hydra setup runner OWNER/REPO [--os linux|macos|windows]` from the worker directory where the signed-in `gh` account administers that repository (one slot per worker; `hydra setup join` / `client install` still require a Linux Docker engine, though only `--os linux` uses Docker at runtime). Default `--os linux` uses a fresh Linux Docker container on any supported host (1 CPU, 2 GiB RAM, 1 GiB disk budget, plus host disk for the runner image; no host mounts or Docker socket). `--os macos` requires Apple Silicon (`arm64`) with `"tart"` merged into `config-worker.json` before setup (run `tart-setup` first, and on the hub set `"guest":{"cpu":2,"ram":4}` or raise device `ram` to at least 4 GiB when `guest` is unset) and runs a fresh internet-accessible `arm64` macOS clone (2 CPU, 4 GiB RAM, 4 GiB disk budget; holds the device exclusively; Xcode only if provisioned in the base). `--os windows` requires Windows x64 and runs natively as the worker’s signed-in user in a freshly unpacked directory with Job Object process cleanup only (**not a sandbox**; use a dedicated non-admin Windows account for trusted jobs only; 1 CPU, 2 GiB RAM, 4 GiB disk budget). Wait for the runner to listen and target `runs-on: [self-hosted, hydra, linux]`, `macOS` or `windows` in GitHub workflows (migrate old unqualified `[self-hosted, hydra]` labels before mixing platforms because they match all Hydra runners; this is GitHub-only and does not change Hydra’s workflow parser). GitHub assigns jobs over the runner’s outbound connection. Each runner takes one job, then Hydra replaces it. **Runner uptime** includes time waiting for GitHub. An idle listener keeps its reservation and stays outside active job counts. Use the Actions run for test time and the CI verdict. GitHub controls the Actions queue. Runner startup, image or runner downloads and busy slots can still add delay. This does not reroute unrelated workflows or provide automatic hosted fallback. Disable new enrollment with `hydra setup runner off` from the worker directory. Verify de-registration under Actions settings. Never attach untrusted code; all Actions runners have outbound network access.
- **Faster history updates.** Run `hydra setup webhook OWNER/REPO` alongside a watching worker. Follow the printed instructions to start Tailscale Funnel on a spare port. Only publish the loopback listener on port 9876. This needs Tailnet administrator consent, public certificate naming and repository hook permission. Confirm registration after verifying the Funnel hostname. A valid HMAC-signed workflow event triggers a metadata refresh. This listener uses the same local port as the [signed webhook relay](#receive-signed-webhooks). Run them on separate hosts if you need both. Ctrl+C removes the temporary webhook. Stop Funnel as well. If interrupted abruptly, remove the webhook from GitHub manually. Polling remains active.

Keep configuration, the SQLite database, worker state, logs and credentials outside version control. Back up Docker volumes separately. To stop, let jobs finish first. For unattended use, run the same commands from the service directory under the enrolled user’s OS service manager. Keep the same Docker context and CLI access. See the [upgrade notes](MIGRATION.md) before installing a new release.

## Development

The CLI, installer and services live in `native/src`. The hub embeds `apps/dashboard/index.html` at compile time. Rebuild and restart the hub to publish dashboard edits. From the repository root run

```sh
cargo test --locked --manifest-path scheduler/Cargo.toml
cargo test --locked --manifest-path native/Cargo.toml
scripts/test-dashboard.sh
```

The dashboard check uses a local fixture in a fresh Chrome or Chromium profile. Set `CHROME_BIN` if the browser is outside its usual locations. Some integration tests require explicit Docker fixtures. See their `#[ignore]` attributes for prerequisites. For changes to the decision kernel also [regenerate and verify the Lean proofs](#verifying-scheduler-changes).

### Running this repository on Hydra

Build the offline CI image on each eligible device from reviewed manifests with `docker build -f scripts/self-ci.Dockerfile -t hydra-self-ci:2 .`. Rebuild when Rust dependencies, Aeneas/Charon or Lean proof pins change. Set the source grant's `image` to the same tag, or [declare the image in the workflow](SYNTAX.md#declare-the-image-in-the-workflow), and set the signed repository webhook's `workflow` to `.hydra/ci.yml`. Pull requests and pushes to main then run all four offline lanes automatically: `scheduler` tests, `proofs` (full Charon extraction, Aeneas translation diff, `lake build` proof check, axiom audit and SHA-256 verification), `native` tests and binary build, and `dashboard` headless browser checks.

## Optional persistent T3 host

Choose a ready volume on the hub’s Linux Docker engine. T3 requests 3 cores and 4 GiB of RAM. Allow another core and 1 GiB on that node to run a default shell job alongside it. Use a dedicated distribution on Windows. An unrelated service that shuts down its own WSL distribution must never own the lifetime of the development host.

1. Run `apps/dev/start.sh VOLUME_UUID` in the Linux environment that owns the volume. The script builds the image and requests a persistent service. Once started, T3 binds to loopback only. T3 has outbound networking, a separate home volume and access to the same `/work` files as Hydra commands. Keep PR execution off this trusted volume.
2. Wait for the service to become ready in the dashboard. Add the [pairing command and display settings](docs/integrations.md#pair-a-service) to the hub configuration and restart the hub. The hub must be able to reach the same Docker engine as the service.
3. For a separate MagicDNS name run a dedicated userspace Tailscale node. On that node configure `hydra alias` with a private JSON file containing owner (the exact Tailscale login), hub (the origin without trailing slash), and names (the short and full DNS hostnames). Start `HYDRA_DEV_PORT=37070 hydra alias PATH_TO_CONFIG`. Use Tailscale Serve on this node to proxy private HTTP port 80 to 127.0.0.1:18787 and private HTTP port 3030 to 127.0.0.1:18788. Keep both inside the Tailnet. The proxy requires the Serve identity header. Avoid running untrusted software on the proxy host.
4. At the private dashboard select **Services → Pair T3**, copy the one-time token, open T3 Code and paste it. Sign in to the chosen provider inside T3 and open /work. This direct browser endpoint is distinct from the hosted web app, which requires HTTPS or T3 Connect.

## Pinned CI profiles

A machine with an existing CI VM can expose a trusted test entry point without giving the dashboard a host shell. The operator places an array of objects in the worker's data/profiles.json. Each object contains a display name, absolute `cwd` and `args`. Use the program path as the first argument for direct execution. If your scripts need an interpreter, set `adapterExecutable` to its absolute path in `config-worker.json`. In that case the first argument is the script path. Pin the tool and exact reviewed commit locally. Only use tools that print safe summaries. Do not put credentials in profile files.

Open the dashboard and choose a named profile. The hub claims the device's spare job budget exclusively until the tool finishes. Until then jobs wait and no volume can be created there. The CI environment enforces its own resource limits and host lease. Each launch uses the digest of the complete local definition. Changes invalidate older requests. Interrupted attempts require operator reconciliation. Profiles accept no remote arguments, cannot be cancelled from the dashboard and are never retried.

## Private repository checks

The hub runs checks for private repositories whose writers you trust. A signed webhook starts them on pull requests and pushes to main, and the result returns as a `Hydra CI` commit status. A repository uses either one [workflow file](SYNTAX.md#connect-a-trusted-repository) or the guest lanes below.

### Receive signed webhooks

1. In the private repository, add a webhook for pull requests and pushes with JSON content and a unique signing secret. Add workflow jobs only for [manual GitHub jobs](SYNTAX.md#manual-github-jobs).
2. Run `hydra relay CONFIG ROUTE_FILE` and use its random HTTPS path as the webhook address. It takes the private alias config and a file containing a slash plus 64 random lowercase hex characters.
3. Bind Funnel only to this listener on loopback port 9876. The certificate hostname is public. The random path limits noise and the signature authenticates the exact request body.
4. Add the repository to `data/repositories.json` on the hub, with the same secret and the webhook's numeric ID as `hookId`. Restart the hub, which reads this file only at start.

The hub answers 403 to a delivery with a bad signature or from an unknown repository, and 503 if it fails itself. With `hookId` set, it asks GitHub to send such failed deliveries again. Before running anything, Hydra checks the repository, the author, the sender and the latest push through GitHub. If one of these checks fails, the commit gets a `Hydra CI` error with the reason.

### Private repository checks on a Windows worker

The hub accepts signed push and pull request deliveries through its existing relay. In
`data/repositories.json`, configure an array of trusted private repositories. Each
entry has the numeric GitHub repository `id`, `repo` (owner/name), independent webhook
`secret`, numeric `hookId` for delivery recovery, `gh` executable, private
`dashboard` origin and `lanes` mapping lane names to arrays of changed-path regexes.
An optional `branch` restricts a pilot to that PR head branch and disables main pushes.
For lane repositories, an optional `pushPolicy` (`{"cancelInProgress":false,"cooldown":"5m"}`) lets an active main run finish, coalesces intermediate pushes and waits the optional cooldown (`s`, `m` or `h` up to `24h`) before starting the next main run.
On main, a lane runs when a file it covers changed since the last main commit whose
workflow succeeded. A failed or cancelled run leaves that commit in place, so its
changes are checked again. With no such commit on record every lane runs, as on the
first push after setup.
Copy reviewed lane patterns into operator configuration. A PR cannot change routing.
The hub identity needs repository read, collaborator permission lookup, commit status
write and webhook delivery access. Keep both configuration files private.

Allow each numeric ID in the hub device's `repositoryIds`. The worker's `repositories`
array binds that same `id` and `repo` to absolute `git`, `gh` and mirror `root` paths,
a WSL `distro`, separate `users` for `push` and `pull_request`, a `cache` directory
name under each home and a `lanes` array of allowed names. An optional
`capacityCommand` array holds the executable and arguments for a shared host lock.
See [the lock protocol](MIGRATION.md#worker-configuration).
Use a dedicated systemd guest without Windows mounts or interop. Give neither
account sudo, host credentials or access to other accounts' caches.

With `"sudo": true` in the entry, lanes that a workflow names may use the guest's sudo on pushes
and schedules, never on pull requests. Set it only if the `push` account has sudo in a guest that
holds nothing but this repository's checks.

Hydra verifies the revision on the host and streams its source to a temporary
guest directory. The sole entry point is `bash tools/ci/run.sh <lane>`.
One workflow occupies the machine with up to two simultaneous checks, unless its
[workflow file names the lanes](SYNTAX.md#run-a-lane-in-the-guest) and states their CPU and memory. This mode
assumes trusted writers. Jobs share the guest kernel and writable state within
a trust level. A lane may run for 30 minutes, or for the `timeout-minutes` of its workflow job. The log of a lane
stopped by this limit ends with a line that says so. No automatic hosted fallback runs. Check the private workflow
link in the GitHub commit status for logs and cancellation.

### Sharing the dashboard

The private alias defaults to owner access. To let every current and future Tailnet member run commands and manage volumes, set `dashboardTailnet` in the alias JSON to an object with `cli` and `socket` paths for the dedicated Tailscale node. The proxy refreshes membership every ten seconds. External shares and tagged devices do not qualify. Development host access and pairing remain owner-only.

## Scheduling

The Rust hub and worker link the same `scheduler` crate. The hub collects device reports, dependency readiness, grants and service plans. It reserves the winning plan before considering the next job. Jobs using a volume stay pinned to its node and hosted runners remain an overflow option only where already permitted.

- **Eligibility.** Check compatibility, execution architecture, free GPU memory, CPU, RAM and disk. Only job CPU can borrow idle CPU reserved by persistent services. A new heartbeat can reduce the borrower's CPU limit.
- **Containers unavailable.** If a device's Docker engine stops answering, its container jobs, volume operations and Linux Actions listener wait. The same happens if the default image `node:22.23.4-bookworm-slim` was removed. Pull it again on that device. Hydra keeps charging delivered container jobs until the worker can confirm their state. Other executors (including macOS and Windows Actions listeners) can use the remaining capacity. The device details show the problem and the worker looks again about every ten seconds.
- **Selection.** With no history for a workload, prefer matching caches, then the most free CPU, then the least used device. After observing a workload, estimate completion time from successful runtime, time to hand off work, current CPU pressure, cache warmth and infrastructure failures. Application test failures and cancellations do not penalize a device. No busy device is held in reserve for a future slot.
- **Exploration.** On roughly one in twenty decisions with history and alternatives, try a less sampled worker within 25% of the fastest estimate. The draw comes from the request identity. The bound applies to estimates, not actual completion times. Open a job's details for the decision and estimates.
- **History.** Each completed local assignment contributes at most one observation. The scheduler looks up the indexed summary for each candidate, with 25% weight on a new measurement. There is no time or profile count cutoff. Hosted runs, jobs pinned to a volume and Actions listeners do not train the estimates.

### History and measurements

Open **History** in Jobs or Workflows to search the full archive. The dashboard loads recent work separately. Open a job for its timeline, estimate, actual duration, phases and resource readings. Device history includes host memory, CPU, available disk, cache counters and GPU metrics when the driver exposes them.

SQLite stores compressed run details, placement events and blocks of up to 120 samples. Archival, learning and live state are committed together. Jobs, workflows and their events are kept forever. Older resource readings are deleted. Monitor disk space and use SQLite's online backup API or `VACUUM INTO` for consistent backups. Treat these backups as private. A pre-upgrade hub cannot read the compact checkpoint; restore the matching backup before downgrading.

The archive keeps the observations Hydra actually receives. Logs remain bounded to worker-provided excerpts. Missing samples stay unknown. Fast containers can finish between polls, with Docker still reporting execution time. Device GPU readings include other processes. Download time can overlap preflight. Queue time includes dependency waits. Older deleted records and previously unsampled resource metrics cannot be reconstructed.

### Verifying scheduler changes

The verified decision kernel lives in `scheduler/src/` (`lib.rs`, `distributed.rs`, `services.rs`, `worker.rs`, `github.rs`, `network.rs`, `persistence.rs`, `telemetry.rs`). The build uses Charon to extract all Rust decision functions and Aeneas to translate them into `scheduler/proofs/Scheduler.lean` with zero opaque externals. Lean then checks the theorems in `Safety.lean` and `Proofs/*.lean` against those definitions. Use the Aeneas revision pinned in `scheduler/proofs/lakefile.toml`, its matching Charon and Rust nightly, and elan with Lean 4.36.0.

The [axiom audit](scheduler/proofs/Audit.lean) checks the compiled declarations in the translation and every local proof module. It rejects missing imports, unfinished proofs and dependencies on axioms outside Lean’s standard `propext`, `Classical.choice` and `Quot.sound`. Import new proof modules in `Safety.lean`. Review the generated code when rewriting arithmetic or comparisons. For example, replacing explicit bounds with `RangeInclusive::contains` introduced an unproven external definition with the pinned extractor.

Run `./scheduler/build.sh --write` after changing the kernel to regenerate the translation, check all proofs and refresh `scheduler/verified.sha256`. Review the generated changes. Run `./scheduler/build.sh` to compare a fresh translation with the committed one, rebuild every proof module and verify the recorded hashes. GitHub Actions runs the Rust tests that compare the recorded hashes. With [Hydra CI configured](#running-this-repository-on-hydra), the `proofs` lane also runs the full extraction and Lean build on pull requests and pushes to main.

The worker reports a single-use Actions listener as idle only after observing readiness and a live listener process. A claim stays busy for that assignment. Unknown and cancelling listeners block exclusive reservations. Even idle listeners consume their CPU and memory budgets. Upgrade workers with the hub so they report this state.

Run `hydra evaluate` from the hub directory for a read-only evaluation of recorded choices and forecast errors. Forced placements cannot establish a scheduling benefit.

[Report history proofs](docs/architecture.md#what-lean-checks-across-reports) check how decisions compose. For example, an execution ticket can accept only one completion across any finite sequence of worker reports, even with duplicates and delayed messages.

The Lean proofs cover pure decision rules and invariants across scheduling, admission, ranking, smoothing, exploration, throttling, workflow DAG transitions, job time limits, distributed execution and service-lease isolation, cache scope isolation, eviction and pin safety, secret isolation, worker/container/accelerator lifecycles, GitHub webhook admission and provenance, Tailnet networking and access control, client installation/rollback, persistence/checkpointing/archival/learning, telemetry sanitization and causal evaluation. Side-effecting I/O wrappers, external CLIs, Docker/OS kernels and the compiler toolchain remain outside the verified kernel boundary.
