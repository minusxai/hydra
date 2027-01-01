#!/usr/bin/env bash
# Package the same bin tree a private hub serves. No untrusted archive extraction.
set -euo pipefail
[[ $# == 2 ]] || { echo 'Usage: scripts/package-release.sh BIN_DIR NEW_DEST_DIR' >&2; exit 2; }
root=$(cd "$(dirname "$0")/.." && pwd)
bin=$(cd "$1" && pwd)
version=$(awk -F'"' '/^version *=/{print $2; exit}' "$root/native/Cargo.toml")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[a-zA-Z0-9.-]+)?$ ]] || { echo "Invalid release version" >&2; exit 1; }
if [[ ${GITHUB_REF_TYPE:-} == tag && ${GITHUB_REF_NAME:-} != "v$version" ]]; then
  echo "Release tag must match v$version" >&2
  exit 1
fi
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
mkdir "$scratch/dist"
out="$scratch/dist/hydra-v$version"
# Keep local account names and IDs out of downloadable packages.
owner=(--numeric-owner --owner=0 --group=0)
if [[ $(tar --version) == *bsdtar* ]]; then
  owner=(--numeric-owner --uid 0 --gid 0)
fi
bundled=()
package() {
  local name=$1 pattern=$2 exe=hydra
  [[ $name != win32-x64 ]] || exe=hydra.exe
  local src="$bin/$name/$exe"
  if [[ ! -f $src || -L $src ]] || ! file -b "$src" | grep -Eq "$pattern"; then
    echo "Missing or wrong executable for $name" >&2
    exit 1
  fi
  mkdir -p "$scratch/bin/$name"
  install -m 755 "$src" "$scratch/bin/$name/$exe"
  bundled+=("$name/$exe")
  if [[ $exe == hydra.exe ]]; then
    # The hub only distributes one Windows executable. Reject DLLs that would
    # require a separate runtime installation or a companion MinGW library.
    local reader=objdump
    if command -v x86_64-w64-mingw32-objdump >/dev/null; then
      reader=x86_64-w64-mingw32-objdump
    elif command -v llvm-objdump >/dev/null; then
      reader=llvm-objdump
    fi
    "$reader" -p "$src" > "$scratch/imports"
    grep -qi 'DLL Name:.*kernel32[.]dll' "$scratch/imports" || {
      echo "Cannot verify Windows executable imports" >&2
      exit 1
    }
    if grep -Ei 'DLL Name:[[:space:]]*(vcruntime|msvcp[0-9]|msvcr[0-9]|concrt[0-9]|libgcc|libstdc[+][+]|libwinpthread).*\.dll' "$scratch/imports" >&2; then
      echo "Windows executable requires an external runtime" >&2
      exit 1
    fi
    zip -Xjq "$out-$name.zip" "$scratch/bin/$name/$exe" "$root/LICENSE"
    unzip -tq "$out-$name.zip"
    unzip -p "$out-$name.zip" "$exe" | cmp "$src" -
    unzip -p "$out-$name.zip" LICENSE | cmp "$root/LICENSE" -
  else
    tar "${owner[@]}" -czf "$out-$name.tar.gz" -C "$scratch/bin/$name" "$exe" -C "$root" LICENSE
    tar -xzOf "$out-$name.tar.gz" "$exe" | cmp "$src" -
    tar -xzOf "$out-$name.tar.gz" LICENSE | cmp "$root/LICENSE" -
  fi
}
export COPYFILE_DISABLE=1
package linux-x64    'ELF 64-bit.*x86-64'
package linux-arm64  'ELF 64-bit.*aarch64'
# Linux file reports the architecture before “executable”, macOS after it.
package darwin-x64   '^Mach-O 64-bit (x86_64 executable|executable x86_64)(,|$)'
package darwin-arm64 '^Mach-O 64-bit (arm64 executable|executable arm64)(,|$)'
package win32-x64    '^PE32[+] executable (for MS Windows[^()]*)?[(]console[)],? x86-64'
bundle="$out-client-bundle.tar.gz"
tar "${owner[@]}" -czf "$bundle" -C "$scratch" bin -C "$root" LICENSE
for rel in "${bundled[@]}"; do
  tar -xzOf "$bundle" "bin/$rel" | cmp "$bin/$rel" -
done
tar -xzOf "$bundle" LICENSE | cmp "$root/LICENSE" -
(cd "$scratch/dist"; sha256sum hydra-* > SHA256SUMS.txt; sha256sum -c SHA256SUMS.txt)
mkdir "$2"
mv "$scratch/dist/"* "$2/"
