#!/bin/sh
# Exercise the public script offline with real tar files and SHA-256 tools.
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp/user home" PATH="$tmp:$PATH"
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
base=https://github.com/minusxai/hydra/releases/download/v0.4.0
[ "$3" = "$base/${3##*/}" ]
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

package() {
  file="hydra-v0.4.0-$1.tar.gz"
  printf '#!/bin/sh\n# %s\necho "hydra %s"\n' "$1" "${2:-0.4.0}" > "$HOME/hydra"
  tar -czf "$HOME/$file" -C "$HOME" hydra
  if command -v sha256sum >/dev/null; then
    hash=$(sha256sum < "$HOME/$file")
  else
    hash=$(shasum -a 256 < "$HOME/$file")
  fi
  printf '%s  %s\n' "${hash%% *}" "$file" >> "$HOME/SHA256SUMS.txt"
}
for target in linux-x64 linux-arm64 darwin-arm64 darwin-x64; do package "$target"; done

check() {
  OS=$1 CPU=$2 TRANSLATED=$3 ENGINE=$4 sh < docs/install.sh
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
  if OS=Darwin CPU="${2:-arm64}" ENGINE='' sh < docs/install.sh 2>"$tmp/error"; then
    echo "Expected failure: $1" >&2
    exit 1
  fi
  grep -q "$1" "$tmp/error"
  cmp "$bin/hydra" "$tmp/original"
  cmp "$bin/hydra-relay-linux" "$tmp/relay"
  test -z "$(find "$bin" -name '.install.*')"
}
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
echo broken >> "$HOME/hydra-v0.4.0-linux-arm64.tar.gz"
reject 'Checksum mismatch'
echo broken >> "$HOME/hydra-v0.4.0-darwin-arm64.tar.gz"
reject 'Checksum mismatch'
: > "$HOME/SHA256SUMS.txt"
reject 'Missing or invalid checksum'
package darwin-arm64 0.3.0
reject 'Unexpected hydra version'
package darwin-arm64
reject 'Missing or invalid checksum'
grep -qx keep "$HOME/.hydra/config-worker.json"
grep -qx keep "$HOME/.profile"
echo 'Installer tests passed'
