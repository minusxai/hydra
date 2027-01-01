# Releasing Hydra

A release contains one executable for each target, the MIT license, a complete client bundle and a SHA-256 checksum list. Match the hub, workers and Linux relays to the same release. Read [the upgrade and recovery procedure](../MIGRATION.md#upgrade-order) before replacing a running installation.

## Validate without publishing

Once [the release workflow](../.github/workflows/release.yml) is on the default branch, run **Release** manually in GitHub Actions. Select the branch you intend to release. It runs the [cross-platform release checks](../.github/workflows/ci.yml), builds and runs all five executables and uploads a workflow artifact named `hydra-release`. Branch rehearsals skip release attestations and publication. A manual run on a tag skips the build. GitHub runner availability and the repository's Actions billing policy apply.

On a public repository, [pull requests and pushes to main](../.github/workflows/public.yml) use GitHub-hosted runners with read-only repository access. The public workflow calls the same checks as the release workflow and cannot publish. A private installation can use [Hydra CI](../README.md#running-this-repository-on-hydra) for routine checks on trusted code. Windows tests and builds use the same static CRT setting from [Cargo configuration](../.cargo/config.toml).

| Target | Build environment | Individual package |
| --- | --- | --- |
| `linux-x64` | x64 Debian Bookworm container | tar.gz |
| `linux-arm64` | ARM64 Debian Bookworm container | tar.gz |
| `darwin-arm64` | Apple Silicon macOS | tar.gz |
| `darwin-x64` | Intel macOS | tar.gz |
| `win32-x64` | Windows x64 with the MSVC runtime linked statically | zip |

Both Linux builds also run as relays inside the standard job image. A newer host libc can make a Linux binary unusable there. The workflow builds against Bookworm and runs the resulting executable inside the job image before packaging.

For a local rehearsal, follow the [mixed fleet build instructions](../README.md#build-for-a-mixed-fleet). In the same shell, use the resulting `$stage/bin` directory. The packager needs Bash, `file`, `objdump` with x64 PE support (LLVM or MinGW binutils on ARM64 Linux), GNU tar or bsdtar, `zip`, `unzip` and `sha256sum`. It rejects missing executables, unexpected architectures, Windows DLLs or external VC++ and MinGW runtime dependencies, and an existing output directory. It compares each packaged binary and license against its input, including the combined bundle.

```sh
scripts/package-release.sh "${stage:?Run the mixed fleet build first}/bin" "$stage/dist"
(cd "$stage/dist" && sha256sum -c SHA256SUMS.txt)
```

The macOS and Windows release jobs use the native build script to remap the build account’s home directory in Rust source locations. Before upload, each build job rejects an executable containing the literal home path. Custom `RUSTFLAGS` or `CARGO_ENCODED_RUSTFLAGS` can override Cargo’s target flags, including path remapping and static CRT selection. Use a clean environment for release builds. Check the final binaries for local paths before sharing them, especially when dependency caches live outside the home directory.

## Configure signing once

Enable immutable releases and restrict creation, updates and deletion of `v*` tags to release maintainers. GitHub Actions signs provenance through Sigstore using its short-lived workflow identity. Only the packaging job needs permission to mint an OIDC token and write attestations. The publisher checks the exact tag, commit and workflow before publishing. No long-lived signing key is required.

This signature authenticates the build and its outputs. It does not provide macOS Developer ID signing, Apple notarization or Windows Authenticode. Follow your OS security policy.

## Publish and install

1. Update the version in `native/Cargo.toml` and its lockfile together. Run a branch rehearsal. Review the [validation matrix](verification.md), live checks, [proof build](../README.md#verifying-scheduler-changes) and a backup restore for the revision you intend to ship.
2. Tag the reviewed tip of main with `v` followed by the exact version. A hyphen marks a prerelease. A tag push runs the checks again. A single preflight check requires a matching version at the tip of main before building.
3. The workflow signs provenance for all five executables, the five individual archives, the client bundle and the checksum list.
4. The publisher checks build provenance against the tag, workflow and commit before creating the release. A separate verification job checks the immutable release and each asset afterward. If release evidence is delayed, rerun that job alone. If a published build is wrong, issue a corrected version. Never replace released assets.

## Verify and promote

Use a recent authenticated GitHub CLI with `gh release verify`, `gh release verify-asset` and `gh attestation verify`. From a trusted checkout, run the following for the published tag.

```sh
scripts/verify-release.sh vX.Y.Z
```

The verifier downloads all seven assets into a temporary directory, verifies GitHub’s release evidence, requires build provenance from this repository’s release workflow on GitHub-hosted runners at the tagged commit, and reconstructs the checksum list. Confirm the printed commit matches the reviewed revision. Branch rehearsals cannot pass as tagged releases.

For a stable version, put the verified manifest digest and version in both [shell](install.sh) and [PowerShell](install.ps1) installers. Update the homepage, README, [manual verification commands](../INSTALL.md#verify-a-manual-download) and tests together. Run `scripts/check-installer-pin.sh`, then test both installers against the published files. After deploying the site, run the [homepage commands](https://minusxai.github.io/hydra/#install) with fresh user directories and compare the CLI and relay against the verified bundle.

The first public release, [v0.4.0](https://github.com/minusxai/hydra/releases/tag/v0.4.0), predates signing and immutability. Current installers require signed provenance at promotion.

For managed upgrades, verify the downloaded manifest against that trusted digest and the client bundle against the manifest. Extract into an empty directory, stage `bin/` beside the hub configuration and follow [the upgrade order](../MIGRATION.md#upgrade-order). For a manual macOS or Windows worker, install the matching Linux binary beside the worker as `hydra-relay-linux`. Follow [INSTALL.md](../INSTALL.md) to enroll and check the worker.

## Static website

Serve the `docs/` directory with `index.html` as its entry point. The homepage and interactive reference work offline, without a build, hub connection or provider credentials. Publish only the static files. Never serve a Hydra installation or its data directory as the website.

### Maintain the guides

The [docs site](https://minusxai.github.io/hydra/docs/index.html) uses the Markdown in this repository, the templates in [scripts/docs](../scripts/docs), and the shared styles and scripts in [docs/docs](docs). Edit the sources, then regenerate the HTML and search index from the repository root. Use Python 3.10 or newer with a virtual environment outside the repository.

```sh
python3 -m venv /tmp/hydra-guides
/tmp/hydra-guides/bin/pip install --require-hashes -r scripts/docs/requirements.txt
/tmp/hydra-guides/bin/python scripts/update-docs.py
python3 test/docs.py
scripts/test-dashboard.sh
```

Open `docs/docs/index.html` directly. Check that your changes work on mobile and desktop. Commit the regenerated pages and index alongside their sources. CI checks for stale guides, broken relative links, search behavior and every supported runner selection.
