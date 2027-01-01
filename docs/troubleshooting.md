# Troubleshooting

Use this guide to diagnose queued GitHub Actions runners, host vs workflow OS mismatches, Docker and relay errors, credential failures, installation issues, VPN identity checks, resource limits and crash recovery.

Start with a quick baseline on the affected machine:

```sh
hydra --version
hydra client status            # managed client
docker info --format '{{.OSType}} {{.Architecture}} {{.NCPU}} {{.MemTotal}}'
```

On a packaged install, run `client` and `setup` commands with `~/.hydra/client/current/hydra` (macOS/Linux) or `& "$HOME/.hydra/client/current/hydra.exe"` (Windows PowerShell). Also check the device card and **Setup** panel in the hub dashboard for the exact error reported by the worker.

## GitHub Actions runners stay queued

GitHub assigns jobs only when an **Idle** runner matches **all** labels in `runs-on` under **Settings → Actions → Runners**.

- **Check exact `runs-on` labels.** Every Hydra runner registers `self-hosted`, `hydra` and its OS label (`linux`, `macOS` or `windows`—note the uppercase `OS` in `macOS`).
  - Linux runner (`--os linux`, default): `runs-on: [self-hosted, hydra, linux]`
  - Apple Silicon macOS runner (`--os macos`): `runs-on: [self-hosted, hydra, macOS]`
  - Windows x64 runner (`--os windows`): `runs-on: [self-hosted, hydra, windows]`
  - If you still have older workflows with unqualified `runs-on: [self-hosted, hydra]`, migrate them to include the OS label before adding a second runner OS on the same repository, or jobs can land on the wrong platform.
- **Verify you enabled the runner from the worker directory.** `hydra setup runner OWNER/REPO [--os ...]` writes `data/runner` relative to `config-worker.json`. On a packaged client, run it from `~/.hydra/client` (`./current/hydra setup runner ...`) or `$HOME\.hydra\client` (`.\current\hydra.exe setup runner ...`), not from an arbitrary folder. Each worker offers **one** runner slot; while busy, additional jobs queue in GitHub.
- **Confirm the hub budget covers the waiting reservation.** An idle listener reserves its budget until retired. Edit `config-hub.json` and **restart `hydra hub`** if the device budget is too small:
  - `--os linux`: at least `1` CPU, `2` GiB RAM, `1` GiB disk (plus host disk for `ghcr.io/actions/actions-runner:2.339.1`)
  - `--os macos`: at least `2` CPU, `4` GiB RAM, `4` GiB disk—checked against `"guest": {"cpu": 2, "ram": 4}` when `"guest"` is set (still keeping main device `cpu >= 1`, `ram >= 1`, `disk >= 4`), or against main device `cpu`/`ram`/`disk` when `"guest"` is unset
  - `--os windows`: at least `1` CPU, `2` GiB RAM, `4` GiB disk
- **Check capacity, exclusive work and outbound HTTPS.** Active shell jobs, persistent services, `pendingStops` or an exclusive macOS guest can block the listener slot. Before requesting a JIT token, the runner verifies outbound HTTPS to `https://broker.actions.githubusercontent.com/` (and macOS/Linux runners pull the pinned Actions runner or image). Check outbound HTTPS/DNS on the worker and inside Docker.
- **Don’t confuse `watch` with `runner`.** `hydra setup watch OWNER/REPO` polls Actions metadata every 60 seconds for display only and never registers a runner or accepts jobs.
- **Clean up stale offline registrations.** Hydra checks registration health and retires a listener that GitHub persistently reports offline while unclaimed, removing the registration after local teardown using its saved `hydra-<id>.registration` receipt. To stop new enrollments cleanly, run `hydra setup runner off` from the worker directory and let active work finish. If a crash lost a registration response before a receipt was saved, remove the unused offline runner in GitHub or let GitHub auto-expire unused just-in-time runners.

## Windows and macOS: host OS vs workflow OS

A worker’s **host OS** and a GitHub runner’s **workflow OS** (`--os`) are independent for Linux jobs and strictly coupled for macOS and Windows jobs.

