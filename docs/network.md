# Private network enrollment

Hydra asks your local network client which enrolled device owns each address. Keep the hub private. Every peer you allow has operator access by default, including permission to run commands and delete volumes.

Choose one provider per hub. All its workers must use the same provider.

| Provider | What Hydra checks | Setup |
| --- | --- | --- |
| Tailscale (default) | Running daemon, enrolled node ID, untagged peer and expected numeric owner | [Standard setup](../README.md#start-on-one-computer) |
| NetBird | Management connection and controller URL, local hub key, enrolled peer public key and IPv4 address | [NetBird](#netbird) |
| Direct WireGuard (source build from `main`) | Dedicated OS interface with one private IPv4 address, local hub key, peer public key and unique private IPv4 `/32` `AllowedIPs` | [Direct WireGuard](#direct-wireguard) |

## NetBird

1. Connect the hub and client to NetBird. Run `netbird status --json` on each. Verify the local `publicKey`, `netbirdIp` and `management.url` on the devices themselves. Exchange **public** keys over a trusted channel. Use bare IPv4 addresses without the prefix length.
2. In a new private directory on the hub, run `hydra setup hub --provider netbird`. Review the generated `config-hub.json`. It pins the hub’s key under `devices.local.node` and the controller under `network.managementUrl`. Keep the `local` entry even on a dedicated hub. To host only the hub, leave its worker stopped.
3. On the hub run `hydra setup allow DEVICE_IP --key 'DEVICE_PUBLIC_KEY'`. Review the new device budget and role, then start or restart `hydra hub`. Restrict TCP 8787 to enrolled peers on the VPN.
4. On the client use a trusted binary or verify the dashboard’s download address against the hub’s NetBird identity **before** downloading. Run `hydra client install HUB_IP --provider netbird --key 'HUB_PUBLIC_KEY'`, then `hydra client status HUB_IP`. For a manual worker, use `hydra setup join HUB_IP --provider netbird --key 'HUB_PUBLIC_KEY'` followed by `hydra worker` in a dedicated directory.
5. Check that the worker appears in the dashboard. Run the [two-command volume check](../README.md#start-on-one-computer).

Replace the uppercase placeholders. Setup accepts `--cli PATH` for a nonstandard executable location. For a restricted manual worker set `"workerOnly": true` or `"inferenceOnly": true` on its hub device entry before starting the hub. These roles can report work but cannot use the dashboard or download an installer. Tailscale numeric owner fields (`owner`, `workerOwner`, `inferenceOwner`) do not apply to NetBird.

The hub accepts remote NetBird peers in the connected state. A worker can initiate a connection to an idle peer whose key and IP match. If a key or controller changes, verify it independently before changing the pins. Keep a backup of the original configuration.

## Direct WireGuard

Use this path if you already have a WireGuard tunnel between your machines. Hydra reads the public keys and addresses on that interface. You keep control of tunnel configuration, routes and firewall rules.

**Build from source on both machines.** The v0.4.1 downloads and installers predate this feature. From the repository root on `main`, run `cargo install --locked --path native`. Check that `hydra setup --help` lists `wireguard`. See [build prerequisites and Linux relay setup](../README.md#build-for-a-mixed-fleet) for mixed fleets. Workers need a Linux Docker engine.

**Platform coverage.** Linux is the tested setup. On macOS and Windows, check whether the local tunnel exposes the same interface name to the OS and to the WireGuard CLI. The Hydra account must be able to read the two public fields below without elevation. A VPN app alone may not expose them. If either check fails, use Tailscale or NetBird. Direct WireGuard has no live macOS or Windows validation yet.

### Requirements and host boundaries

Use a dedicated interface, such as `wg0`, with one unique IPv4 address from a private range (RFC 1918) or `100.64.0.0/10`. Configure one exact IPv4 `/32` in each peer’s `AllowedIPs`. Hydra rejects subnet routes, multiple addresses per peer and duplicates. Use a separate interface if your existing VPN routes a whole subnet.

| Machine | Example tunnel IP | Remote peer in WireGuard | Remote peer’s AllowedIPs |
| --- | --- | --- | --- |
| Hub | `10.8.0.1` | Worker public key | `10.8.0.2/32` |
| Worker | `10.8.0.2` | Hub public key | `10.8.0.1/32` |

Use the actual interface name on each host. It must start with an ASCII letter or digit, use only letters, digits, periods, underscores and hyphens, and fit in 63 characters. The names `all` and `interfaces` are reserved.

Route each peer through the tunnel. **Restrict TCP 8787 to the WireGuard interface and local hub access in your host firewall.** Hydra checks the source address selected by the OS. It relies on your firewall to block traffic arriving on other interfaces.

### Linux unprivileged `wg` wrapper

On Linux, `wg show` usually requires `CAP_NET_ADMIN` or root privileges. Instead of running Hydra privileged or granting wildcard `sudo` access to `wg` (which would expose `private-key` and `showconf` or allow modifying peers), install a narrowly restricted root-owned wrapper and an exact `sudoers` rule for your interface.

Check `command -v wg` first and substitute its exact path (commonly `/usr/bin/wg`), your interface name (`wg0`) and your non-root Hydra OS user (`HYDRA_USER`).

Create `/usr/local/bin/hydra-wg-read` owned by `root:root` with mode `0755`:

```sh
#!/bin/sh
set -eu
if [ "$#" -ne 3 ] || [ "$1" != "show" ] || [ "$2" != "wg0" ]; then
  exit 1
fi
case "$3" in
  public-key|allowed-ips)
    exec /usr/bin/sudo -n /usr/bin/wg show wg0 "$3"
    ;;
  *)
    exit 1
    ;;
esac
```

Add an exact `sudoers` drop-in with `sudo visudo -f /etc/sudoers.d/hydra-wg` (owned by `root:root`, mode `0440`):

```sudoers
HYDRA_USER ALL=(root) NOPASSWD: /usr/bin/wg show wg0 public-key, /usr/bin/wg show wg0 allowed-ips
```

Verify as `HYDRA_USER` that `/usr/local/bin/hydra-wg-read show wg0 public-key` and `/usr/local/bin/hydra-wg-read show wg0 allowed-ips` succeed without a password prompt, and that `/usr/local/bin/hydra-wg-read show wg0 private-key` fails. Use an absolute wrapper path for services. Start the tunnel before starting the hub or worker. For an outage, check both commands as the service account before restarting Hydra.

### Enroll hub and peers

The example uses the addresses above and the Linux wrapper. Substitute your tunnel addresses and actual local interface names. Omit `--cli /usr/local/bin/hydra-wg-read` wherever the Hydra account can already run the two read commands with `wg` on its PATH. Never copy private or preshared keys.

**On the hub**, start in an empty private directory. Replace `DEVICE_PUBLIC_KEY` with the public key you verified directly on the worker.

```sh
hydra setup hub --provider wireguard --interface wg0 --cli /usr/local/bin/hydra-wg-read
hydra setup allow 10.8.0.2 --key 'DEVICE_PUBLIC_KEY'
```

Review the new device’s budget and role in `config-hub.json`. Keep `devices.local.node` pinned to the hub’s public key. For a restricted manual worker set `"workerOnly": true` or `"inferenceOnly": true`. Then start `hydra hub`.

**On the worker**, replace `HUB_PUBLIC_KEY` with the public key verified on the hub. Choose one method.

For a manual worker in an empty private directory, run

```sh
hydra setup join 10.8.0.1 --provider wireguard --interface wg0 --key 'HUB_PUBLIC_KEY' --cli /usr/local/bin/hydra-wg-read
hydra worker
```

For automatic startup on an operator device, use the source-built client instead. Stage [matching binaries](../README.md#build-for-a-mixed-fleet) on the hub for any required Linux relay.

```sh
hydra client install 10.8.0.1 --provider wireguard --interface wg0 --key 'HUB_PUBLIC_KEY' --cli /usr/local/bin/hydra-wg-read
hydra client status
```

Open the dashboard at `http://10.8.0.1:8787` on the hub and run the [two-command volume check](../README.md#start-on-one-computer). The hub checks the public key for each request. To revoke a worker, remove its device entry and restart the hub. Before rotating keys, stop the affected processes, back up the configuration and verify the replacement keys directly on each host. Update the tunnel and the corresponding Hydra pins together.

## Limits

- **One provider per hub.** Do not mix Tailscale, NetBird and direct WireGuard settings in the same hub or worker configuration.
- **Tailscale-only features.** Tailscale Serve, Tailscale Funnel (`hydra setup webhook`, `hydra relay`) and the private dashboard alias (`hydra alias`) require Tailscale and are not available with NetBird or direct WireGuard.
- **Cross-device native services (`100.64.0.0/10`).** Native cross-device service endpoints (`native://llama`) still require addresses in `100.64.0.0/10` (CGNAT). Direct WireGuard tunnels using other RFC 1918 ranges cannot serve cross-device native endpoints.
- **Verification scope.** The [two-peer Linux test](verification.md#direct-wireguard-on-linux) uses a real kernel tunnel inside one disposable VM. Verify peer visibility, `AllowedIPs`, OS routes and firewall rules on your real network before relying on it.
