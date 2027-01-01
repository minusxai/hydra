# Core concepts

A build needs a machine, a command, sometimes a database, and somewhere to leave its output. Hydra describes those four things as a node, a job, a service and a volume.

## The four resources

| Resource | Example | What it reserves |
| --- | --- | --- |
| **Node** | The desktop in your office | Sets the CPU, memory and disk budget that Hydra can use on that machine. |
| **Job** | Run the test suite once | CPU, RAM and temporary disk while the command runs. |
| **Service** | PostgreSQL serving the test suite | Its own CPU and RAM while the application is reserved. |
| **Volume** | A directory of build artifacts | Disk on one node until the volume is removed. |

One **hub** keeps the queue and records reservations. A **worker** on each enrolled machine reports available resources and starts assigned work. Use [Tailscale, NetBird or direct WireGuard](network.md) to connect them privately (one provider per hub).

## Follow a job

Suppose your laptop and desktop are both enrolled. You want to build a package on the desktop and read the result tomorrow.

1. In **Volumes**, create a volume on the desktop. Wait until it is ready.
2. Submit a shell job using that volume. Run `echo hello > greeting`.
3. After the first job succeeds, submit another job with the same volume. Run `cat greeting`. You should see `hello`.

The volume stays on the desktop. Each job gets its own execution environment with the same files mounted at `/work`. The second job waits if the desktop is offline. Only one shell job uses a volume at a time.

When a worker loses contact after accepting a job, the hub may have no evidence that the process exited. Hydra keeps the reservation until it can establish what happened. See the [interactive state model](state-model.html) for cancellation, lost reports and recovery.

## Choose a service lifetime

| Lifetime | When to use it | When it stops |
| --- | --- | --- |
| Persistent | Keep T3, Pi or a database available between jobs. | An operator requests a stop. The attached volume survives. |
| On demand | Start a database for a test or an inference server for a workflow. | The last consumer finishes. Hydra releases capacity after teardown is confirmed. |

For a persistent service, [start it on the node that owns its volume](integrations.md#run-a-persistent-service). For on-demand services, [declare a dependency in the workflow](../SYNTAX.md#connect-a-service). With `reuse: true`, overlapping jobs within the same workflow can share a matching instance.

## Where integrations fit

An integration connects Hydra to another system. For example, the GitLab integration can look up an open merge request and submit a job at its exact revision. PostgreSQL is a service that job can use. The scheduler needs the service’s resource requirements and lifetime. It does not need to understand SQL.

With a self-hosted GitHub Actions runner, GitHub chooses the job and Hydra manages the local runner slot. With a Hydra workflow, the hub chooses the node. [Compare the integration options](integrations.md).

## Inspect the fleet

From an enrolled operator device, replace `HUB_IP` with your hub’s private address.

```sh
curl -fsS -H 'X-Hydra: 1' "http://HUB_IP:8787/api/resources"
```

The response includes the four resources, budgets and reported state. See [architecture and recovery](architecture.md) for the decisions behind them.
