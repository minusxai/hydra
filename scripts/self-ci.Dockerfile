# docker build -t hydra-self-ci:2 -f scripts/self-ci.Dockerfile .
# Build this toolchain from reviewed manifests when a lockfile or proof pin changes.
# The isolated jobs receive only a checkout and the prebuilt dependencies.
FROM rust:1.100.1-slim-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates chromium curl git python3 xz-utils \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /work

# 1. Warm both normal and test dependencies. The test lane has no network.
# Build only empty crates here, then remove them so every job compiles its own code.
COPY scheduler/Cargo.toml scheduler/
COPY native/Cargo.toml native/Cargo.lock native/
ENV CARGO_PROFILE_DEV_DEBUG=0 CARGO_BUILD_JOBS=2 CARGO_INCREMENTAL=0
RUN mkdir -p native/src scheduler/src && touch native/src/lib.rs scheduler/src/lib.rs && \
    cargo test --manifest-path native/Cargo.toml --locked --lib --no-run && \
    cargo clean --manifest-path native/Cargo.toml -p hydra -p scheduler && \
    mv native/target /opt/target && rm -rf native scheduler

# 2. Install pinned Charon, Aeneas and matching Rust nightly for Rust -> Lean extraction.
ARG AENEAS_TAG=nightly-2026.12.16-ab0f217
ARG CHARON_NIGHTLY=nightly-2026-11-25
RUN rustup toolchain install "${CHARON_NIGHTLY}" --profile minimal --component rustc-dev,llvm-tools,rust-src && \
    arch=$(uname -m) && \
    case "$arch" in \
      x86_64) aeneas_arch=x86_64 ;; \
      aarch64|arm64) aeneas_arch=aarch64 ;; \
      *) echo "Unsupported arch: $arch" >&2; exit 1 ;; \
    esac && \
    mkdir -p /opt/aeneas && \
    curl -fsSL "https://github.com/AeneasVerif/aeneas/releases/download/${AENEAS_TAG}/aeneas-linux-${aeneas_arch}.tar.gz" \
      | tar -xz -C /opt/aeneas

# 3. Fetch only Aeneas's Mathlib imports. Otherwise the update hook
# downloads all of Mathlib before the selective cache request below.
COPY scheduler/proofs/lakefile.toml scheduler/proofs/lake-manifest.json scheduler/proofs/lean-toolchain /tmp/proofs/
COPY scripts/mathlib-imports.py /tmp/mathlib-imports.py
ENV ELAN_HOME=/opt/elan PATH="/opt/aeneas:/opt/elan/bin:/usr/local/cargo/bin:${PATH}" LEAN_NUM_THREADS=2
RUN curl -fsSL https://raw.githubusercontent.com/leanprover/elan/master/elan-init.sh \
      | sh -s -- -y --no-modify-path --default-toolchain none && \
    toolchain=$(tr -d '\r\n' < /tmp/proofs/lean-toolchain) && \
    elan toolchain install "$toolchain" && \
    elan default "$toolchain" && \
    cd /tmp/proofs && \
    mkdir -p Proofs && \
    printf 'import Aeneas\n' > Scheduler.lean && \
    printf 'import Scheduler\n' > Safety.lean && \
    MATHLIB_NO_CACHE_ON_UPDATE=1 lake update --keep-toolchain && \
    roots=$(python3 /tmp/mathlib-imports.py) && \
    lake exe cache get $roots && \
    lake build Aeneas && \
    lake build && \
    mkdir -p /opt/proofs-lake && \
    mv /tmp/proofs/.lake/packages /opt/proofs-lake/packages && \
    cd /work && \
    rm -rf /tmp/proofs /tmp/mathlib-imports.py /opt/elan/toolchains/*/src && \
    git config --system --add safe.directory '*' && \
    chmod -R a+rX /opt/target /opt/aeneas /opt/elan /opt/proofs-lake /usr/local/rustup /usr/local/cargo
