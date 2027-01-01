# Add a Hydra device

Starting your first hub or running Hydra manually? [Install the standalone CLI](README.md#install-hydra). The steps below enroll a managed worker with an existing hub.

The installer, worker and service manager commands use the same Hydra executable. No host Node.js or npm installation is required. Only approve devices you trust to run commands and administer the fleet.

Hydra verifies peer identity against pinned provider identities rather than trusting raw IP addresses alone. One hub uses one provider ([private network enrollment](docs/network.md)):

- **Tailscale (default)** — untagged devices signed in to the same Tailscale account, pinned by node ID (steps below).
- **NetBird** — WireGuard public-key and management-server pinning. Follow the [NetBird enrollment guide](docs/network.md#netbird), then pass `--provider netbird --key 'HUB_PUBLIC_KEY'` to `hydra client install`.
- **Direct WireGuard** (source build from `main`, not in `v0.4.1`) — pinned peer public keys on an existing dedicated OS WireGuard interface with unique private IPv4 `/32` `AllowedIPs` and strict host firewalling. Follow the [Direct WireGuard guide](docs/network.md#direct-wireguard), then pass `--provider wireguard --interface wg0 --key 'HUB_PUBLIC_KEY'` (plus `--cli PATH` if needed) to `hydra client install`.

## Enroll a device (Tailscale)

1. On the new device, install Tailscale with its CLI and a Linux Docker engine. Check `tailscale ip -4` and `docker info` (on macOS with the Tailscale app, the CLI is at `/Applications/Tailscale.app/Contents/MacOS/Tailscale`; on Windows x64, `wsl --exec docker info` in the default WSL distribution is also supported). Enable Docker startup at login. `client install` and `setup join` always require a Linux Docker engine, even if you later add a macOS or Windows Actions runner.
2. On the hub, verify the device and owner in Tailscale. Run `hydra setup allow DEVICE_IP` in the hub directory, review the CPU, RAM and disk budget in `config-hub.json`, then restart the hub. Skip approval for an already enrolled device.
3. On the new device, open the private dashboard’s **Setup** panel. Copy its install command for your platform into a terminal as the signed-in user. Verify the hub’s Tailscale IPv4 before running the download.

For example, on an Apple Silicon Mac, replace `HUB_IP` with that address and run in a fresh directory:

```sh
curl -fsS http://HUB_IP:8787/hydra-client/darwin-arm64 -o hydra &&
chmod 700 hydra &&
./hydra client install HUB_IP
```

On Windows x64, use PowerShell with `curl.exe` in a fresh directory. The exit check prevents running an incomplete download.

```powershell
curl.exe -fsSL --max-redirs 0 http://HUB_IP:8787/hydra-client/win32-x64 -o hydra.exe; if ($LASTEXITCODE -eq 0) { .\hydra.exe client install HUB_IP }
```

For NetBird hubs, append `--provider netbird --key 'HUB_PUBLIC_KEY'` to `client install` after verifying the hub’s address and public key out of band. For direct WireGuard hubs (source build from `main`, not in `v0.4.1`), append `--provider wireguard --interface wg0 --key 'HUB_PUBLIC_KEY'` (plus `--cli PATH` if using a nonstandard `wg` path or Linux wrapper) after verifying the hub’s tunnel address and public key out of band.

The download targets are `darwin-arm64`, `darwin-x64`, `win32-x64`, `linux-x64` and `linux-arm64`. The hub operator stages built executables in `bin/TARGET/hydra` (`hydra.exe` on Windows) in the hub directory using `scripts/pack-client.sh [DEST_DIR]`. See [build instructions](README.md#build-for-a-mixed-fleet).

Wait for **online** and check the device name and capacity in the dashboard. To verify persistence, create a small volume there. When it is ready, run `echo hello > greeting`, then run `cat greeting` in a second job on the same volume. Remove the test volume when done.

## Linux relay and Windows handling

- **Linux service bridge (`hydra-relay-linux`).** Linux workers reuse their own executable inside job containers. On **macOS and Windows**, `hydra client install` probes the Docker engine architecture (`x64` or `arm64`), downloads `http://HUB_IP:8787/hydra-client/linux-<arch>`, verifies the ELF64 header and architecture, and stages it beside the worker binary as `hydra-relay-linux` (no `.exe` extension on Windows). If that Linux build is missing on the hub, installation fails before modifying the active worker. For a **manual** macOS or Windows worker (`hydra setup join`), copy the matching release `bin/linux-<arch>/hydra` next to `hydra` or `hydra.exe` as `hydra-relay-linux` so containers can reach native services. This bridge is separate from `hydra relay` (the GitHub webhook listener).
- **Windows Docker and WSL.** Hydra requires a Linux Docker engine (`OSType: linux`). On Windows, `client install` and `setup join` check native `docker` first (Docker Desktop in Linux containers mode) and automatically fall back to `wsl --exec docker` in the default WSL distribution if the native CLI cannot reach a usable Linux engine. Both routes check the engine OS, architecture, CPU count and memory before saving a configuration. Keep the same Docker mode and default WSL distribution across upgrades. The installer checks the saved Docker command and arguments before replacing a worker.
- **Docker contexts and sockets.** Use a named context (for example `export DOCKER_CONTEXT=colima` on macOS before installing) or a local socket (`unix://` or `npipe://`). A named, non-default `DOCKER_CONTEXT` takes precedence over `DOCKER_HOST`. With the default context, remote `DOCKER_HOST` endpoints such as `tcp://` are rejected before any WSL fallback. Hydra records the selected engine without changing global Docker defaults.
- **Windows builds and login task.** Cross-builds use `x86_64-pc-windows-gnu`. Native Windows release builds target `x86_64-pc-windows-msvc` with static CRT linking. See [tested platforms](docs/verification.md#platform-coverage). The packaged installer registers a per-user Task Scheduler task (`\Hydra Client <UserSID>`, interactive logon, limited run level, restart on failure). An interactive desktop session is required for the task to run, and both Docker/WSL and the VPN client must be available after login.

## What gets installed

Before stopping any existing worker, `client install` verifies hub identity, enrollment, idle state, and that the hub CPU/RAM budget fits the Docker engine, pulls `node:22.23.4-bookworm-slim` if absent, and runs an isolated smoke container (`--network=none --read-only --cap-drop=ALL --user 1000:1000`).

Files live in `~/.hydra/client` (`%USERPROFILE%\.hydra\client` on Windows, mode `0700` on Unix):

- `current/hydra` (or `current\hydra.exe`) — active executable (`0700`), plus `current/hydra-relay-linux` on macOS and Windows.
- `config-worker.json` — worker configuration (`0600`), created on first install and preserved untouched across upgrades and uninstall.
- `data/` — local worker state, markers, caches and `worker.lock` (`0700`), preserved across upgrades and uninstall.
- `previous/` and `install.lock` — temporary upgrade backup and install lock, removed automatically after a healthy heartbeat.

The worker runs as the current user via the host service manager and only manages entries bearing the `Managed by hydra-client` marker:

- **macOS** — `~/Library/LaunchAgents/local.hydra.client.plist` (`local.hydra.client`).
- **Linux** — `${XDG_CONFIG_HOME:-~/.config}/systemd/user/hydra-client.service`. For headless hosts that must keep running without an active login session, enable lingering once with `loginctl enable-linger "$USER"`.
- **Windows** — Task Scheduler task `\Hydra Client <UserSID>`.

The worker retries after network outages. No public listener or GitHub credentials are needed for basic operation. The installer resolves `tailscale` or `netbird` from `PATH` or standard OS install locations (`/Applications/Tailscale.app/Contents/MacOS` on macOS, `Program Files\Tailscale` on Windows); `hydra setup` expects the network CLI on `PATH` unless `--cli PATH` is passed. For direct WireGuard on Linux where `wg` needs privileges, never run Hydra as root or with `CAP_NET_ADMIN`; pass `--cli PATH` pointing to a [narrowly restricted root-owned wrapper](docs/network.md#linux-unprivileged-wg-wrapper). Login services often start with a minimal `PATH`, so if you enable GitHub watch or Actions runners, make sure `gh` is reachable in the login service environment (not only in an interactive shell).

## Check, update, backups and rollback

### Status

- Packaged macOS/Linux: `~/.hydra/client/current/hydra client status`
- Packaged Windows (PowerShell): `& "$HOME/.hydra/client/current/hydra.exe" client status`
- For a manual worker, run `hydra client status HUB_IP`. Add the same provider, interface, key and CLI options you used for `setup join`.

Both `client status` and `client install` fail with the reported reason if the worker is online but cannot run containers.

### Backups before upgrading

Follow the [upgrade order](MIGRATION.md#upgrade-order): pause new submissions, drain active jobs and pending stops, then back up before replacing binaries. Keep all backups private (`0600`/`0700`) and outside source control.

- **Hub** — stop `hydra hub` (or take a consistent SQLite snapshot with `sqlite3 data/hydra.db "VACUUM INTO '/private/backup/hydra.db'"`) and back up `config-hub.json`, `data/hydra.db` (and any SQLite journal files if present), `data/repositories.json` (if used), any alias/relay configs, and the previous hub binary + staged `bin/` tree.
- **Workers** — back up `~/.hydra/client/config-worker.json` (or manual `config-worker.json`), `data/profiles.json` (if used), and previous binaries (`hydra`/`hydra.exe` and `hydra-relay-linux`). Back up Docker volumes separately on each node.

### Upgrade and automatic rollback

Wait until jobs and services finish on the device, keep the same Docker context, and repeat the dashboard install command from a fresh directory. Never run two workers on one device. Existing manual installations can stay in place; a packaged install does not import their profiles or named mount settings.

During an upgrade, `client install` stops the service, moves `current/` to `previous/`, moves the staged release into `current/`, starts the service and waits for a fresh healthy heartbeat (~30 s). If startup or the heartbeat fails, Hydra stops the new worker and moves its files back into staging. It restores `previous/` to `current/` and restarts the previous service before deleting the staged files. This keeps the old worker available even if Windows delays cleanup of the replacement executable. The configuration and data stay in place. A failed fresh install cleans up `current/` and the newly written `config-worker.json`.

### Manual rollback and recovery

- **Interrupted client upgrade.** If a crash leaves `~/.hydra/client/previous` or a stale `install.lock`, `client install` refuses to proceed until inspected. Stop the login service, confirm no `hydra worker` process is running, restore `previous/` to `current/` (or delete `previous/` if `current/` is verified working), remove the stale `install.lock`, and restart the login service.
- **Roll back a worker.** Drain jobs, keep `config-worker.json` and `data/`, and either run `client install` using the previous compatible binary (a WireGuard-capable source build for direct WireGuard, with `--provider netbird --key 'HUB_PUBLIC_KEY'` on NetBird, or `--provider wireguard --interface wg0 --key 'HUB_PUBLIC_KEY' [--cli PATH]` on direct WireGuard) or stop the login service, replace `current/hydra` (and `current/hydra-relay-linux` on macOS/Windows) from backup, and restart the service.
- **Roll back a hub.** Stop workers and the hub, restore the previous hub binary, staged `bin/`, `config-hub.json`, and the **matching pre-upgrade SQLite database backup** (an older hub cannot read a newer checkpoint format). Roll workers back to the same release before reconnecting.

### Uninstall and revoke

- Run `client uninstall` (replacing `status` in the commands above) while idle and connected to the hub. This stops the worker and removes automatic startup while preserving `~/.hydra/client/config-worker.json`, `~/.hydra/client/data/` and Docker volumes.
- If the hub is already unreachable or decommissioned, remove the login service manually (`launchctl bootout gui/$(id -u)/local.hydra.client` and remove `~/Library/LaunchAgents/local.hydra.client.plist`; `systemctl --user disable --now hydra-client.service` and remove the unit file; or stop and unregister `\Hydra Client <UserSID>` in Task Scheduler).
- To revoke access permanently, remove the device entry from `config-hub.json` on the hub and restart `hydra hub`.

## Optional runtimes

Add only the capabilities you want. Preserve the existing worker settings in `~/.hydra/client/config-worker.json` (or your manual installation’s config), then restart the idle worker. Check the device card after a fresh heartbeat.

- **Named workflow mounts** — set `"volumes":{"models":"/absolute/path/to/weights"}`. Use dedicated directories that the runtime can mount. These paths are separate from the Docker volumes created in the dashboard. Named mounts default to read-only. Add a name to `writableVolumes` only for a separate directory intended for trusted jobs. Keep weights outside writable roots. There is no file replication.
- **Native inference** — set `llama` to the absolute path of a GPU-enabled `llama-server` with `llama-fit-params` beside it. Put single-file GGUFs in the model directory. The client reports available model names and probes GPU memory. Allow private network TCP between enrolled workers on dynamic ports (cross-device service endpoints require addresses in `100.64.0.0/10`). No Funnel or public port is required.
- **CUDA jobs** — set `cudaDocker` to `true` to probe Docker GPU access. The host driver alone is insufficient. Only a successful runtime probe enables placement.
- **macOS builds** — enroll the Apple Silicon (`arm64`) worker first so `config-worker.json` exists, then run `~/.hydra/client/current/hydra tart-setup` (or `hydra tart-setup` on a manual worker) with `gh` available. This installs the pinned Tart release privately under `~/.local/share/hydra/tart` and caches a large macOS base under `~/.local/share/hydra/tart/cache`. For Xcode, select the installed application and review its SDK license; after explicit acceptance add `--xcode --accept-license=ID` with that agreement’s ID. Optional `--rust` copies the installed stable compiler, iOS targets and public Cargo registry cache. Merge the printed `"tart"` block into `~/.hydra/client/config-worker.json` (or your manual `config-worker.json`) and restart the idle worker. On the hub, set `"guest":{"cpu":4,"ram":8}` (minimum `{"cpu":2,"ram":4}` for `--os macos`, keeping device `cpu >= 1`, `ram >= 1`, `disk >= 4`) to budget one VM outside Docker, or leave `"guest"` unset and raise device `cpu`/`ram`/`disk` (which must still fit Docker on packaged installs), then restart the hub. Budget room for the host, Docker and the guest. A macOS VM holds the device exclusively while active, and the worker deletes each clone on completion. The same configured Tart base backs both offline Hydra macOS jobs and optional GitHub-assigned macOS runners (`--os macos`, internet-accessible clone; Xcode only if provisioned in the base).
- **GitHub-assigned Actions runners** — install `gh`, run `gh auth login` as the **worker’s OS user** with **admin** access to the trusted private repository, and make sure `gh` is reachable on the **worker service’s `PATH`** (LaunchAgent, `systemd --user` or Task Scheduler). Run `setup runner` **from the worker directory** containing `config-worker.json` using the worker’s executable (one slot per worker; GitHub-only, leaving Hydra’s workflow parser unchanged):
  - Packaged macOS/Linux: `cd ~/.hydra/client && ./current/hydra setup runner OWNER/REPO [--os linux|macos|windows]`
  - Packaged Windows x64 (PowerShell): `Set-Location "$HOME/.hydra/client"; .\current\hydra.exe setup runner OWNER/REPO --os windows` (omit `--os` for `--os linux`)
  - Manual worker: `hydra setup runner OWNER/REPO [--os linux|macos|windows]` from that worker directory
  - Disable: replace `OWNER/REPO [--os ...]` with `off` from the same directory.

  `client install` / `setup join` still require a Linux Docker engine; at runtime only `--os linux` runs inside Docker (`--os macos` and `--os windows` keep working if Docker is stopped, though `client status` and upgrades still check Docker). Default `--os linux` runs a fresh non-root Linux container on any supported host matching Docker’s arch (1 CPU, 2 GiB RAM, 1 GiB disk + image space; `[self-hosted, hydra, linux]`). `--os macos` requires Apple Silicon (`arm64`) with `"tart"` already merged into `config-worker.json` (restarted if already running) and hub budget of at least 2 CPU, 4 GiB RAM, 4 GiB disk via `"guest"` (when set) or device budget (`[self-hosted, hydra, macOS]`). `--os windows` requires Windows x64 and runs natively **as the worker’s signed-in Windows user** from a freshly unpacked directory with Job Object process cleanup only (**not a sandbox**; use a dedicated non-admin Windows account for trusted jobs only, with an interactive session for the packaged task; 1 CPU, 2 GiB RAM, 4 GiB disk; `[self-hosted, hydra, windows]`). Migrate old unqualified `[self-hosted, hydra]` workflows before mixing platforms. See [the runner walkthrough](README.md#run-your-first-github-actions-job).

Keep repositories, local paths and machine-specific configuration out of source control.

## Separately owned or restricted peers

### Inference-only peer

- **Tailscale:** Pin the device’s stable node ID and numeric Tailscale user ID in the hub device entry as `node` and `inferenceOwner`, alongside its name and capacity. Verify both IDs before restarting.
- **NetBird and Direct WireGuard:** Pin the device’s WireGuard public key as `node` and set `"inferenceOnly": true` on the hub device entry (do not set Tailscale numeric owner fields).

This peer can only `POST /api/report` and host on-demand model services. The operator dashboard, API and client downloads are unavailable to it. Administrators of the peer can see model requests and responses; use trusted machines.

Install the worker files directly from the same release on this peer. Set `"inferenceOnly": true` in `config-worker.json` with the private hub URL, pinned hub `node`, VPN CLI settings, data root, `llama` binary and read-only `models` volume. Run `hydra worker config-worker.json` under the service manager. No Docker engine is required for this role.

### Full compute worker without operator access

- **Tailscale:** Use `workerOwner` in place of `inferenceOwner` on the hub device entry.
- **NetBird and Direct WireGuard:** Set `"workerOnly": true` on the hub device entry.

This allows jobs, model services and volumes on the pinned peer while restricting its direct hub connection to worker reports only. Dashboard access follows the private alias policy (Tailscale only). Repository checkout requires a separate grant. Verify Docker and the runtime image before enabling the device. Install the matching worker release (including `hydra-relay-linux` on macOS/Windows), remove `inferenceOnly` from `config-worker.json`, and set `docker` and `args` to the local Docker executable and argument array. Keep existing model settings. Restart the hub and worker, then check the architecture and test a volume.

## Verify a manual download

Open [Hydra v0.4.1](https://github.com/minusxai/hydra/releases/tag/v0.4.1). Save `SHA256SUMS.txt` and the [archive for your OS and CPU](docs/release.md#validate-without-publishing) in a new directory. Check the exact filename before extracting. Verify the checksum list against the digest in a trusted copy of these instructions. The installers do this automatically.

GitHub Actions signs the build provenance with Sigstore. To check which workflow built your archive, use an authenticated GitHub CLI and replace the filename below with yours. This verifies the release workflow, tag and exact source commit. For all seven files, run `scripts/verify-release.sh v0.4.1` in a trusted checkout. See [release verification](docs/release.md#verify-and-promote). Apple Developer ID, notarization and Windows Authenticode are separate and are not included.

```sh
gh attestation verify hydra-v0.4.1-darwin-arm64.tar.gz --repo minusxai/hydra --deny-self-hosted-runners --signer-workflow minusxai/hydra/.github/workflows/release.yml --source-ref refs/tags/v0.4.1 --source-digest 721647e2aa2ae5c196f3adc79869eef7b12b0aa7
```

On macOS or Linux, substitute your archive name. Use `sha256sum` in place of `shasum -a 256` on Linux if needed.

```sh
file=hydra-v0.4.1-darwin-arm64.tar.gz
printf '%s  SHA256SUMS.txt\n' 3bbf8cf83a5d6f9536b8d25949225ced6cf2cf1d16f0147d366fa1a54e407a1c | shasum -a 256 -c - &&
  awk -v name="$file" '$2 == name' SHA256SUMS.txt | shasum -a 256 -c - &&
  tar -xzf "$file" && ./hydra --version
```

On Windows x64, use PowerShell.

```powershell
$file = 'hydra-v0.4.1-win32-x64.zip'
if ((Get-FileHash SHA256SUMS.txt).Hash -ne '3bbf8cf83a5d6f9536b8d25949225ced6cf2cf1d16f0147d366fa1a54e407a1c') { throw 'Unexpected checksum list' }
$hash = (Get-FileHash -Algorithm SHA256 $file).Hash
if ((Get-Content SHA256SUMS.txt) -notcontains "$hash  $file") { throw 'Checksum mismatch' }
Expand-Archive $file -DestinationPath .\hydra-release
.\hydra-release\hydra.exe --version
```

For a hub serving managed clients, verify `hydra-v0.4.1-client-bundle.tar.gz` the same way. Extract it into an empty directory with `tar -xzf hydra-v0.4.1-client-bundle.tar.gz`. Copy its `bin/` directory beside `config-hub.json`. The bundle contains all five executables and the MIT license. For a manual macOS or Windows worker, see the [Linux relay requirements](#linux-relay-and-windows-handling). Follow the [upgrade order](MIGRATION.md#upgrade-order) before replacing a running installation.
