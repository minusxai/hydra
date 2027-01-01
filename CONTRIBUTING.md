# Contributing to Hydra

Contributions are welcome under the [MIT License](LICENSE). Keep source generic. Never commit personal configurations (`config-*.json`), local paths, databases (`*.db*`), credentials, logs or staged binaries (`bin/`).

For suspected security vulnerabilities, follow [SECURITY.md](SECURITY.md) instead of opening a public issue or pull request.

## Repository layout

| Path | Responsibility |
| --- | --- |
| `scheduler/src/` | Pure Rust decision kernel (scheduling, isolation, network ACLs, rollback, persistence) |
| `scheduler/proofs/` | Aeneas translation (`Scheduler.lean`) and Lean 4 theorems (`Safety.lean`, `Proofs/*.lean`) |
| `native/src/` | Rust CLI, hub, worker, packaged client installer, executors, private-network identity, SQLite history and integrations |
| `apps/dashboard/` | Single-page dashboard (`index.html`, `styles.css`, `app.js`), embedded into `hydra` at compile time |
| `apps/dev/` | Optional persistent service manifests and Dockerfiles (`T3`, `Pi`, `PostgreSQL`) |
| `scripts/` | Build, client staging, headless dashboard tests, offline CI image and state-model sync |
| `docs/` | Architecture, integrations, private network enrollment and offline `state-model.html` |

See [docs/architecture.md](docs/architecture.md) for boundaries, recovery rules and the adapter test matrix.

## Local checks

Install a current stable Rust toolchain, Git and Chrome or Chromium. Set `CHROME_BIN` if the browser is outside its usual locations. Run from the repository root.

```sh
cargo fmt --manifest-path scheduler/Cargo.toml --check
cargo fmt --manifest-path native/Cargo.toml --check
cargo test --locked --manifest-path scheduler/Cargo.toml
cargo test --locked --manifest-path native/Cargo.toml
cargo clippy --locked --manifest-path scheduler/Cargo.toml --all-targets -- -D warnings
cargo clippy --locked --manifest-path native/Cargo.toml --all-targets -- -D warnings
scripts/test-dashboard.sh
```

The default tests use temporary directories and loopback identities. Keep test data away from live configuration, login services, containers and private-network settings. The browser tests run the actual dashboard and static site offline.

Public pull requests run the [hosted checks](.github/workflows/public.yml) on GitHub. These include a check of the recorded proof input hashes. Changes to the scheduler still require the full proof build below. Keep external contributions off private workers.

## Checks for specific changes

| Change | What to run |
| --- | --- |
| Scheduler | Follow the [proof instructions](README.md#verifying-scheduler-changes). Review the translated Rust diff and verify again without `--write`. The native suite also checks input hashes. |
| Guides and linked Markdown | [Rebuild the guides](docs/release.md#maintain-the-guides) with `scripts/update-docs.py`, run `python3 test/docs.py` and commit the regenerated pages and index. |
| Documented Rust types | Run `python3 scripts/update-state-model.py`. Comment every field and update the interactive examples if behavior changed. |
| Dashboard | Rebuild `hydra` to check the embedded assets on a live hub. |
| Adapters | Run the [isolated runtime checks](docs/architecture.md#how-we-test-the-abstractions) and [provider tests](docs/integrations.md#try-the-same-workflow-with-two-providers) for the affected integrations. Each implementation should pass the same checks as its peers. |
| Windows processes | Run the native tests on Windows to exercise the job object monitor. The CI workflow also runs these checks. |
| Packaging | Use the [release rehearsal](docs/release.md) with a fresh staging directory. |

Keep pure decisions in `scheduler/src/` and operating system, network and runtime calls in `native/src/`. Update the operator and upgrade guides for changes to the CLI, configuration or API.
