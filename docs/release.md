# Releasing Hydra

A release contains one executable for each target, the MIT license, a complete client bundle and a SHA-256 checksum list. Match the hub, workers and Linux relays to the same release. Read [the upgrade and recovery procedure](../MIGRATION.md#upgrade-order) before replacing a running installation.

## Validate without publishing

Once [the release workflow](../.github/workflows/release.yml) is on the default branch, run **Release** manually in GitHub Actions. Select the branch you intend to release. It runs the [cross-platform release checks](../.github/workflows/ci.yml), builds and runs all five executables and uploads a workflow artifact named `hydra-release`. Manual runs cannot publish. GitHub runner availability and the repository's Actions billing policy apply.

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

## Publish and install

1. Review the [validation matrix](verification.md) for the exact revision. Complete the live checks, inspect CI results, run [the proof build](../README.md#verifying-scheduler-changes) and test a backup restore. Resolve failures before tagging.
2. Update the version in `native/Cargo.toml` and the lockfile together. A pushed tag must be `v` followed by that exact version. Restrict who can create release tags. Only the tag publication job has repository write permission. A version with a hyphen produces a prerelease.
3. After publication, obtain packages and checksums from the trusted release page. Verify the checksum of each downloaded file before extraction. Checksums can detect damage but cannot authenticate a compromised download source.
4. For a stable release, update the pinned versions in both installers, the homepage, the README, the manual download instructions and their tests together. Test both installers against the published files before deploying the site. Then run the [homepage commands](https://minusxai.github.io/hydra/#install) in fresh user directories and compare each installed executable to the corresponding bundle member.
5. Extract the client bundle into an empty directory. Its `bin/` tree is ready to stage beside the hub. An individual archive contains `hydra` or `hydra.exe` plus the license. For a manually installed macOS or Windows worker, also install the Linux binary for the Docker engine architecture beside the worker as `hydra-relay-linux`. Packaged clients fetch it from the hub. Follow [INSTALL.md](../INSTALL.md) to enroll and check the worker.

The workflow produces unsigned binaries. Review platform signing and distribution requirements before giving them to users. Never advise disabling OS trust checks.

## Static website

Serve the `docs/` directory with `index.html` as its entry point. The homepage and interactive reference work offline, without a build, hub connection or provider credentials. Publish only the static files. Never serve a Hydra installation or its data directory as the website.
