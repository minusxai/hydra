#!/usr/bin/env bash
# CI produces the relay against the same libc as the job image. Use a
# separate target directory so a host build cannot reuse container outputs.
set -euo pipefail
mkdir -p "$1"
out=$(cd "$1" && pwd)
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/src:ro" -v "$out:/target" \
  -e HOME=/tmp -e CARGO_HOME=/tmp/cargo -e CARGO_TARGET_DIR=/target \
  rust:1.100.1-slim-bookworm cargo build --locked --release --bin hydra --manifest-path /src/native/Cargo.toml
docker run --rm --network=none --user 1000:1000 -v "$out/release/hydra:/relay:ro" \
  node:22.23.4-bookworm-slim /relay --version
