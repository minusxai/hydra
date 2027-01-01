# Private network enrollment

Hydra asks your local network client which enrolled device owns each address. Keep the hub private. Every peer you allow has operator access by default, including permission to run commands and delete volumes.

Choose one provider per hub. All its workers must use the same provider.

| Provider | What Hydra checks | Setup |
| --- | --- | --- |
| Tailscale (default) | Running daemon, enrolled node ID, untagged peer and expected numeric owner | [Standard setup](../README.md#start-on-one-computer) |
| NetBird | Management connection and controller URL, local hub key, enrolled peer public key and IPv4 address | [NetBird](#netbird) |
| Direct WireGuard | Dedicated OS interface with one private IPv4 address, local hub key, peer public key and unique private IPv4 `/32` `AllowedIPs` | [Direct WireGuard](#direct-wireguard) |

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

**Install Hydra v0.4.2 or later on both machines.** Use the [public installers](../README.md#install-hydra) or [verified release downloads](../INSTALL.md#verify-a-manual-download) (`v0.4.1` predates direct WireGuard), and check that `hydra setup --help` lists `wireguard`. For mixed fleets serving managed clients, extract the matching client bundle’s `bin/` directory beside `config-hub.json` (or see [build prerequisites and Linux relay setup](../README.md#build-for-a-mixed-fleet) for source builds). Workers need a Linux Docker engine.

**Check access before enrolling.** The same interface name must work in the OS and the WireGuard CLI on that machine. Run the following as the account that will run Hydra. Replace `wg0` with the local interface and `wg` with your restricted reader if needed.

```sh
wg show wg0 public-key
wg show wg0 allowed-ips
```

Compare the first result with the machine’s public key. The second must list one unique private IPv4 `/32` per peer. Hydra reads these fields throughout operation, so the commands must work without prompts after a restart. If you cannot provide this access safely, use Tailscale or NetBird.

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

### macOS and Windows

**macOS.** With `wireguard-go`, use the actual `utun` device (for example, `utun3`). Check `ifconfig utun3` for the tunnel address. If the control socket requires root, adapt the [Linux wrapper](#linux-unprivileged-wg-wrapper) to the exact interface and trusted absolute path to `wg`. Both the wrapper and the `wg` executable authorized by `sudoers` must be root-controlled, including their parent directories. Do not grant passwordless execution of a Homebrew binary the Hydra account can replace. Recheck the name after a restart. A VPN app that hides the WireGuard control socket cannot supply these queries.

If peers can open the dashboard but the Mac hosting it cannot, check `route -n get 10.8.0.1` using the Mac’s own tunnel address. In our test the Mac sent its own traffic into `utun`. Routing only its own address through loopback restored local access. Keep the worker’s address routed through the tunnel and verify it with `route -n get 10.8.0.2`.

**Windows.** Find the adapter name with `Get-NetAdapter`. Use a name without spaces. Check the two `wg.exe` commands in an **unelevated** PowerShell session as the account that runs Hydra. If Windows denies access, use the optional reader below. Keep Hydra itself unprivileged.

### Restricted Windows reader

For WireGuard for Windows on x64, the repository includes an optional [installer](../scripts/wireguard-windows/install.ps1) and [reader source](../scripts/wireguard-windows/Reader.cs) compatible with Hydra v0.4.2 or later. The standard installer leaves this service out. Use it only on a machine that needs it.

1. Start the dedicated tunnel in WireGuard for Windows. Choose one enabled local account for Hydra. Verify it has no administrator privileges. The installer checks that the account is enabled, but does not check its group memberships.
2. Review both files in a trusted checkout of `main`. The v0.4.2 release archives predate the reader. Use a checkout only administrators can modify and follow your local script execution policy. In **elevated 64-bit Windows PowerShell 5.1**, run the following from the repository root. Replace `wg0` and `hydrauser` with the exact tunnel and account names.

```powershell
.\scripts\wireguard-windows\install.ps1 -Interface wg0 -Account "$env:COMPUTERNAME\hydrauser"
```

The installer uses the built-in .NET Framework compiler. It registers one automatic LocalSystem service named `HydraWireGuardReader`. Its local named pipe permits the selected account to read two public fields on one tunnel. The service runs the installed WireGuard CLI for each request. It does not create tunnels, configure the firewall or grant administrator rights to the user.

In an **unelevated** PowerShell session as the selected user, verify both queries. For a new hub, run the last command from an empty private hub directory.

```powershell
$reader = "$env:ProgramFiles\Hydra WireGuard Reader\hydra-wg-read.exe"
& $reader show wg0 public-key
if ($LASTEXITCODE) { throw 'Cannot read the tunnel public key.' }
& $reader show wg0 allowed-ips
if ($LASTEXITCODE) { throw 'Cannot read peer routes.' }
hydra setup hub --provider wireguard --interface wg0 --cli $reader
```

An empty route list is normal before adding the first peer. For a worker, use `--cli $reader` instead of the Linux path in the enrollment commands below. If the reader stops, Hydra cannot verify the tunnel. Check `Get-Service HydraWireGuardReader` and the two queries as the intended user.

To remove or replace the reader, stop the affected Hydra processes. From the same elevated shell in the checkout, run the following. Reinstall to change the account or tunnel, then review the pinned settings before restarting Hydra.

```powershell
.\scripts\wireguard-windows\install.ps1 -Uninstall
```

### Custom readers

Pass an absolute path to an executable (`.exe` on Windows). Hydra calls it directly with three arguments. Limit access to the Hydra account and the approved interface. Return live `wg` output on stdout without headings or diagnostics.

| Arguments | Expected output |
| --- | --- |
| `show NAME public-key` | One base64 public key for the local interface |
| `show NAME allowed-ips` | One line per peer with its public key, a tab and its IPv4 `/32` |

On failure, return a nonzero exit status. Never serve stale results. The hub allows four seconds for both queries together.

### Enroll hub and peers

The example uses the addresses above and the Linux wrapper. Substitute your tunnel addresses and actual local interface names. For unattended use, pass an absolute `--cli` path even when using `wg` directly. Omit the flag only if `wg` works on the service’s `PATH`. Never copy private or preshared keys.

**On the hub**, start in an empty private directory. Replace `DEVICE_PUBLIC_KEY` with the public key you verified directly on the worker.

```sh
hydra setup hub --provider wireguard --interface wg0 --cli /usr/local/bin/hydra-wg-read
hydra setup allow 10.8.0.2 --key 'DEVICE_PUBLIC_KEY'
```

Review the new device’s budget and role in `config-hub.json`. Keep `devices.local.node` pinned to the hub’s public key. For a restricted manual worker set `"workerOnly": true` or `"inferenceOnly": true`. Start the tunnel and reader first, then run `hydra hub` in the same directory as `config-hub.json`. Return to this directory for future `hydra setup allow` commands.

**On the worker**, replace `HUB_PUBLIC_KEY` with the public key verified on the hub. Choose one method.

For a manual worker in an empty private directory, run

```sh
hydra setup join 10.8.0.1 --provider wireguard --interface wg0 --key 'HUB_PUBLIC_KEY' --cli /usr/local/bin/hydra-wg-read
hydra worker
```

For automatic startup on an operator device, install the managed client instead. Stage the [matching `v0.4.2`+ client bundle](../INSTALL.md#verify-a-manual-download) (or [source build](../README.md#build-for-a-mixed-fleet)) on the hub for any required Linux relay.

```sh
hydra client install 10.8.0.1 --provider wireguard --interface wg0 --key 'HUB_PUBLIC_KEY' --cli /usr/local/bin/hydra-wg-read
hydra client status
```

Managed workers start through the user’s service manager. Windows uses an interactive, limited task. Check that the tunnel, reader and Docker are available to that user at startup. For a manual worker, run `hydra client status` with the hub IP and the same flags used for `setup join`.

Open the dashboard at `http://10.8.0.1:8787` on the hub and run the [two-command volume check](../README.md#start-on-one-computer). The hub checks the public key for each request. To revoke a worker, remove its device entry and restart the hub. Before rotating keys, stop the affected processes, back up the configuration and verify the replacement keys directly on each host. Update the tunnel and the corresponding Hydra pins together. A managed client rejects a different interface, reader path or hub key on reinstall. Stop the login service and back up `~/.hydra/client/config-worker.json` (`%USERPROFILE%\.hydra\client\config-worker.json` on Windows). Update the verified `network.interface`, `network.cli` or `node` as needed before restarting and checking status.

## Limits

- **One provider per hub.** Do not mix Tailscale, NetBird and direct WireGuard settings in the same hub or worker configuration.
- **Tailscale-only features.** Tailscale Serve, Tailscale Funnel (`hydra setup webhook`, `hydra relay`) and the private dashboard alias (`hydra alias`) require Tailscale and are not available with NetBird or direct WireGuard.
- **Cross-device native services (`100.64.0.0/10`).** Native cross-device service endpoints (`native://llama`) still require addresses in `100.64.0.0/10` (CGNAT). Direct WireGuard tunnels using other RFC 1918 ranges cannot serve cross-device native endpoints.
- **Verification scope.** See the [tested WireGuard configurations](verification.md#direct-wireguard-coverage). Confirm peer visibility, routes and firewall rules on your network.
