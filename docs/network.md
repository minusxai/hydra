# Private network enrollment

Hydra uses the address and identity reported by your local VPN client. Keep the hub private. Every peer you allow has operator access by default, including permission to run commands and delete volumes.

| Provider | What Hydra checks | Setup |
| --- | --- | --- |
| Tailscale (default) | Running daemon, enrolled node ID, untagged peer and expected numeric owner | [Standard setup](../README.md#start-on-one-computer) |
| NetBird | Management connection and controller URL, local hub key, enrolled peer public key and IPv4 address | Follow the steps below |

## NetBird

1. Connect the hub and client to NetBird. Run `netbird status --json` on each. Verify the local `publicKey`, `netbirdIp` and `management.url` on the devices themselves. Exchange **public** keys over a trusted channel. Use bare IPv4 addresses without the prefix length.
2. In a new private directory on the hub, run `hydra setup hub --provider netbird`. Review the generated `config-hub.json`. It pins the hub’s key under `devices.local.node` and the controller under `network.managementUrl`. Keep the `local` entry even on a dedicated hub. To host only the hub, leave its worker stopped.
3. On the hub run `hydra setup allow DEVICE_IP --key 'DEVICE_PUBLIC_KEY'`. Review the new device budget and role, then start or restart `hydra hub`. Restrict TCP 8787 to enrolled peers on the VPN.
4. On the client use a trusted binary or verify the dashboard's download address against the hub's NetBird identity **before** downloading. Run `hydra client install HUB_IP --provider netbird --key 'HUB_PUBLIC_KEY'`, then `hydra client status HUB_IP`. For a manual worker, use `hydra setup join HUB_IP --provider netbird --key 'HUB_PUBLIC_KEY'` followed by `hydra worker` in a dedicated directory.
5. Check that the worker appears in the dashboard. Run the [two-command volume check](../README.md#start-on-one-computer).

Replace the uppercase placeholders. Setup accepts `--cli PATH` for a nonstandard executable location. For a restricted manual worker set `"workerOnly": true` or `"inferenceOnly": true` on its hub device entry before starting the hub. These roles can report work but cannot use the dashboard or download an installer. Tailscale owner IDs do not apply to NetBird.

The hub accepts remote NetBird peers in the connected state. A worker can initiate a connection to an idle peer whose key and IP match. If a key or controller changes, verify it independently before changing the pins. Keep a backup of the original configuration.

## Limits

A hub uses one provider. Tailscale Serve, Funnel and the private alias retain their Tailscale requirements. Native cross-device service endpoints still require addresses in `100.64.0.0/10`. The test suite exercises both providers using local CLI responses. Check a real network’s peer visibility and ACLs before relying on it.
