#!/bin/sh
# Exercise the public script offline with real tar files and SHA-256 tools.
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp/user home" PATH="$tmp:$PATH" DOWNLOAD_LOG="$tmp/downloads.log"
# Check the real pin comparison under the host Bash, including macOS Bash 3.2.
mkdir "$tmp/scripts" "$tmp/docs"
cp scripts/check-installer-pin.sh "$tmp/scripts/"
cp docs/install.sh "$tmp/docs/"
sed "s/manifestSha256 = '[a-f0-9]*'/manifestSha256 = '$(printf '%064d' 0)'/" docs/install.ps1 > "$tmp/docs/install.ps1"
if "$tmp/scripts/check-installer-pin.sh" > "$tmp/pin-result" 2>&1; then
  echo 'Different PowerShell and shell pins accepted' >&2
  exit 1
fi
grep -q 'Invalid or inconsistent installer pins' "$tmp/pin-result"

bin="$HOME/.hydra/bin"
mkdir -p "$bin"
echo keep > "$HOME/.hydra/config-worker.json"
echo keep > "$HOME/.profile"

cat > "$tmp/curl" <<'EOF'
#!/bin/sh
set -eu
case "$*" in
  *"--proto =https --proto-redir =https"*) ;;
  *) exit 1 ;;
esac
while [ "$1" != -o ]; do shift; done
base=https://github.com/minusxai/hydra/releases/download/v0.4.2
[ "$3" = "$base/${3##*/}" ]
printf '%s\n' "${3##*/}" >> "${DOWNLOAD_LOG:-/dev/null}"
cp "$HOME/${3##*/}" "$2"
EOF
cat > "$tmp/uname" <<'EOF'
#!/bin/sh
case "$1" in -s) echo "$OS" ;; -m) echo "$CPU" ;; esac
EOF
cat > "$tmp/sysctl" <<'EOF'
#!/bin/sh
echo "$TRANSLATED"
EOF
cat > "$tmp/docker" <<'EOF'
#!/bin/sh
echo "$ENGINE"
EOF
chmod +x "$tmp/curl" "$tmp/uname" "$tmp/sysctl" "$tmp/docker"

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    hash=$(sha256sum < "$1")
  else
    hash=$(shasum -a 256 < "$1")
  fi
  printf '%s\n' "${hash%% *}"
}

pin_installer() {
  pin=$(sha256_file "$HOME/SHA256SUMS.txt")
  sed "s/^manifest_sha256=[0-9a-f]\\{64\\}\$/manifest_sha256=$pin/" docs/install.sh > "$tmp/install.sh"
  grep -qx "manifest_sha256=$pin" "$tmp/install.sh"
}

package() {
  file="hydra-v0.4.2-$1.tar.gz"
  printf '#!/bin/sh\n# %s\necho "hydra %s"\n' "${3:-$1}" "${2:-0.4.2}" > "$HOME/hydra"
  tar -czf "$HOME/$file" -C "$HOME" hydra
  printf '%s  %s\n' "$(sha256_file "$HOME/$file")" "$file" >> "$HOME/SHA256SUMS.txt"
}
for target in linux-x64 linux-arm64 darwin-arm64 darwin-x64; do package "$target"; done
pin_installer

check() {
  OS=$1 CPU=$2 TRANSLATED=$3 ENGINE=$4 sh < "$tmp/install.sh"
  grep -qx "# $5" "$bin/hydra"
  if [ "$1" = Darwin ]; then
    grep -qx "# $6" "$bin/hydra-relay-linux"
  else
    test ! -e "$bin/hydra-relay-linux"
  fi
}
check Linux x86_64 0 '' linux-x64
check Linux aarch64 0 '' linux-arm64
check Darwin x86_64 0 '' darwin-x64 linux-x64
check Darwin x86_64 1 '' darwin-arm64 linux-arm64
check Darwin arm64 0 'linux amd64' darwin-arm64 linux-x64
check Darwin arm64 0 'linux amd64' darwin-arm64 linux-x64

cp "$bin/hydra" "$tmp/original"
cp "$bin/hydra-relay-linux" "$tmp/relay"
reject() {
  script="${3:-$tmp/install.sh}"
  : > "$DOWNLOAD_LOG"
  if OS=Darwin CPU="${2:-arm64}" ENGINE='' sh < "$script" 2>"$tmp/error"; then
    echo "Expected failure: $1" >&2
    exit 1
  fi
  grep -q "$1" "$tmp/error"
  cmp "$bin/hydra" "$tmp/original"
  cmp "$bin/hydra-relay-linux" "$tmp/relay"
  test -z "$(find "$bin" -name '.install.*')"
}
reject 'Checksum mismatch for SHA256SUMS.txt' arm64 docs/install.sh
test "$(cat "$DOWNLOAD_LOG")" = SHA256SUMS.txt
reject 'Unsupported CPU' i386
# Fail the second rename, after staging a different Linux relay.
REAL_MV=$(command -v mv)
export REAL_MV
cat > "$tmp/mv" <<'EOF'
#!/bin/sh
if [ "$3" = "$HOME/.hydra/bin/hydra" ]; then exit 1; fi
exec "$REAL_MV" "$@"
EOF
chmod +x "$tmp/mv"
reject 'Cannot replace'
rm "$tmp/mv"
echo broken >> "$HOME/hydra-v0.4.2-linux-arm64.tar.gz"
reject 'Checksum mismatch for hydra-v0.4.2-linux-arm64.tar.gz'
echo broken >> "$HOME/hydra-v0.4.2-darwin-arm64.tar.gz"
reject 'Checksum mismatch for hydra-v0.4.2-darwin-arm64.tar.gz'
# Swapped archives accompanied by a matching replacement checksum list must fail before any archive download.
: > "$HOME/SHA256SUMS.txt"
package darwin-arm64 0.4.2 swapped-darwin
package linux-arm64 0.4.2 swapped-linux
reject 'Checksum mismatch for SHA256SUMS.txt'
test "$(cat "$DOWNLOAD_LOG")" = SHA256SUMS.txt
: > "$HOME/SHA256SUMS.txt"
pin_installer
reject 'Missing or invalid checksum'
package darwin-arm64 0.3.0
pin_installer
reject 'Unexpected hydra version'
package darwin-arm64
pin_installer
reject 'Missing or invalid checksum'
grep -qx keep "$HOME/.hydra/config-worker.json"
grep -qx keep "$HOME/.profile"
echo 'Installer tests passed'
