# Releasing Hydra

A release contains one executable for each target, the MIT license, a complete client bundle and a SHA-256 checksum list. Match the hub, workers and Linux relays to the same release. Read [the upgrade and recovery procedure](../MIGRATION.md#upgrade-order) before replacing a running installation.

## Validate without publishing

Once [the release workflow](../.github/workflows/release.yml) is on the default branch, run **Release** manually in GitHub Actions. Select the branch you intend to release. It runs the [cross-platform release checks](../.github/workflows/ci.yml), builds and runs all five executables and uploads a workflow artifact named `hydra-release`. Branch rehearsals skip publisher signing, release attestations and publication. A manual run on a tag skips the build. GitHub runner availability and the repository's Actions billing policy apply.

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

Enable immutable releases and restrict creation, updates and deletion of `v*` tags to release maintainers. Create the GitHub environment `release-signing` for **tags only** matching `v*`. Use environment secrets. Never put signing keys in this repository or a build artifact.

| Publisher | Required configuration |
| --- | --- |
| Apple | Export one **Developer ID Application** identity with its private key and matching Developer ID intermediate certificate as an encrypted PKCS#12 file. Set `HYDRA_MAC_CERT_BASE64`, `HYDRA_MAC_CERT_PASSWORD` and `HYDRA_APPLE_TEAM_ID`. For notarization use a team App Store Connect API key with `HYDRA_APPLE_KEY_BASE64` (the encoded .p8 file), `HYDRA_APPLE_KEY_ID` and `HYDRA_APPLE_ISSUER_ID`. |
| Microsoft | Configure a validated public trust Azure Artifact Signing profile. Grant the federated identity **Artifact Signing Certificate Profile Signer** on that profile. Use GitHub OIDC with subject `repo:OWNER/REPO:environment:release-signing` and audience `api://AzureADTokenExchange`. Set `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID`, `AZURE_SIGNING_ENDPOINT`, `AZURE_SIGNING_ACCOUNT`, `AZURE_SIGNING_CERT_PROFILE` and `WINDOWS_SIGNER_SUBJECT` (the full certificate subject as Windows displays it). |

Use the provider consoles and GitHub’s secret settings to transfer credentials. Base64 is encoding only. After a certificate rotation confirm the expected team and subject before releasing.

## Publish and install

1. Update the version in `native/Cargo.toml` and its lockfile together. Run a branch rehearsal. Review the [validation matrix](verification.md), live checks, [proof build](../README.md#verifying-scheduler-changes) and a backup restore for the revision you intend to ship.
2. Tag the reviewed tip of main with `v` followed by the exact version. A hyphen marks a prerelease. A tag push runs the checks again. A single preflight check requires a matching version at the tip of main before the builds and signing jobs start. A missing identity, rejected notarization or invalid timestamp blocks publication.
3. Both Mac builds require a hardened runtime, matching Developer ID and an accepted online notarization check. Windows requires a timestamped Authenticode signature from the expected publisher and SignTool verification. Linux uses signed GitHub build provenance. All platforms receive provenance for the executable, packages and checksum list.
4. The publisher checks build provenance against the tag, workflow and commit before creating the release. A separate verification job checks the immutable release and each asset afterward. If release evidence is delayed, rerun that job alone. If a published build is wrong, issue a corrected version. Never replace released assets.

## Verify and promote

Use a recent authenticated GitHub CLI with `gh release verify`, `gh release verify-asset` and `gh attestation verify`. From a trusted checkout, run the following for the published tag.

```sh
scripts/verify-release.sh vX.Y.Z
```

The verifier downloads all seven assets into a temporary directory, verifies GitHub’s release evidence, requires build provenance from this repository’s release workflow on GitHub-hosted runners at the tagged commit, and reconstructs the checksum list. Confirm the printed commit matches the reviewed revision. Branch rehearsals cannot pass as tagged releases.

For a stable version, put the verified manifest digest and version in both [shell](install.sh) and [PowerShell](install.ps1) installers. Update the homepage, README, [manual verification commands](../INSTALL.md#verify-a-manual-download) and tests together. Run `scripts/check-installer-pin.sh`, then test both installers against the published files. After deploying the site, run the [homepage commands](https://minusxai.github.io/hydra/#install) with fresh user directories and compare the CLI and relay against the verified bundle.

The first public release, [v0.4.0](https://github.com/minusxai/hydra/releases/tag/v0.4.0), predates signing and immutability. Its original manifest digest is pinned separately. Remove that exception on the first signed promotion.

For managed upgrades, verify the downloaded manifest against that trusted digest and the client bundle against the manifest. Extract into an empty directory, stage `bin/` beside the hub configuration and follow [the upgrade order](../MIGRATION.md#upgrade-order). For a manual macOS or Windows worker, install the matching Linux binary beside the worker as `hydra-relay-linux`. Follow [INSTALL.md](../INSTALL.md) to enroll and check the worker.

## Static website

Serve the `docs/` directory with `index.html` as its entry point. The homepage and interactive reference work offline, without a build, hub connection or provider credentials. Publish only the static files. Never serve a Hydra installation or its data directory as the website.
