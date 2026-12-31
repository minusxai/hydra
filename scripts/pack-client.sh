#!/usr/bin/env bash
# Copy complete executables into a hub's bin tree. Use an empty directory
# for each release so unrelated builds cannot survive an upgrade.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
dest=${1:-"$root/bin"}
target=${CARGO_TARGET_DIR:-"$root/native/target"}
host=$(rustc -vV | awk '/^host:/{print $2}')
count=0
stage() {
  local name=$1 exe=hydra triple src
  shift
  [[ $name != win32-* ]] || exe=hydra.exe
  for triple in "$@"; do
    src="$target/$triple/release/$exe"
    if [[ $host == "$triple" && ! -f $src ]]; then src="$target/release/$exe"; fi
    [[ -f $src ]] || continue
    mkdir -p "$dest/$name"
    tmp=$(mktemp "$dest/$name/.hydra.XXXXXX")
    install -m 755 "$src" "$tmp"
    mv -f "$tmp" "$dest/$name/$exe"
    echo "$name"
    count=$((count+1))
    return
  done
}
if (( $# > 1 )) || [[ $dest == -* ]]; then echo 'Usage: scripts/pack-client.sh [DEST_DIR]' >&2; exit 2; fi
trap '[[ -z ${tmp:-} ]] || rm -f "$tmp"' EXIT
stage linux-x64 x86_64-unknown-linux-gnu
stage linux-arm64 aarch64-unknown-linux-gnu
stage darwin-arm64 aarch64-apple-darwin
stage darwin-x64 x86_64-apple-darwin
stage win32-x64 x86_64-pc-windows-msvc x86_64-pc-windows-gnu
if (( !count )); then echo 'Build a release executable first.' >&2; exit 1; fi