| Host OS | Supported `--os` | Runtime | Key prerequisites and limits |
| --- | --- | --- | --- |
| Linux, macOS, Windows x64 | `--os linux` (default) | Fresh non-root Linux Docker container matching Docker’s arch | Linux Docker engine running; no host mounts or Docker socket |
| Apple Silicon macOS (`arm64`) | `--os macos` | Fresh internet-accessible `arm64` macOS Tart clone (exclusive) | `hydra tart-setup` completed, `"tart"` merged into `config-worker.json`, worker restarted, hub budget >= 2 CPU / 4 GiB RAM / 4 GiB disk |
| Windows x64 | `--os windows` | Native Windows process tree with Job Object cleanup (**not a sandbox**) | Dedicated non-admin Windows account; interactive desktop session for packaged login task |

- **Intel Macs cannot run `--os macos`.** `hydra setup runner OWNER/REPO --os macos` requires Apple Silicon (`arm64`) and Tart (`macOS runners require Apple Silicon and Tart`). Intel Macs can run `--os linux` via Docker.
- **Enrollment still requires Linux Docker.** Both `hydra setup join` and `hydra client install` require a working Linux Docker engine even if you intend to use `--os macos` or `--os windows`. At runtime, only `--os linux` uses Docker; `--os macos` and `--os windows` keep running if Docker stops, though `client status` and upgrades still check Docker.
- **Tart base missing, running or lacking Xcode.**
  - Run `hydra setup join HUB_IP` (or `client install`) first so `config-worker.json` exists, then run `hydra tart-setup`, merge the printed `"tart"` block into `config-worker.json` and restart the worker before running `hydra setup runner OWNER/REPO --os macos`.
  - If setup reports `Configured Tart macOS base is unavailable or not stopped`, make sure the base VM is stopped, Tart is `>= 2.0.0`, and `binary`, `home` and `base` in `"tart"` are valid.
  - Xcode is available inside macOS clones only if provisioned with `hydra tart-setup --xcode --accept-license=ID` (see [Optional runtimes](../INSTALL.md#optional-runtimes)).
- **Windows PowerShell execution policy blocks workflow steps.** Hydra leaves Windows PowerShell script policy unchanged. Use `shell: cmd` (as in [the Windows smoke test](https://minusxai.github.io/hydra/docs/runner.html?os=windows#workflow)) or configure an approved execution policy for the dedicated worker account.
- **Windows packaged worker does not start when signed out.** The packaged Task Scheduler task (`\Hydra Client <UserSID>`) uses interactive logon. Keep the dedicated non-admin account signed in interactively with Docker/WSL and the VPN client available.
- **GitHub runner labels vs Hydra’s own workflows.** `--os linux|macos|windows` applies only to GitHub-assigned runners. In Hydra’s own workflow YAML ([SYNTAX.md](../SYNTAX.md#supported-subset)), use `ubuntu-latest` or `[self-hosted, hydra]` for offline Linux containers and `macos-latest` for offline Tart guests.

## Docker, enrollment and the Linux relay

- **`A Linux Docker engine is required` / Docker unreachable.**
  - Verify `docker info --format '{{.OSType}} {{.Architecture}}'` prints `linux` and `x86_64`/`amd64` or `aarch64`/`arm64`.
  - On Windows x64, switch Docker Desktop to Linux containers mode, or ensure `wsl --exec docker info` reaches a Linux engine in the default WSL distribution (Hydra automatically falls back to `wsl --exec docker` when native `docker` cannot reach a Linux engine).
- **`Use a named Docker context or a local socket`.** With the default Docker context, remote `DOCKER_HOST` endpoints such as `tcp://` or `ssh://` are rejected before any WSL fallback. Select a named context (for example `export DOCKER_CONTEXT=colima` on macOS) or a local `unix://` / `npipe://` socket. A named non-default `DOCKER_CONTEXT` takes precedence over `DOCKER_HOST`.
- **`Use the original Docker command and context`.** During an upgrade, `client install` checks that the active Docker command and arguments match `config-worker.json`. Keep the same Docker context, Docker mode and default WSL distribution across upgrades.
- **`Containers unavailable on this device` / `Docker or the Node 22 runtime image is unavailable`.**
  - If Docker stops or `node:22.23.4-bookworm-slim` is pruned, container jobs, volume operations and Linux Actions listeners pause while the worker rechecks about every 10 seconds. Start Docker and restore the image:
    ```sh
    docker pull node:22.23.4-bookworm-slim
    ```
  - If the Linux Actions runner image was pruned, pull `ghcr.io/actions/actions-runner:2.339.1` or re-run `hydra setup runner OWNER/REPO`.
  - If `client install` fails at `Docker could not run the isolated job image`, test the same isolated smoke container manually to inspect Docker’s stderr:
    ```sh
    docker run --rm --network=none --read-only --cap-drop=ALL --user 1000:1000 node:22.23.4-bookworm-slim /bin/true
    ```
- **Missing or mismatched Linux relay (`Provide linux-<arch> on the hub for Docker services`, `Unexpected Linux relay architecture`, `Missing Linux relay executable`).**
  - Linux workers reuse their own executable inside containers. macOS and Windows workers require `hydra-relay-linux` (no `.exe` extension) beside `hydra` / `hydra.exe`, built for the **Docker engine’s** Linux architecture (`linux-x64` or `linux-arm64`), which can differ from the host CPU.
  - For managed installs, stage the matching `bin/linux-<arch>/hydra` from the release client bundle beside `config-hub.json` on the hub ([Linux relay and Windows handling](../INSTALL.md#linux-relay-and-windows-handling)).
  - For manual macOS or Windows workers, copy the matching release `bin/linux-<arch>/hydra` beside `hydra` / `hydra.exe` as `hydra-relay-linux`.
  - Do not confuse `hydra-relay-linux` (the private container-to-native-service bridge) with `hydra relay CONFIG ROUTE` (the signed GitHub webhook listener).
- **Enrollment rejected (`HTTP 403`) or hub pin mismatch.**
  - On the hub, verify the peer and run `hydra setup allow DEVICE_IP` (Tailscale) or `hydra setup allow DEVICE_IP --key 'DEVICE_PUBLIC_KEY'` (NetBird or direct WireGuard), check its budget in `config-hub.json`, and **restart `hydra hub`**.
  - `This client is pinned to a different hub` means `~/.hydra/client/config-worker.json` already belongs to another hub URL or node ID; Hydra preserves it rather than overwriting it.

## Credentials and authentication

- **`A trusted private repository with admin access is required.` or `GitHub unavailable`.**
  - GitHub runners, watch and repository checks invoke `gh api --hostname github.com` as the **worker’s OS user**. Verify with `gh auth status` under that exact account and run `gh auth login` if needed.
  - The repository must be **private** and the signed-in account must have **admin** permission for `setup runner`.
- **`gh` works in a terminal but fails in the background worker.**
  - Login services (`LaunchAgent`, `systemd --user`, Windows Task Scheduler) start with a minimal `PATH`. On macOS, `hydra worker` appends `/opt/homebrew/bin` and `/usr/local/bin`; on Linux, Windows or custom macOS installs, ensure `gh` is on the service environment’s `PATH` and authenticated for the service user.
- **Hub API returns `HTTP 403`.**
  - Every `/api/*` request must include the `X-Hydra: 1` header and originate from an enrolled operator peer.
  - Peers configured with `workerOwner` / `workerOnly` or `inferenceOwner` / `inferenceOnly` can only `POST /api/report` and cannot access the dashboard, `/api/workflow`, `/api/volumes` or client downloads.
- **`hydra integrate github|gitlab` rejects a PR or MR.**
  - Both providers require an **open** request on a **private** project whose canonical path matches (no redirects) and whose source/head and target/base belong to the same project. Public repos, forks and closed/merged requests are rejected ([Integrations and services](integrations.md#try-the-same-workflow-with-two-providers)).
- **Secret file jobs rejected or failing.**
  - Never put credentials in YAML, commands or Dockerfiles. For trusted main pushes and schedules using `secrets:`, configure `secretJobs` in the worker’s `repositories` entry with absolute paths to nonempty local files (at most 64 KiB), restrict permissions to the worker user and restart the worker. The job image must provide `/bin/sh` and `base64 -d`, and secret jobs cannot use caches, services, matrices, named volumes or hosted overflow ([Secret files](../SYNTAX.md#secret-files)).

## Common install and upgrade problems

- **`hydra: command not found` after running the installer.** The public installers write to `~/.hydra/bin` (`%USERPROFILE%\.hydra\bin`). Add it to `PATH`:
  ```sh
  export PATH="$HOME/.hydra/bin:$PATH"
  ```
  In Windows PowerShell:
  ```powershell
  $env:Path = "$HOME\.hydra\bin;$env:Path"
  ```
- **`Hydra is in use or cannot be updated` on Windows.** Stop `hydra hub` and `hydra worker` before re-running `install.ps1`. For a packaged client, upgrade with `client install` while idle instead of overwriting `current\hydra.exe`.
- **Checksum mismatch during download.** Never skip verification. Re-download the matching `SHA256SUMS.txt` and archive for your OS/architecture and follow [Verify a manual download](../INSTALL.md#verify-a-manual-download) (or `scripts/verify-release.sh` for signed releases in [Releasing Hydra](release.md#verify-and-promote)).
- **`Wait for active jobs on this device to finish, then retry`.** Drain active jobs and stop persistent services (and run `hydra setup runner off` if a runner slot is enabled) before running `client install` or `client uninstall`.
- **`A worker is already online. Stop it before switching installations` or `Cannot take exclusive ownership of the worker directory`.** Run only one worker per machine and state directory (`data/worker.lock`). Stop any foreground `hydra worker` before installing or restarting the packaged login service.
- **Headless Linux worker stops when you log out.** Enable systemd user lingering once:
  ```sh
  loginctl enable-linger "$USER"
  ```
- **`Another installation owns this LaunchAgent` / `systemd unit`.** Hydra only manages service files containing the `Managed by hydra-client` marker. Inspect and remove conflicting user service definitions before retrying `client install`.
- **Protocol or state issues after upgrading only one side.** Always upgrade the hub, workers and `hydra-relay-linux` together following the [upgrade order](../MIGRATION.md#upgrade-order).

## Networking and VPN identity

- **Tailscale CLI not found on macOS.** The macOS Tailscale app installs its CLI at `/Applications/Tailscale.app/Contents/MacOS/Tailscale`. Add it to `PATH` or pass `--cli /Applications/Tailscale.app/Contents/MacOS/Tailscale` to both `hydra setup hub` and `hydra setup join`. (`hydra client install` checks standard OS install paths automatically.)
- **Tailscale peer denied or missing.** Verify `tailscale status --json` shows `BackendState: "Running"`, an **untagged** device (no `Tags`) and the same numeric `UserID` as the hub owner (unless `workerOwner` or `inferenceOwner` is explicitly set in `config-hub.json`).
- **NetBird enrollment or pin failures.**
  - NetBird never trusts bare IPs: always pass `--key 'DEVICE_PUBLIC_KEY'` to `hydra setup allow` and `--provider netbird --key 'HUB_PUBLIC_KEY'` to `hydra setup join` and `hydra client install`.
  - Verify `netbird status --json` reports `management.connected: true`, empty `management.error`, `daemonStatus: "Connected"` and remote peers in `Connected` status with unique keys and IPv4 addresses.
  - If `NetBird hub key or IP changed` or management URL drift occurs, verify the new key/URL out of band before updating pins in `config-hub.json` and `config-worker.json`.
  - Never set Tailscale numeric owner fields (`owner`, `workerOwner`, `inferenceOwner`) in a NetBird hub config; use `"workerOnly": true` or `"inferenceOnly": true` instead ([Private network enrollment](network.md#netbird)).
- **Direct WireGuard enrollment, permission or routing failures.**
  - Direct WireGuard requires Hydra `v0.4.2` or later (check `hydra --version`; `v0.4.1` predates direct WireGuard).
  - Pass `--provider wireguard --interface wg0 [--cli PATH]` to `hydra setup hub`, `--key 'DEVICE_PUBLIC_KEY'` to `hydra setup allow`, and `--provider wireguard --interface wg0 --key 'HUB_PUBLIC_KEY' [--cli PATH]` to `hydra setup join` and `hydra client install`.
  - Confirm the dedicated WireGuard interface is up with **exactly one** private or `100.64.0.0/10` IPv4 address (not shared with another local interface), each peer has **exactly one unique private IPv4 `/32`** in `AllowedIPs` (no `/24`, `/16`, `0.0.0.0/0` or duplicate keys/IPs), and OS routing directs each peer IP through that interface.
  - For a manual worker use `hydra client status HUB_IP` with the same provider, interface, key and reader flags as `setup join`.
  - On macOS or Windows, [check the local interface and reader](network.md#macos-and-windows) as the Hydra account. On macOS, check the route to the hub’s own tunnel address if only local dashboard access fails. On Windows, if `wg.exe` reports a permission error, follow the [restricted reader setup](network.md#restricted-windows-reader).
  - On Linux, if `wg show NAME public-key` or `wg show NAME allowed-ips` fails with a permission error, **never** run `hydra` as `root` or grant it `CAP_NET_ADMIN`; install the [narrowly restricted root-owned wrapper and exact `sudoers` rule](network.md#linux-unprivileged-wg-wrapper) and pass `--cli PATH`.
  - Never set Tailscale numeric owner fields (`owner`, `workerOwner`, `inferenceOwner`) or `managementUrl` in a direct WireGuard hub config; use `"workerOnly": true` or `"inferenceOnly": true` instead, and keep `devices.local.node` pinned to the hub’s public key.
- **Firewall blocks hub or cross-device services.**
  - Allow TCP `8787` exclusively on the private tunnel/VPN interface (plus local host access on the hub) between enrolled peers; never expose port `8787` on LAN or public interfaces. For direct WireGuard, verify host firewall and OS routing rules enforce this boundary.
  - Cross-device native services (`native://llama`) require addresses in `100.64.0.0/10` and private-network TCP on dynamic ports between enrolled workers (direct WireGuard tunnels outside `100.64.0.0/10` cannot serve cross-device native endpoints).
  - The private dashboard alias (`hydra alias`), temporary watch webhooks (`hydra setup webhook`) and signed CI webhooks (`hydra relay`) with Funnel remain Tailscale-only (not available on NetBird or direct WireGuard). Run watch and CI webhooks on separate hosts if you use both on Tailscale.
- **`No new worker heartbeat. Check the login service and VPN`.** A node becomes unavailable for placement after 30 seconds without a healthy heartbeat. Verify the hub URL is reachable over the VPN, inspect `hydra client status`, and check the OS service manager status (`launchctl print gui/$(id -u)/local.hydra.client`, `systemctl --user status hydra-client.service`, or Task Scheduler `\Hydra Client <UserSID>`).

## Resource problems and scheduling blocks

- **`Reduce the device budget on the hub to fit the Docker engine`.** `client install` verifies that the device’s `cpu` and `ram` in `config-hub.json` fit within Docker’s `NCPU` and `MemTotal`. Lower the hub budget (or raise Docker’s CPU/RAM limit) and restart `hydra hub`. On Apple Silicon running macOS guests, set `"guest": {"cpu": 2, "ram": 4}` (or higher) on the hub device entry so Docker’s RAM ceiling can stay below 4 GiB.
- **Workflow job stays queued or rejects devices.** Open the job in the dashboard to inspect rejected devices and reasons. Common mismatches:
  - `requires.arch` (`x64`, `arm64`, `arm`) does not match the executor (Hydra never enables cross-arch emulation).
  - Missing `cudaDocker: true` probe, GPU memory, minimum `xcode` version, named worker `volumes` (`writableVolumes` for `:rw`), or hub `repositoryIds` / worker `builds` grants.
- **Linux container hits process, shared-memory or `/tmp` limits.**
  - Default PID limit is `128`: add `requires: {pids: 512}` (whole number up to `2048`) for browsers or heavy toolchains.
  - Default `/dev/shm` is `64 MB`: add `requires: {shm: 4GiB}` (cannot exceed the job’s memory).
  - Default `/tmp` is `128 MB`: redirect scratch files under the working directory (`mkdir -p .tmp && export TMPDIR="$PWD/.tmp"`).
  - Jobs setting `pids` or `shm` do not overflow to GitHub-hosted runners.
- **Persistent service stays pending or refuses to start.**
  - Confirm the attached volume is `ready`, the worker is online and free CPU/RAM fits the manifest.
  - `Service changed. Stop it before starting the new definition` or `Service exited. Stop it before starting again`: run `hydra service stop MANIFEST VOLUME_UUID`, wait for removal in the dashboard, then run `hydra service start MANIFEST VOLUME_UUID`.
  - Stop attached persistent services and finish active jobs before deleting a volume.
- **Workflow cache budget full.** Open **Caches** in the dashboard (default `5 GiB` and `256` entries per worker) to adjust the budget or remove idle entries. Setting the budget to `0` disables caching and clears idle entries without pruning unrelated Docker data.

## Recovery and rollback

- **Node blocked by `pendingStops` or `Unknown` execution.**
  - If a worker disconnects or loses Docker contact while a job is delivered, Hydra retains capacity—and on timeout or cancellation records a checkpointed `pendingStops` entry—so a second job cannot overwrite a shared volume or oversubscribe the host.
  - **Recovery:** Reconnect the **original worker** with its **original `config-worker.json`, Docker context and `data/` directory** intact (do not delete assignment markers or `worker.lock`, and do not point a second worker at the same slot). Once the worker reconciles the container/VM/process and reports exit, `pendingStops` clears automatically.
- **Interrupted packaged upgrade (`Previous upgrade interrupted` or stale `install.lock`).**
  - If a crash leaves `~/.hydra/client/previous` or `install.lock`, `client install` refuses to proceed until inspected:
    1. Stop the login service and confirm no `hydra worker` process is running.
    2. Move `previous/` back to `current/` (or delete `previous/` if `current/` is already verified working).
    3. Remove the stale `install.lock` file and restart the login service.
- **Manual login-service removal (hub unreachable or decommissioned).**
  - **macOS:** `launchctl bootout gui/$(id -u)/local.hydra.client` and remove `~/Library/LaunchAgents/local.hydra.client.plist`
  - **Linux:** `systemctl --user disable --now hydra-client.service` and remove `${XDG_CONFIG_HOME:-~/.config}/systemd/user/hydra-client.service`
  - **Windows:** Stop and unregister `\Hydra Client <UserSID>` in Task Scheduler
  - To revoke access permanently, remove the device from `config-hub.json` on the hub and restart `hydra hub`.
- **Corrupt hub checkpoint or release downgrade.**
  - Back up the stopped hub’s SQLite database before upgrades and verify integrity:
    ```sh
    sqlite3 -readonly data/hydra.db "VACUUM INTO 'before-upgrade.db';"
    sqlite3 -readonly before-upgrade.db 'PRAGMA integrity_check;'
    ```
  - If startup halts on an unreadable in-flight checkpoint row, do **not** delete the row manually—stop the affected processes, keep the database and worker state for inspection, and restore a verified backup ([Upgrade order](../MIGRATION.md#upgrade-order)).
  - Older hub versions cannot read newer checkpoint formats. To downgrade, stop workers and the hub, restore the previous hub binary, staged `bin/`, `config-hub.json` and the **matching pre-upgrade SQLite backup**, then roll workers back to the same release before reconnecting ([Manual rollback and recovery](../INSTALL.md#manual-rollback-and-recovery)).
