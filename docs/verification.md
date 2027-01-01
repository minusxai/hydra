# Release validation

Use this matrix to distinguish tests that run on every change from checks that need hardware, disposable projects or authenticated peers. The original rehearsal below references pre-publication builds from private history. The public repository starts with a fresh snapshot. Check [current CI results](https://github.com/minusxai/hydra/actions) for the commit you plan to install.

## Public downloads

The [v0.4.2 release workflow](https://github.com/minusxai/hydra/actions/runs/53154445622) built and ran all five targets. We downloaded the [immutable release](https://github.com/minusxai/hydra/releases/tag/v0.4.2) and verified the Sigstore provenance for five binaries, six archives and the checksum list against the tagged commit. Each standalone binary and license matched its copy in the client bundle. [Verify a download](../INSTALL.md#verify-a-manual-download).

## Earlier builds

The [v0.4.1 release workflow](https://github.com/minusxai/hydra/actions/runs/53140626623) built and ran all five targets. We downloaded the [immutable release](https://github.com/minusxai/hydra/releases/tag/v0.4.1) and verified the Sigstore provenance for five binaries, six archives and the checksum list against the tagged commit. Each standalone binary and license matched its copy in the client bundle.

The [v0.4.0 release build](https://github.com/minusxai/hydra/actions/runs/53077445978) ran all five targets. All six published archives matched their checksums and contained the MIT license. The standalone executables matched the client bundle. The live installers delivered matching files on Apple Silicon, both Linux architectures, Windows PowerShell 5.1, PowerShell 7 and x64 Ubuntu under WSL. Intel macOS ran natively in CI and under Rosetta locally. This release is unsigned.

On the released binaries, GitHub assigned a native Windows job that compiled and ran C# and an Apple Silicon Tart job that compiled and ran C using the macOS SDK. Both finished successfully when registration was disabled during execution. No runner registrations remained afterward.

The downloaded Apple Silicon build ran a private GitHub change through Docker, registered a single-use Linux Actions runner over Tailscale and recovered a GitHub-hosted job after a hub restart. The change and hosted tests used local network identity fixtures with real GitHub requests. The same build passed Docker crash recovery, volume reuse, T3 pairing, Pi RPC, persistent PostgreSQL and shared on-demand PostgreSQL cleanup.

The [initial v0.4.1 rehearsal](https://github.com/minusxai/hydra/actions/runs/53131651872) built and ran all five targets. We verified build provenance for all six archives, the manifest and five standalone binaries. The release-tag check rejected the branch build. A modified manifest also failed verification. The downloaded Apple Silicon executable passed service, Docker recovery, volume reuse and backup migration tests. This rehearsal did not use publisher identities. Subsequent workflows reserve release attestations for tag pushes.

## Public release rehearsal

On [`fe6ea4b`](https://github.com/minusxai/hydra/commit/fe6ea4bf17d79c44f96863082c40848b03bdde7e), [public CI](https://github.com/minusxai/hydra/actions/runs/52996141027) passed on Linux, macOS and Windows, including Docker integration and dashboard tests. [CodeQL](https://github.com/minusxai/hydra/actions/runs/52996140953) reported zero findings in four scans. The [release rehearsal](https://github.com/minusxai/hydra/actions/runs/52996382659) built and ran all five targets. The downloaded binaries matched the five standalone packages and the client bundle. All six checksum and license checks passed. The workflow skipped publication.

Additional checks on that revision:

- A clean scheduler export reproduced the Lean translation and verification hashes. The axiom audit checked 3,929 declarations in nine modules. It covers the modeled scheduler decisions and transitions. Runner installation, OS process cleanup and provider calls rely on implementation tests.
- The downloaded Apple Silicon build ran a real hub, worker and Docker job for each GitHub/GitLab and Tailscale/NetBird pairing. Each lookup left the queue unchanged. Each explicit submission printed the expected revision. These four cases used simulated provider commands and network identities. See [integration coverage](#integration-coverage) for separate live checks.
- The service tests built the T3, Pi and PostgreSQL images in an isolated Docker engine. They checked T3 pairing, Pi RPC, PostgreSQL persistence across restarts and shared on-demand PostgreSQL cleanup after the final consumer exited.

## GitHub Actions runner checks

These runs used a disposable private repository. The third label selects the **workflow OS**, even when the host runs a different system.

| Workflow labels | Live evidence | Scope |
| --- | --- | --- |
| `[self-hosted, hydra, linux]` | Two jobs ran in separate Docker containers on Apple Silicon. Disabling enrollment let the second finish. A third job continued through a worker restart and was then cancelled in Actions. | The Linux runner used its own Docker network. Its registration, container and local receipt were removed. |
| `[self-hosted, hydra, macOS]` | Two fresh Tart guests reported Darwin, ran Xcode, compiled a C program with the macOS SDK and executed it. Disabling an idle replacement removed its registration. | Apple Silicon only. Killing the worker during another guest’s startup left a clone. Restart removed that clone and preserved the base. |
| `[self-hosted, hydra, windows]` | A physical Windows x64 PC registered two single-use runners and compiled and ran C# twice using `cmd`. The first PowerShell attempt failed under the host's script policy. The retries kept that policy intact. | The PC used a temporary tunnel for GitHub API calls during connectivity problems. A separate disposable host used preissued registrations. Tests checked process-tree cleanup on stop and Job Object close. Jobs can still access the Windows user's files and credentials. |

To repeat, follow the [runner guide](../README.md#run-your-first-github-actions-job). Run the matching workflow twice and compare the runner names in Actions. Check that each registration disappears and that disabling the replacement removes the idle slot. Use a trusted repository and a dedicated account. Hydra reports the runner process exit. **GitHub Actions reports the workflow result**, including cancellation.

## Original rehearsal

The hosted release rehearsal used the source tree from `859fcfd` with one extra push trigger restricted to a temporary private branch. All 11 checks, builds and packaging jobs passed. GitHub skipped publication. We removed the temporary branch and verified that main (`3dea9ca`) and tag references remained unchanged.

| Suite | Passed | Environment |
| --- | ---: | --- |
| Native | 283 each | Hosted macOS ARM64 and Linux x64, local macOS ARM64, Linux ARM64 and macOS x64 under Rosetta |
| Native | 238 | Hosted Windows x64 MSVC |
| Scheduler | 14 each | Both macOS and Linux architectures, Windows x64 MSVC |
| Dashboard and site | 19 browser tests and 335 site assertions | Hosted and local Chromium |
| Opt-in Docker | 8 | Hosted Linux x64, including shared on-demand PostgreSQL and runner recovery. The shared database test also passed in a local Docker VM. |
| Persistent applications | 1 | T3, Pi and PostgreSQL using the downloaded `859fcfd` macOS ARM64 hub and worker |

Native totals exclude opt-in checks and child test invocations. The Linux ARM64 test executables were cross-compiled and ran in an Ubuntu VM. An earlier run used a Debian container. Use `docker run --init` when running the recovery suite in a container. With `sleep` as PID 1, the orphaned process group remained visible and the profile recovery test timed out. The same suite passed with an init process.

## Public snapshot checks

The public snapshot extends the rehearsal with [proofs over sequences of reports](architecture.md#what-lean-checks-across-reports) and the network combinations below. A fresh extraction matched the Rust translation, Lean built the proofs and the axiom audit checked 3,929 declarations across nine modules. This count includes definitions and generated declarations. It is not a count of safety properties.

For the first public snapshot (`5a514af`) on macOS ARM64, 283 native tests and 14 scheduler tests passed, excluding opt-in tests and child invocations. Chromium passed 19 dashboard tests, 74 homepage assertions and 350 interactive reference assertions. The reference generator resolves every scenario’s theorem to its source line and fails if a named theorem is missing.

## Review regressions

- **Cache cleanup during cancellation.** With Docker removal delayed by three seconds, the earlier worker tried to remove a mounted scratch volume three times. Both the local and downloaded macOS ARM64 workers at `859fcfd` removed the container first, then swept the volume once. The [regression test](../native/src/services/tests.rs) covers a stop-only assignment without cache metadata.
- **Concurrent submissions.** Two Linux ARM64 workers in one disposable VM advertised one CPU core each. In three runs with the local `859fcfd` build and one run with the downloaded `859fcfd` Linux ARM64 build, eight simultaneous submissions filled both slots each time. After killing and restarting the hub mid-run, all eight jobs returned their expected output, each kept its original execution ticket and both budgets recovered. The workers used a shared Docker engine and separate loopback identity fixtures.
- **Crash and storage recovery.** With the first job occupying the node and writing to a volume, killing both the hub and worker left its container running. On restart the same container kept its reservation and the second job remained queued. Cancelling the first let the second read exactly one write. Deleting the volume restored the full budget. Both downloaded macOS builds from `b6e33b6` passed, and both downloaded `859fcfd` macOS builds (ARM64 and Intel under Rosetta) passed on repeat runs. First-run macOS setup and recovery with loopback Tailscale and NetBird identity fixtures also passed on `b6e33b6`, with setup and worker flows repeated on `859fcfd`.
- **Black-box checks.** All 14 scenarios passed on the downloaded macOS builds. Tests covered setup, identity changes, access controls, ticket replay, cancellation, restart, corrupt state, cache acknowledgements, runner budgets and native execution. The suite used loopback Tailscale and NetBird identity fixtures. Intel coverage here was a smoke test under Rosetta.
- **Provider and network combinations.** The [Unix network test](../native/tests/network.rs) pairs each private change type (GitHub PR and GitLab MR) with the Tailscale and NetBird identity fixtures. It runs the actual CLI, hub and SQLite store with fixture provider commands and peer identities. All four pairs passed lookup without scheduling, rejection of a fork and a changed hub identity, and explicit submission with the expected revision through a simulated worker report. The authenticated checks and real Docker runs below are separate tests.
- **Provider registration wait.** The downloaded `859fcfd` macOS ARM64 build passed both [change-request integration tests](../native/tests/changes.rs) (`github` and `gitlab`) using fixture `gh` and `glab` CLIs and real Docker with delayed image inspection.
- **Transactional workflow admission.** The [fault injection test](../native/src/github/tests.rs) races a worker report against failures writing the checkpoint, push policy and event receipt. Each failure left the worker with zero jobs and no assignment after restart. A successful retry issued one job. The test passed 30 consecutive runs on `b6e33b6`.
- **Worker and service recovery.** On `b6e33b6`, a 1 GiB worker reported a completed job even when configured for a 2 GiB listener. Raising the budget and restarting produced a single listener assignment. A foreign Docker container missing both resource labels did not block T3, Pi or PostgreSQL. A port collision produced an unavailable service, retained its reservation and recovered the same container after the port was freed.
- **Cleanup and configuration.** Tests retained source files through pending stops and checked secret-dependent logging. A missing or renamed NetBird hub pin failed at startup before database creation. A verified GitHub completion survived restart as an observed exit without a fabricated exit code.
- **Public contributions.** Actionlint checked the public workflow and its reusable checks. The release rehearsals ran the checks. The private rehearsal skipped the public-only trigger. See [public workflow runs](https://github.com/minusxai/hydra/actions/workflows/public.yml) for results on public commits.

## Which checks used the release packages?

- **Hosted builds (`859fcfd`).** All five runners built and launched their target executable. The Linux runners also started their relays in the standard job image. Packaging succeeded and produced five target archives, one client bundle and a checksum list.
- **Downloaded artifacts (`859fcfd`).** Verified six GitHub artifact digests, six release archive checksums and six license copies. Every standalone executable matched the corresponding build artifact and client bundle executable byte for byte. The macOS ARM64 executable passed backup migration, persistent application and cancellation checks. Both macOS executables passed crash recovery. The Linux ARM64 executable passed the two-worker restart test.
- **Earlier packages.** The `b6e33b6` macOS ARM64 build passed port collision and listener budget checks. The `67d3ae6` rehearsal started the downloaded Windows MSVC executable and ran both Linux relays as unprivileged users. The local `bfc3a1b` packages passed backup migration, 234 Windows GNU native tests and 14 scheduler tests. That rehearsal used scheduler and proof sources from `990ca77`. Full Lean builds passed on macOS and Linux ARM64 on those sources.
- **Earlier integrations.** Authenticated live checks for Linux upgrade, NetBird, Tart, private GitHub PR, self-managed GitLab MR and the single-use Actions runner used `f91e69b`. Its network suite passed 12 consecutive runs on macOS with 16 test threads. The macOS and Windows clients upgraded to `6f96aaf`, preserved settings and read the original file. The replacement Windows download command rejected a deliberately truncated response with curl exit code 18. Windows rollback, signed webhook and hosted overflow checks also ran on earlier builds.

Those rehearsal packages were unsigned. The release rehearsal did not create a tag or public release. A separate local test used a recorder in place of the GitHub CLI to verify the stable and prerelease arguments and confirm that a damaged archive blocked publication.

## Core and operator experience

| Area | How to verify | Evidence from the release rehearsal |
| --- | --- | --- |
| State and placement | [Rust tests](../README.md#development) | Replay tests compare actual job and service transitions with the [interactive reference](state-model.html). Randomized histories and concurrency tests check admission, exclusivity, restarts and stale observations. Malformed guest and container probes cannot borrow the host architecture to pass a placement check. |
| Proofs | [Run the extraction and proof build](../README.md#verifying-scheduler-changes) | On `859fcfd`, regenerated Lean matched the checked-in translation, the Lean build succeeded and the [axiom audit](../scheduler/proofs/Audit.lean) checked dependencies of 3,732 declarations across nine modules. Earlier negative checks rejected an inline `admit`, a new axiom, a missing proof import and an unrecorded nested Rust source. This covers the decision functions. External runtimes remain outside the proofs. |
| Offline CI | [Image instructions](../README.md#running-this-repository-on-hydra) | On an earlier rehearsal, built the ARM64 image and ran all four [workflow commands](../.hydra/ci.yml) in separate containers with networking disabled, read-only root filesystems and unprivileged users. Scheduler, proof extraction and audit, dashboard, native tests and binary version passed using a local checkout archive without webhook delivery. |
| Recovery | [Network tests](../native/tests/network.rs) | SQLite restart, ticket acknowledgement, cancellation, loss of Docker contact with a real process still running, and two jobs reading and writing the same volume. A corrupt active record stops startup without replacing the recoverable checkpoint. Restart cleanup requires a local assignment marker, a stopped job container and confirmation that the hub no longer offers the job. |
| Upgrade | [Repeat the migration test](#restore-a-workspace-backup-into-a-candidate) | Built the previous main revision (`3dea9ca`), wrote a file through its workspace API, stopped the processes, ran SQLite `VACUUM INTO` and checked the backup with `PRAGMA integrity_check`. On `859fcfd` (and earlier on `b6e33b6`), the candidate hub and worker recovered the same volume ID and file, released the old compute budget, read the file on two successive starts and deleted the test volume. |
| UI and documentation | `scripts/test-dashboard.sh` and `python3 scripts/update-state-model.py` | Headless Chromium checked the embedded dashboard, all placement examples, type links and state transitions on `859fcfd`. The public site also passed width checks from 320 to 1440 pixels. |
| Dependencies | `cargo audit -f native/Cargo.lock` | No reported advisories in the 228 dependencies checked (`native/Cargo.lock` is unchanged since `b6e33b6`). This excludes OS packages, images and third-party applications. |
| Secret scan | `gitleaks git --redact --log-opts=HEAD .` | No findings across 93 commits through `859fcfd`. This checks known patterns and cannot rule out sensitive content. |
| Distribution | [Release rehearsal](release.md) | All five targets passed build, launch, packaging and checksum verification. Earlier rehearsals tested the packager on macOS and Ubuntu, including rejection of swapped architectures, damaged bundles, mismatched tags, DLLs and Windows executables requiring an external VC++ runtime. |

## Platform coverage

| Environment | Checks performed | Limit |
| --- | --- | --- |
| macOS on Apple Silicon | Rust suites, dashboard, backup migration, persistent applications, cache cancellation, crash recovery and fixture-based provider tests with Docker. On `6f96aaf`, a real LaunchAgent installed, upgraded and uninstalled in a temporary home, retaining configuration and data. | The upgrade used a loopback identity fixture and a Linux Docker VM. A working login session is required. |
| Intel macOS | GitHub’s Intel runner built and executed the `859fcfd` release binary. | The full `859fcfd` native (283) and scheduler (14) suites, crash/storage recovery and black-box smoke ran under Rosetta on Apple Silicon. |
| Linux ARM64 | `859fcfd` native (283) and scheduler (14) test binaries in an Ubuntu VM, two-worker concurrent submission checks (three local runs plus one downloaded `859fcfd` build run), release built in Debian Bookworm and relay executed in the standard job image. An earlier `f91e69b` client ran under Ubuntu systemd | The systemd and two-worker checks used loopback identity fixtures (and a private Docker socket forwarder for systemd). Real VPN tests ran separately on `f91e69b`. |
| Linux x64 | `859fcfd` Rust (283 native, 14 scheduler) and Docker (8) suites on hosted Ubuntu, plus an earlier run in a Debian container under WSL2 | Both environments are virtualized. |
| Windows x64 | `859fcfd` hosted MSVC Rust suites (238 native, 14 scheduler) and release build, including process containment. Earlier builds ran WSL Docker jobs over Tailscale, automatically restored the earlier executable after a failed upgrade, preserved configuration and volume data on a successful upgrade (`6f96aaf`) and removed the task on uninstall. | The installation and rollback tests used GNU on earlier builds. The MSVC build passed the `859fcfd` hosted test suite and static runtime import check, and started on a second Windows machine at `67d3ae6`. |

### Restore a workspace backup into a candidate

This check is for operators upgrading from the workspace API. Use a dedicated Docker context with the [job image](../native/src/worker.rs) already pulled. Both binaries must run on the test host. Replace the example path with your trusted pre-migration executable. Set `HYDRA_TEST_CANDIDATE` to an unpacked executable to test the release package. Without that variable the test runs the binary built by Cargo.

```sh
set -eu
export HYDRA_TEST_PREVIOUS=/path/to/previous/hydra
export HYDRA_TEST_DOCKER=disposable-context
cargo test --locked --manifest-path native/Cargo.toml --test network restore_workspace_backup_as_volume -- --ignored
```

The test starts an isolated loopback hub and worker, writes a file and stops both immediately after the job succeeds. It also leaves a created job container attached to the disk to reproduce an interrupted cleanup. It validates a SQLite snapshot and starts the candidate on a separate copy. Both the first start and the restart must keep the volume ID and file, with only storage reserved. Deletion must return the disk budget and remove the actual Docker volume.

### Repeat the interrupted upgrade

Use a disposable hub and a signed-in Windows test account with no other Hydra login task. Keep both versions of the executable and their SHA-256 hashes. Run a job that writes a known file to a volume. Start the upgrade from a separate directory. Once both `previous/` and the replacement `current/` exist, pause the test hub long enough to time out the heartbeat request, then resume it. The install command should fail. Verify the earlier executable hash, one running task, no remaining `previous/` or staging directory, and a second job reading the file. Repeat with the hub available and verify the new hash, unchanged configuration, file readback and clean uninstall. Never interrupt a shared hub for this check.

## Integration coverage

| Boundary | Live check | How to repeat |
| --- | --- | --- |
| Tailscale | Earlier live check across two computers covered approval, assignment, persistent file, readback and volume deletion. On `b6e33b6` and `859fcfd`, CLI setup, worker execution and restart checks used loopback Tailscale identity fixtures. | [Start a hub and approve a worker](../README.md#start-on-one-computer). Use separate test directories. |
| NetBird | A live check on `f91e69b` used a self-hosted controller and two enrolled Linux peers, real CLI identity, hub, worker and job. On `b6e33b6` and `859fcfd`, CLI setup, fail-closed startup, worker execution and identity revocation/recovery checks used loopback NetBird identity fixtures. | [Enroll both peers](network.md#netbird), then repeat the same file check. |
| Direct WireGuard | Linux peers in CI and native macOS and Windows hubs in separate manual checks. | [See the tested configurations](#direct-wireguard-coverage) or [enroll two machines](network.md#direct-wireguard). |
| Native process | A worker with no usable container engine ran a locally approved profile and the hub rejected a name in place of the approved ID in the `859fcfd` network suite and black-box worker E2E check (using Tailscale and NetBird identity fixtures). | Run the default [network tests](../native/tests/network.rs). |
| Tart | On `f91e69b`, a pinned macOS 26.6.2 base booted on Apple Silicon. A second guest ran a scheduled shell job, returned output and was removed. No Xcode or SDK installation was exercised. | Run the [Apple Silicon guest test](architecture.md#how-we-test-the-abstractions). |
| Applications | On `859fcfd`, the downloaded macOS ARM64 hub and worker ran persistent T3, Pi and PostgreSQL. Checks covered shutdown, database persistence and [pairing](../native/tests/applications.rs). The hub checked the request origin, kept the T3 token out of the overview and disabled caching. Hosted and local Docker tests also shared on-demand PostgreSQL between two jobs. The second still read a row after the first was cancelled. Cancelling the last job removed the database and restored the budget. | Run the [application and Docker tests](architecture.md#how-we-test-the-abstractions). No external AI account is needed. |
| Change requests | On `f91e69b`, a private GitHub PR and self-managed GitLab MR each supplied an authenticated revision for a local workflow. The staged README checksum matched, the mount was read-only and the job had no provider tokens. A changed GitLab revision ran only after staging its archive. On `859fcfd`, both checks ran real Docker jobs with simulated provider CLIs. | Run the [authenticated checks](integrations.md#try-the-same-workflow-with-two-providers) and the [read-only archive example](integrations.md#test-files-from-a-private-change). |
| GitHub CI | On earlier builds, read-only Actions history scheduled zero jobs, and signed push and PR fixtures against a real disposable repository each produced one checkout job across duplicate deliveries and published the result. | Use [a private workflow](../SYNTAX.md#connect-a-trusted-repository). The rehearsal supplied signed events locally. Public ingress was not tested. |
| Actions listener | On `f91e69b`, GitHub assigned the job to the registered single-use runner after two hub and worker restarts. Hydra observed the busy runner, recorded success and released the slot. GitHub confirmed success on attempt one and removed the registration. A separate idle listener retired through the setup CLI. | Enable [one single-use slot](../README.md#github-options) for a trusted disposable repository. Run a harmless Linux workflow with `runs-on: [self-hosted, hydra, linux]`, confirm the GitHub conclusion and retire the listener. |
| Hosted overflow | On earlier builds, GitHub and Hydra both reported success for the original hosted run after two hub restarts. A second run from duplicate signed push deliveries checked out the pinned revision, ran the isolated shell and published success. A separate cancellation check also passed. | Install [the executor](../.github/workflows/hydra.yml) on a private test repository. Submit a one-core offline job without matching local capacity and check the GitHub conclusion and Hydra result. Repeat with a signed push that requires checkout. This consumes Actions minutes. |

### Direct WireGuard coverage

We tested v0.4.2 with a Linux Docker worker in each of these configurations. Each pair used a real tunnel on one physical machine. The manual checks require additional OS setup and run separately from CI.

| Hub | Worker | How the hub reads WireGuard |
| --- | --- | --- |
| Linux network namespace | Second Linux namespace in the same VM | Kernel WireGuard and `wg` in the disposable test VM |
| Apple Silicon macOS guest | Separate Linux ARM64 VM | `wireguard-go` on `utun` and a restricted read wrapper |
| Native Windows x64 | Linux x64 under WSL2 | WireGuard for Windows and the [restricted reader](network.md#restricted-windows-reader) installed separately from v0.4.2 |

Each pair ran two jobs on the same volume, verified the saved file and deleted the volume. Replacing the approved key at the same address denied access. After revocation and re-enrollment another job succeeded. See [host requirements](network.md#macos-and-windows) before using a desktop VPN client.

On Windows 10 x64, we installed the reader with Windows PowerShell 5.1 and ran the v0.4.2 hub as a non-admin user. The selected account completed 12 concurrent queries. A different account could not read the tunnel, and the selected user could not request private keys. Stopping the reader made the hub return HTTP 503 until the service restarted. A peer with an unapproved key received HTTP 403. We verified that uninstalling the reader removed its service and executable.

The [offline Windows test](../test/wireguard-reader.ps1) compiles the reader and checks that unsupported commands, an unavailable service and a pipe owned by an ordinary account return no identity data. It runs without a tunnel. To repeat the live check, use a disposable Windows host with a dedicated WireGuard tunnel and a second peer. Verify the two commands as the selected non-admin user, confirm another user cannot query the service and repeat the two-job volume check. Stop the service and confirm the reader fails, then restart it and verify access returns. Remove the service after testing.

### Direct WireGuard on Linux

The [tunnel test](../test/wireguard.py) needs a **disposable Linux VM** with kernel WireGuard, `wireguard-tools`, `iproute2`, Python 3, curl and Docker. Run it with a trusted Linux binary built from this checkout. The test uses root inside the VM to create two temporary network namespaces, keys, interfaces and a private link. Run production Hydra as an unprivileged account using the [read-only wrapper](network.md#linux-unprivileged-wg-wrapper).

```sh
cargo build --locked --manifest-path native/Cargo.toml
docker pull node:22.23.4-bookworm-slim
sudo python3 test/wireguard.py native/target/debug/hydra
```

The test deliberately makes the live peer table invalid and expects HTTP 503, then restores it. Key substitution and removal from the hub configuration must each return 403. A successful job after re-enrollment confirms recovery.

## Scope

These results cover trusted workloads on enrolled machines. Keep [the trust model](../SECURITY.md) and [upgrade order](../MIGRATION.md) in mind. Provider outages, a missing toolchain or queued jobs count as unverified coverage. Do not publish a release based on a queued run.
