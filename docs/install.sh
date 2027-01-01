#!/bin/sh
# Install the release CLI and (on macOS) the Linux job relay for this user.
set -eu
umask 077

version=0.4.2
manifest_sha256=4bdd63be6d3628f85c1ab8f465de054a32f4b27dd6b54a7520e7fa374ea69abf
base="https://github.com/minusxai/hydra/releases/download/v$version"

fail() {
  printf 'Hydra installation failed: %s\n' "$1" >&2
  exit 1
}

download() {
  curl -fsSL --connect-timeout 15 --retry 3 --proto '=https' --proto-redir '=https' --tlsv1.2 \
    -o "$stage/$1" "$base/$1" </dev/null || fail "Cannot download $1"
}

verify_sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    digest=$(sha256sum < "$stage/$1")
  else
    digest=$(shasum -a 256 < "$stage/$1")
  fi
  [ -n "$2" ] && [ "${digest%% *}" = "$2" ] || fail "Checksum mismatch for $1"
}

# Only write the expected member to a private file. Never unpack over an install.
prepare() {
  file="hydra-v$version-$1.tar.gz"
  [ ! -d "$bin/$2" ] || fail "$bin/$2 is a directory"
  expected=$(awk -v name="$file" '
    $2 == name { n++; hash = $1 }
    END { if (n == 1 && length(hash) == 64 && hash ~ /^[0-9a-f]+$/) print hash }
  ' "$stage/SHA256SUMS.txt")
  [ -n "$expected" ] || fail "Missing or invalid checksum entry for $file"
  download "$file"
  verify_sha256 "$file" "$expected"
  tar -xzOf "$stage/$file" hydra > "$stage/$2"
  [ -s "$stage/$2" ] || fail "Missing executable in $file"
  chmod 755 "$stage/$2"
}

main() {
  case "$(uname -s)" in
    Linux) os=linux ;;
    Darwin) os=darwin ;;
    *) fail "Unsupported OS. Use Linux or macOS." ;;
  esac
  case "$(uname -m)" in
    x86_64|amd64) arch=x64 ;;
    aarch64|arm64) arch=arm64 ;;
    *) fail "Unsupported CPU. Use x64 or ARM64." ;;
  esac
  if [ "$os" = darwin ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
    arch=arm64
  fi

  bin="${HOME:?Set HOME first}/.hydra/bin"
  mkdir -p "$bin"
  stage=$(mktemp -d "$bin/.install.XXXXXX")
  trap 'rm -rf "$stage"' EXIT
  trap 'exit 1' HUP INT TERM
  download SHA256SUMS.txt
  verify_sha256 SHA256SUMS.txt "$manifest_sha256"
  prepare "$os-$arch" hydra
  [ "$("$stage/hydra" --version </dev/null)" = "hydra $version" ] || fail "Unexpected hydra version"

  if [ "$os" = darwin ]; then
    # Docker may be running on a different architecture from this Mac.
    case "$(docker info --format '{{.OSType}} {{.Architecture}}' </dev/null 2>/dev/null || true)" in
      'linux x86_64'|'linux amd64') relay=x64 ;;
      'linux aarch64'|'linux arm64') relay=arm64 ;;
      *) relay=$arch ;;
    esac
    prepare "linux-$relay" hydra-relay-linux
    if [ -f "$bin/hydra-relay-linux" ]; then
      cp "$bin/hydra-relay-linux" "$stage/previous"
    fi
    mv -f "$stage/hydra-relay-linux" "$bin/hydra-relay-linux"
  fi
  if ! mv -f "$stage/hydra" "$bin/hydra"; then
    if [ -f "$stage/previous" ]; then
      mv -f "$stage/previous" "$bin/hydra-relay-linux"
    elif [ "$os" = darwin ]; then
      rm -f "$bin/hydra-relay-linux"
    fi
    fail "Cannot replace $bin/hydra"
  fi
  printf 'Installed hydra %s in %s\n' "$version" "$bin"
  printf "For new terminals, add %s to your PATH.\n" "$bin"
}

main
