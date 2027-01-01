# How Hydra places and stops work

A private hub owns the queue and durable state. Each worker pulls its assignments. For the smallest job, an enrolled operator can send `{"command":"echo hello"}` to `POST /api/jobs`. It defaults to one core and 1 GiB RAM. Use the dashboard for interactive work. API requests need the `X-Hydra: 1` header and an enrolled operator identity.

Explore [the interactive state machine and Rust types](https://minusxai.github.io/hydra/state-model.html) or open [the offline copy](state-model.html) from a checkout. Choose a scenario and step through the reports, or follow a field into its type. The page works offline.

## Four resources

`GET /api/resources` projects current inventory and recent jobs without command text, logs, grants, endpoint credentials or cancellation tickets.

| Resource | Question it answers | Key fields |
| --- | --- | --- |
| Node | Where can work run? | `id`, `online`, `seen`, `budget`, `available`, `executors`, `pendingStops` |
| Job | What should run and what happened? | `id`, `node`, `volume`, `status`, `desired`, `observed`, `execution`, `stopPending` |
| Service | What process stays available? | `id`, `name`, `node`, `cpu`, `ram`, `lifetime`, `status`, `reserved` |
| Volume | Where do files survive? | `id`, `name`, `node`, `status`, `disk` |

A volume reserves disk on one node. Create one with `POST /api/volumes` and a body such as `{"name":"build","device":"node-1","disk":1}`. After provisioning, send `{"command":"make","volume":"<uuid>"}` to `POST /api/jobs`. The command requests its own CPU and RAM, defaults to one core and 1 GiB, and runs on the owner. Only one shell job at a time may use the volume. Ending that job leaves the files in place.

### Service lifetime

Every service has one lifetime, a current status and a separate `reserved` flag. A status of `unavailable` can mean a worker stopped reporting while it still holds resources. The hub never treats silence as proof of removal.

| Lifetime | Start | Release |
| --- | --- | --- |
| `persistent` | An operator [creates an instance](integrations.md#run-a-persistent-service) on its volume’s node. The worker waits for a committed grant for that exact container ID. | The operator stops the service. The hub releases its reservation when a complete worker inventory confirms removal. The volume survives. |
| `onDemand` | A workflow requests a managed dependency. Matching jobs can share one instance. | The last consumer leaving requests teardown. Once offered, the instance holds capacity until the worker confirms cleanup. |

Persistent services expose a `volume` ID. On-demand services expose a `consumers` count. A persistent process is ready when Docker reports it running. An on-demand endpoint must pass the hub’s validation. Each application can have additional health checks. Job-local Docker sidecars run inside the job's own lifetime and budget.

### What is stored

The hub stores [jobs](../native/src/job.rs), [volumes](../native/src/fleet/state.rs), [persistent reservations](../native/src/fleet/persistent.rs) and [internal leases](../native/src/fleet/lease.rs). The [inventory](../native/src/fleet/resources.rs) combines them with fresh worker reports. The worker refreshes live execution evidence, service usage and authenticated endpoints after restart.

Upgrade the hub and workers together. Back up the stopped hub’s database first. A [one-way import](../native/src/fleet/upgrade.rs) preserves old volume IDs, files and job references, drops bundled compute budgets and holds existing service reservations until the owner reports a complete inventory. Clients must use `/api/volumes` and the job field `volume`.

| Job field | Responsibility |
| --- | --- |
| `spec` | Command, workflow dependencies, resource requests, services, mounts and timeout |
| `source` | Repository, revision and event metadata |
| `placement` | Selected device, CPU limit, leases and rejected devices |
| `state` | Status, timestamps, delivery, preparation, execution ticket and stop reason |
| `output` | Exit code, log, telemetry, cache results and scheduler learning |
| `listener` | Identity, activity and retirement of an optional single-use listener |
| `other` | Extension fields retained on round-trip, including [GitHub dispatch metadata](../native/src/github/hosted.rs) |

`JobSpec` groups workflow dependencies in `WorkflowStep`, resource requests in `Budget`, placement rules in `Constraints` and runtime inputs in `Environment`. A remote placement carries a provider ID. A local node with the same name cannot claim the job.

| Rust field | Stored key | Meaning |
| --- | --- | --- |
| `JobSpec.volume_id` | `volume` | Mount this volume on its owning node. Omit for scratch storage. |
| `JobSpec.profile` | `profile` | Digest of a worker-approved command profile. The worker checks its local definition before running it. |
| `Budget.service_cpu` | `serviceCount` | CPU cores reserved by container services. |
| `Constraints.arch` | `arch` | CPU target. A nested `requires.arch` alone also works. The two values must agree if both are present. |
| `Placement.execution_arch` | `executionArch` | Architecture chosen for this workflow step. |

The ID types keep the original strings on the wire. Workflow mount specifications in `Environment.volumes` refer to configured named paths and have a separate lifetime from a shell job’s reserved volume.

Two legacy names can be misleading. The stored `started` field means `state.placed_at`. The stored `observed` boolean means `output.learned`. The public inventory computes its own `observed` enum from execution evidence.

## What a node advertises

A Mac can run an ARM64 guest and an x64 Linux container. Combining both into a list of features would let the scheduler invent a Linux executor with Xcode. Each executor has its own capabilities and a separate readiness signal.

```json
{
  "budget": {"cpu": 4, "ram": 8, "disk": 40},
  "available": {"cpu": 2, "ram": 5, "disk": 30},
  "executors": [
    {"capabilities": {"backend": "container", "os": "linux", "arch": "x64"}, "ready": false},
    {"capabilities": {"backend": "guest", "os": "macos", "arch": "arm64", "xcode": "26.6"}, "ready": true}
  ]
}
```

- **Capabilities** describe the target. Container probes can include `cudaGib` for a CUDA-capable engine. Host execution is limited to approved profiles and repository lanes.
- **Readiness** reflects the heartbeat and runtime health. Budget and available capacity belong to the node. A guest or container probe with a missing or unrecognized CPU architecture cannot satisfy a placement request. Older workers that omit the entire container probe use the host architecture. A probe does not promise free resources or grant access.
- **Requirements** select a backend and any requested architecture, minimum Xcode or GPU memory. Placement separately checks grants, free resources, dependency completion, services, mounted volumes and affinity.
- **Workload fingerprint** is the history lookup key. It hashes the workload, requirements, services, device ID and execution architecture. Two comparable builds on the same node can share a duration estimate. Changing the command or device changes the key. A fresh runtime probe has no role in assigning an execution ID.

## State and recovery

The [job status](../native/src/job.rs), desired action and observed execution answer different questions. A typical ticketed workflow job passes through these states. The last two rows show a timeout with an unreachable worker.

| Event | Status | Desired | Observed | Stop pending |
| --- | --- | --- | --- | --- |
| Waiting for a dependency | Queued | Run | Queued | No |
| Capacity reserved | Running | Run | Assigned | No |
| Current ticket acknowledged | Running | Run | Acknowledged | No |
| Worker confirms a live process on the current ticket | Running | Run | Running | No |
| Worker disconnects and the heartbeat expires | Running | Run | Unknown | No |
| Deadline passes while the worker remains unavailable | Failed | Stop | Unknown | Yes |
| Worker reconnects and confirms termination | Failed | Stop | Exited | No |

A worker heartbeat without current running evidence clears the live flag. A previous acknowledgement can remain valid. The hub never stores that live flag in SQLite.

Hosted jobs have no worker ticket. Their observation stays `Unknown` while the provider is processing the job. A verified completed run establishes `Exited` even without a process exit code. An interrupted lookup alone leaves the observation `Unknown`.

The [scheduler](../scheduler/src/lib.rs) skips a dependent job when a prerequisite fails. A clean exit succeeds, a nonzero exit fails and an executor error interrupts the job. A user cancellation before workflow delivery ends as `Cancelled` with `NeverStarted`. Once delivered, cancellation requests a stop via `Cancelling`. A timeout counts as a failure. A lost required service interrupts the job.

A failed Docker probe cannot prove a container stopped. Hydra retains reservations for delivered jobs and dependent services, including CPU and memory, until it can reconcile them. Exclusive work must wait.

A node becomes unavailable for placement after 30 seconds without a healthy heartbeat. Even with fresh node heartbeats, 90 seconds without a first or subsequent ticket acknowledgement makes that execution's observation `Unknown`. Neither observation alone authorizes replay.

### Delivery and recovery

| Event | Hub action |
| --- | --- |
| Placement | Reserve resources. Undelivered work can move if eligibility changes. |
| First delivery to a version 1 worker | Commit an execution UUID and revision 0 before returning the offer. |
| Worker reports progress | Check the enrolled node, execution ID and revision. Advance the revision and return the current ticket. Acknowledgement alone does not prove the process started. |
| Response lost or replayed | Ignore stale observations and their telemetry. The next offer carries the current ticket. |
| Worker reconnects | Reconcile the existing container or marker. Recoverable preflight refusal can requeue before preparation. A delivered job is never automatically replayed solely because its worker vanished. |
| Cancellation or timeout | Request a stop. If the job must end while the worker is unreachable, checkpoint a stop-only assignment and withhold the node from new work. This survives history trimming. |
| Terminal acknowledgement | Retire the matching stop and permit placement again. A late exit cannot overwrite the workflow outcome. |

Ticket negotiation uses `executionVersion: 1` on worker reports. Legacy workers retain their old behavior until upgraded. Docker names, local markers and provider dispatch nonces remain necessary. A ticket orders observations and cannot guarantee exactly-once external effects. Run one worker per state directory. Keep its markers and original runtime configuration through recovery. A pending guest stop waits for confirmation from that runtime before the node can take new work.

## How we test the abstractions

An adapter should pass the same checks as its peers. This table distinguishes a second implementation from a test double.

| Boundary | Implementations exercised | Shared checks and limits |
| --- | --- | --- |
| [Job execution](../native/src/worker/executor/tests.rs) | Docker, Tart, approved host | Reject jobs for the wrong executor, recover existing assignments, cancel and clean up. Fault tests simulate CLI failures. The optional Tart test boots a real guest. |
| [Network identity](../native/tests/network.rs) | Tailscale, NetBird, direct WireGuard | Loopback tests cover operator and worker-only access with Tailscale and NetBird fixtures. The [WireGuard test](verification.md#direct-wireguard-on-linux) checks key changes and recovery over a real tunnel. |
| [Change requests](../native/src/integrations.rs) | GitHub PR, GitLab MR | Check project identity, privacy, request number, source, destination and revision. Run the [live change tests](integrations.md#try-the-same-workflow-with-two-providers) against private test projects. |
| [Persistent services](integrations.md#run-a-persistent-service) | T3, Pi, PostgreSQL | The same launcher accepts each application manifest. The Docker test checks the budget and file retention using a disposable service. The [application tests](../native/tests/applications.rs) exercise real containers, readiness and stop. |
| [Overflow](../native/src/fleet/regressions/capacity.rs) | GitHub-hosted Actions, simulated ARM64 provider | Check architecture, slot limits and loss of local capacity. Only GitHub has a production dispatch adapter. |
| [External job assignment](../native/src/worker/listener.rs) | GitHub Actions self-hosted runner | Test listener registration, health and retirement. GitLab runner assignment is not implemented. |

Run the [standard checks](../README.md#development) first. For the Docker tests use an isolated context with the default worker image, `redis:7-alpine`, `postgres:17-alpine` and the Actions runner image pinned in [worker.rs](../native/src/worker.rs). Set `HYDRA_TEST_DOCKER` to that context and `HYDRA_TEST_RELAY` to the absolute path of the matching Linux Hydra executable. The listener test needs outbound connectivity.

```sh
cargo test --locked --manifest-path native/Cargo.toml --lib --test network --test applications docker_ -- --ignored --test-threads=1
# Builds the three application images. Requires outbound access.
cargo test --locked --manifest-path native/Cargo.toml --test applications persistent_t3_pi_and_postgres_end_to_end -- --ignored --test-threads=1
```

On Apple Silicon, prepare an isolated, [pinned macOS base](../INSTALL.md) with GitHub CLI available. Allow space for the large base and its clones. Keep the isolated Docker context selected through `HYDRA_TEST_DOCKER`. Run from the checkout. The temporary file holds the local VM configuration.

```sh
export HYDRA_TEST_TART="$(mktemp)"
hydra tart-setup > "$HYDRA_TEST_TART"
cargo test --locked --manifest-path native/Cargo.toml --test network macos_job_runs_in_a_fresh_tart_guest -- --ignored
```

The test checks capability discovery, scheduling, guest execution and the terminal report. Setup retains the local base for subsequent jobs. The test does not require Xcode or acceptance of an SDK license.

## Where to make changes

After changing a documented type, run `python3 scripts/update-state-model.py` from the repository root to refresh the offline reference. The script checks field comments. Two [replay tests](../native/src/fleet/regressions/handbook.rs) compare the published job and service snapshots against real fleet transitions. Review the explanations separately when behavior changes.

| Boundary | Responsibility |
| --- | --- |
| [Decision kernel](../scheduler/src) | Pure Rust rules for admission, ranking, transitions and retry safety |
| [Fleet](../native/src/fleet) | Match requirements, reserve capacity, assemble offers and reconcile observations |
| [Worker executors](../native/src/worker/executor.rs) | Recover, reconcile, cancel and clean up Docker, Tart or an approved host assignment |
| [Network identity](../native/src/network/identity.rs) | Translate private-network identity (Tailscale, NetBird or direct WireGuard) into verified peers |
| [Integrations](integrations.md) | Translate provider inputs or supply optional capacity |
| [SQLite history](../native/src/history) | Store checkpoints, archive outcomes and learn from eligible executions |

### What Lean checks across reports

[The history proofs](../scheduler/proofs/Proofs/Distributed.lean) apply the [extracted Rust decisions](../scheduler/src/distributed.rs) repeatedly to any finite list of reports, including duplicates and out-of-order delivery.

- **One execution ticket.** Each accepted progress report increments its revision. Older revisions stay invalid, completion is accepted at most once and every later report is ignored. For example, after revision 0 advances to 1, a delayed exit for revision 0 cannot close the job.
- **Two interleaved tickets.** Suppose the hub restores both revisions and remembers which tickets are closed. Processing reports before and after that checkpoint gives the same decisions as an uninterrupted run. Each ticket advances independently and can finish at most once. Reports classified as belonging to neither ticket have no effect.
- **One volume between operator actions.** Worker reports alone cannot start deletion. Only a volume already marked for deletion can be removed, at most once. A later report cannot recreate it.

Lean models the updates made by [the ticket handler](../native/src/execution.rs) and [the volume handler](../native/src/fleet/state.rs). It assumes the caller matched the right object and applies each decision in order. The proof assumes faithful restoration of the checkpoint. It does not prove SQLite durability or guarantee that a command physically ran once.

The [Rust recovery test](../native/src/fleet/execution_tests.rs) closes and reopens a real SQLite hub three times. Two jobs fill a node while a third waits for capacity. The test swaps tickets, replays old and future revisions and repeats completions. It checks the saved logs and exit codes, remaining CPU, RAM and disk, and when the third job starts. [Network and recovery tests](../native/tests/network.rs) exercise identity checks, database restarts and runtime failures. [Rebuild the proofs](../README.md#verifying-scheduler-changes) to check the translation and audit its dependencies.
