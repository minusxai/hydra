# Upgrading and moving existing CI

## Upgrade order

Upgrade the hub, workers and relays together. The volume and service protocol changed. Mixing versions can leave commands without their intended files or services without a reservation.

1. Pause new submissions. Drain jobs and wait for pending stops to clear. If a device is offline, reconnect the original worker with its original Docker context and state directory so it can reconcile.
2. Stop workers and the hub. Back up service files, configuration and the [SQLite database](README.md#history-and-measurements). Back up Docker volumes separately on each node.
3. Install and start the new hub with the same working directory and data. Stage the matching client downloads. Upgrade each worker before reconnecting it. Keep its working directory, Docker context and data root. For manually installed macOS and Windows workers, include the [matching Linux relay](README.md#build-for-a-mixed-fleet).
4. Wait for fresh worker reports. Check the volume IDs, service readiness and available resources in the dashboard. Run the [two-job persistence check](README.md#start-on-one-computer) before restoring normal traffic.

For SQLite, use a fresh backup path in a private directory. With the hub stopped, replace `data/hydra.db` below with its configured `db` path.

```sh
sqlite3 -readonly data/hydra.db "VACUUM INTO 'before-upgrade.db';"
sqlite3 -readonly before-upgrade.db 'PRAGMA integrity_check;'
```

Expect a single `ok`. Keep the original backup untouched. Test recovery on a copy in an isolated directory with a matching copy of the configuration. Never point two hubs at the same workers. A database backup contains metadata and job history. Back up the volume files separately.

If a checkpoint contains an unreadable in-flight assignment, the hub stops startup and identifies the row without logging its contents. Keep the original database and worker state. Restore a consistent backup after confirming the affected processes have stopped. Dropping the row could let a second writer use the same volume.

## Volumes and services

The hub converts saved workspaces to volumes when reading existing data. Keep the original Docker volumes. Their IDs and files stay in place. The old workspace CPU and memory settings no longer reserve compute. Jobs and services each request their own resources.

| Old client request | Current request |
| --- | --- |
| `POST /api/workspaces` with CPU, RAM and disk | `POST /api/volumes` with `name`, `device` and `disk` in GiB |
| `POST /api/jobs` with `workspace` | Pass the same UUID as `volume`. Specify `cpu` and `ram` for the job or use the defaults of one core and 1 GiB |
| Read `state.workspaces` and the nested service | Read `state.volumes` and `state.services`. Match a persistent service to its storage using `service.volume` |

Existing Tailscale configurations keep working. For a manually managed T3 container, back up the work and home volumes and retire the container without deleting its volumes. Remove the old worker `dev` entry, restart the worker and use the [persistent service launcher](docs/integrations.md#run-a-persistent-service) on the same node. The T3 manifest reuses `hydra-dev-home`.

Existing `pair` commands keep working under **Pair service**. To show the application name and private link, add [`pairDisplay`](docs/integrations.md#pair-a-service). Hydra no longer guesses the application or token lifetime from the command.

## GitHub Actions runners

Before adding a second runner OS, update workflows that use `runs-on: [self-hosted, hydra]`. Add the intended OS label (`linux`, `macOS` or `windows`). Otherwise GitHub can assign an existing Linux job to a Mac or Windows runner.

Before draining a worker, run `hydra setup runner off` in the worker directory to stop replacement runners. Let busy jobs finish. After upgrading, [enable the runner](README.md#run-your-first-github-actions-job) again under the worker account with the intended OS, for example `hydra setup runner OWNER/REPO --os windows`. This prepares the runner version used by the new binary. On Windows, use a dedicated non-admin account and a non-elevated terminal. Verify the runner is idle in GitHub, then run the sample workflow before resuming normal traffic.

## Repository upgrades

Lane repositories run every lane on their first push to main after the upgrade, because no successful main commit is on record yet.

**Removed modes.** Hydra no longer accepts work from external receivers (`/api/lease`, `/api/allocate`), direct PR dispatch, main and nightly batches, or evaluation placement. Jobs of these kinds that are still open end as interrupted. The files `data/pr.json` and `data/evals.json`, the worker settings `readiness` and `prAdapter`, `mainAdapter` and the other per-kind adapter paths have no effect and can be deleted. Give such a repository a [workflow file](SYNTAX.md#connect-a-trusted-repository) instead, and turn off its old receiver and any GitHub job that waits for a Hydra placement label.

## Worker configuration

- **Interpreter for profiles.** If the scripts in `data/profiles.json` need an interpreter such as Node.js, set `adapterExecutable` in `config-worker.json` to its absolute path. Hydra puts it before each profile's arguments and adds its directory to the child PATH. For direct execution, omit this setting and use executable program paths. This setting is worker-wide.
- **Shared capacity lock.** A lane repository can share its machine with other programs through a lock. Set `capacityCommand` in its entry to an array containing the program path followed by its arguments, including any interpreter. The helper must print `ready` followed by a newline only once it holds the lock, then keep running until stdin closes. Release the lock and exit promptly on EOF. If busy, exit with code 2 before reporting ready. Hydra retries after two seconds. Other failures stop acquisition. Concurrent lanes of the same workflow share one helper until the last lane releases it.

## Rollout checks

Try a trusted PR, a busy or disconnected device, a cancelled run and a cold start. Compare actual coverage and elapsed time with hosted runs before relying on the result for main. Give tests isolated databases and the same service setup used in CI. Keep development volumes separate and count shared VM memory once.
