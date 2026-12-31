# Security

## Report a concern privately

Use **Security → Advisories → Report a vulnerability** on the repository. If private reporting is unavailable, contact a maintainer privately through a verified profile. Avoid public issues, pull requests or discussions until the concern has been addressed.

Include the output of `hydra --version` or a commit hash, your OS, VPN provider, affected component, expected behavior and a minimal reproduction. Remove credentials, personal host details, logs containing sensitive data and private repository contents.

## Before you deploy

Hydra is designed for trusted machines and trusted workloads. An operator can execute commands, read logs, manage services and delete volumes. A person who controls an enrolled worker can see the work assigned to it.

- **Restrict access.** Keep TCP 8787 private to enrolled peers. Verify each device and owner before enrollment. Configure [worker-only roles](INSTALL.md) for nodes that should only report and pull assignments. The hub checks VPN identity and rejects stale snapshots. For [NetBird](docs/network.md), verify the management URL and peer keys independently.
- **Review workloads.** Ordinary Linux shell jobs run in resource-limited, non-root containers with a read-only root filesystem, dropped capabilities and no network. Explicit mounts, service networking, native profiles, repository lanes and Actions runners have different access. Never send untrusted pull requests or external commands to these machines. Review the [integration boundaries](docs/integrations.md) before enabling automation.
- **Limit ingress.** Only the optional GitHub webhook listener needs public ingress. Follow the [signed webhook procedure](README.md#receive-signed-webhooks). Keep the dashboard, control API and client downloads private.
- **Protect local files.** Keep configuration, the worker directory, credentials, route files, logs and database backups accessible only to their owner. Never put secrets in YAML, command text or source control.
- **Upgrade together.** Follow the [upgrade order](MIGRATION.md#upgrade-order) for the hub, workers and Linux relays. Review [verification coverage](docs/verification.md) before relying on a release. The proofs cover specific decision rules. Operational controls also depend on the runtime, host OS and network.
