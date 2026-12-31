#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
sha_cmd() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$@"
  else
    shasum -a 256 "$@"
  fi
}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
charon cargo --preset=aeneas --dest-file "$tmp/scheduler.llbc" -- --package scheduler --locked
aeneas -backend lean -dest "$tmp" "$tmp/scheduler.llbc"
if [[ ${1:-} == --write ]]; then
  cp "$tmp/Scheduler.lean" proofs/Scheduler.lean
else
  cmp "$tmp/Scheduler.lean" proofs/Scheduler.lean
fi
cd proofs
lake build
lake env lean Audit.lean
cd ..
# Discover inputs independently of the existing receipt.
{
  printf '%s\n' Cargo.lock Cargo.toml proofs/*.lean proofs/lake-manifest.json proofs/lakefile.toml proofs/lean-toolchain
  find src -type f -name '*.rs'
  find proofs/Proofs -type f -name '*.lean'
} | LC_ALL=C sort > "$tmp/inputs"
files=()
while IFS= read -r file; do files+=("$file"); done < "$tmp/inputs"
sha_cmd "${files[@]}" > "$tmp/verified.sha256"
if [[ ${1:-} == --write ]]; then cp "$tmp/verified.sha256" verified.sha256; fi
diff -u verified.sha256 "$tmp/verified.sha256"
