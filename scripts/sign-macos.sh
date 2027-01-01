#!/usr/bin/env bash
# Sign and notarize a standalone macOS Mach-O release executable in place.
set -euo pipefail
set +x
umask 077

die() {
  printf 'sign-macos: %s\n' "$*" >&2
  exit 1
}

if [[ $# -ne 1 ]]; then
  echo 'Usage: scripts/sign-macos.sh PATH_TO_BINARY' >&2
  exit 2
fi

if [[ "$(uname -s)" != Darwin ]]; then
  die 'macOS signing must run on Darwin'
fi

for cmd in security codesign ditto xcrun openssl base64 file jq; do
  command -v "$cmd" >/dev/null 2>&1 || die "Required command not found: $cmd"
done

raw_target=$1
[[ -n "$raw_target" ]] || die 'Target binary path must not be empty'
[[ ! -L "$raw_target" ]] || die "Refusing to sign symlink: $raw_target"
[[ -f "$raw_target" ]] || die "Target binary not found or not a regular file: $raw_target"
[[ -r "$raw_target" && -w "$raw_target" ]] || die "Target binary must be readable and writable: $raw_target"

target_dir=$(cd -- "$(dirname -- "$raw_target")" && pwd)
target="$target_dir/$(basename -- "$raw_target")"

file_desc=$(file -b "$target" 2>/dev/null || true)
macho_re='^Mach-O (64-bit (x86_64 executable|arm64 executable|executable x86_64|executable arm64)|universal binary)'
if [[ ! "$file_desc" =~ $macho_re ]]; then
  die "Target is not a macOS Mach-O executable: $target"
fi

missing=()
for var in \
  HYDRA_MAC_CERT_BASE64 \
  HYDRA_MAC_CERT_PASSWORD \
  HYDRA_APPLE_TEAM_ID \
  HYDRA_APPLE_KEY_BASE64 \
  HYDRA_APPLE_KEY_ID \
  HYDRA_APPLE_ISSUER_ID; do
  if [[ -z "${!var:-}" ]]; then
    missing+=("$var")
  fi
done
if (( ${#missing[@]} > 0 )); then
  die "Missing required environment variables: ${missing[*]}"
fi

team_re='^[A-Z0-9]{10}$'
[[ "$HYDRA_APPLE_TEAM_ID" =~ $team_re ]] || die 'Invalid HYDRA_APPLE_TEAM_ID format'
key_id_re='^[A-Za-z0-9]{8,32}$'
[[ "$HYDRA_APPLE_KEY_ID" =~ $key_id_re ]] || die 'Invalid HYDRA_APPLE_KEY_ID format'
issuer_re='^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$'
[[ "$HYDRA_APPLE_ISSUER_ID" =~ $issuer_re ]] || die 'Invalid HYDRA_APPLE_ISSUER_ID format'

decode_base64() {
  local name=$1 value=$2 dest=$3 cleaned b64_re
  cleaned=$(printf '%s' "$value" | tr -d '[:space:]')
  b64_re='^[A-Za-z0-9+/]+={0,2}$'
  if [[ -z "$cleaned" || $(( ${#cleaned} % 4 )) -ne 0 || ! "$cleaned" =~ $b64_re ]]; then
    die "Invalid base64 encoding in $name"
  fi
  if ! printf '%s' "$cleaned" | base64 --decode >"$dest" 2>/dev/null || [[ ! -s "$dest" ]]; then
    die "Failed to decode $name"
  fi
}

verify_signature_metadata() {
  local bin=$1 info team_lines leaf_authority leaf_re runtime_re
  codesign --verify --strict --verbose=4 "$bin" >/dev/null 2>&1 \
    || die "Strict code signature verification failed for $bin"

  info=$(codesign --display --verbose=4 "$bin" 2>&1) \
    || die "Failed to inspect code signature for $bin"

  team_lines=$(printf '%s\n' "$info" | awk -F= '$1 == "TeamIdentifier" { print $2 }')
  if [[ "$team_lines" != "$HYDRA_APPLE_TEAM_ID" ]]; then
    die "Unexpected TeamIdentifier in code signature (expected $HYDRA_APPLE_TEAM_ID)"
  fi

  leaf_authority=$(printf '%s\n' "$info" | awk '$0 ~ /^Authority=/ { sub(/^Authority=/, ""); print; exit }')
  leaf_re="^Developer ID Application: .*\\(${HYDRA_APPLE_TEAM_ID}\\)$"
  if [[ ! "$leaf_authority" =~ $leaf_re ]]; then
    die "Code signature is not signed with a Developer ID Application certificate for team $HYDRA_APPLE_TEAM_ID"
  fi

  runtime_re='^CodeDirectory .*flags=0x[0-9a-fA-F]+\(([^)]*,)?runtime(,[^)]*)?\)'
  if ! printf '%s\n' "$info" | grep -Eq "$runtime_re"; then
    die "Code signature is missing hardened runtime flag"
  fi

  if ! printf '%s\n' "$info" | grep -Eq '^Timestamp=.+'; then
    die "Code signature is missing a secure timestamp"
  fi
}

tmp_root="${RUNNER_TEMP:-${TMPDIR:-/tmp}}"
workdir=$(mktemp -d "${tmp_root%/}/hydra-sign-macos.XXXXXX")
chmod 700 "$workdir"
keychain=""
original=()
restore_search() {
  security list-keychains -d user -s "${original[@]}" >/dev/null 2>&1
}

cleanup() {
  local status=$?
  set +e
  if [[ -n "$keychain" && -e "$keychain" ]]; then
    security delete-keychain "$keychain" >/dev/null 2>&1
    restore_search || status=1
  fi
  if [[ -n "${workdir:-}" && -d "$workdir" ]]; then
    rm -rf "$workdir"
  fi
  exit "$status"
}
trap cleanup EXIT

p12_path="$workdir/signing.p12"
p8_path="$workdir/auth-key.p8"
decode_base64 HYDRA_MAC_CERT_BASE64 "$HYDRA_MAC_CERT_BASE64" "$p12_path"
decode_base64 HYDRA_APPLE_KEY_BASE64 "$HYDRA_APPLE_KEY_BASE64" "$p8_path"

if ! grep -q -- '-----BEGIN PRIVATE KEY-----' "$p8_path" || \
   ! grep -q -- '-----END PRIVATE KEY-----' "$p8_path"; then
  die 'HYDRA_APPLE_KEY_BASE64 does not contain a valid PEM private key'
fi

kc_pass=$(openssl rand -hex 32)
[[ -n "$kc_pass" ]] || die 'Failed to generate temporary keychain password'

# codesign --keychain restricts identity selection, but chain construction uses
# the search list. Preserve the runner's original entries, including spaces.
security list-keychains -d user >"$workdir/keychains" || die 'Cannot read keychain search list'
while IFS= read -r entry; do
  [[ $entry =~ ^[[:space:]]*\"([^\"]+)\"[[:space:]]*$ ]] || die 'Unexpected keychain path'
  original+=("${BASH_REMATCH[1]}")
done <"$workdir/keychains"
(( ${#original[@]} > 0 )) || die 'Missing runner keychain search list'
keychain="$workdir/signing.keychain-db"
security create-keychain -p "$kc_pass" "$keychain" >/dev/null 2>&1 \
  || die 'Failed to create temporary keychain'
security set-keychain-settings -lut 3600 "$keychain" >/dev/null 2>&1 \
  || die 'Failed to configure temporary keychain'
security unlock-keychain -p "$kc_pass" "$keychain" >/dev/null 2>&1 \
  || die 'Failed to unlock temporary keychain'
security import "$p12_path" \
  -k "$keychain" \
  -f pkcs12 \
  -P "$HYDRA_MAC_CERT_PASSWORD" \
  -x \
  -T /usr/bin/codesign \
  -T /usr/bin/security >/dev/null 2>&1 \
  || die 'Failed to import PKCS#12 certificate into temporary keychain'
rm -f "$p12_path"
security find-certificate -c "Developer ID Certification Authority" "$keychain" >/dev/null 2>&1 \
  || die 'Include the Developer ID intermediate certificate in the PKCS#12 export'
security list-keychains -d user -s "$keychain" "${original[@]}" >/dev/null 2>&1 \
  || die 'Cannot add temporary keychain for certificate chain verification'
security set-key-partition-list \
  -S apple-tool:,apple:,codesign: \
  -s \
  -k "$kc_pass" \
  "$keychain" >/dev/null 2>&1 \
  || die 'Failed to configure temporary keychain partition list'
unset kc_pass

identities_out=$(security find-identity -v -p codesigning "$keychain" 2>/dev/null) \
  || die 'Failed to list signing identities in temporary keychain'

matches=()
identity_re="^[[:space:]]*[0-9]+\\)[[:space:]]+([0-9A-Fa-f]{40})[[:space:]]+\"Developer ID Application: .*\\(${HYDRA_APPLE_TEAM_ID}\\)\"[[:space:]]*$"
while IFS= read -r line; do
  if [[ "$line" =~ $identity_re ]]; then
    matches+=("${BASH_REMATCH[1]}")
  fi
done <<< "$identities_out"

if (( ${#matches[@]} == 0 )); then
  die "No valid Developer ID Application signing identity found for team $HYDRA_APPLE_TEAM_ID"
fi
if (( ${#matches[@]} > 1 )); then
  die "Multiple Developer ID Application signing identities found for team $HYDRA_APPLE_TEAM_ID; refusing to guess"
fi
identity_hash=${matches[0]}

codesign \
  --force \
  --sign "$identity_hash" \
  --keychain "$keychain" \
  --options runtime \
  --timestamp \
  "$target" >/dev/null 2>&1 \
  || die "codesign failed for $target"

restore_search || die 'Failed to restore keychain search list'
security delete-keychain "$keychain" >/dev/null 2>&1 || die 'Failed to remove temporary keychain'
keychain=""

verify_signature_metadata "$target"

archive="$workdir/$(basename -- "$target").zip"
ditto -c -k --norsrc "$target" "$archive" >/dev/null 2>&1 \
  || die 'Failed to create temporary notarization archive'

notary_json="$workdir/notary.json"
notary_rc=0
xcrun notarytool submit "$archive" \
  --key "$p8_path" \
  --key-id "$HYDRA_APPLE_KEY_ID" \
  --issuer "$HYDRA_APPLE_ISSUER_ID" \
  --wait \
  --timeout 30m \
  --output-format json \
  >"$notary_json" 2>"$workdir/notary.err" || notary_rc=$?
rm -f "$p8_path" "$archive"

notary_status=$(jq -er 'if (.status | type) == "string" then .status else empty end' "$notary_json" 2>/dev/null || true)
notary_id=$(jq -er 'if (.id | type) == "string" then .id else empty end' "$notary_json" 2>/dev/null || true)

if (( notary_rc != 0 )) || [[ "$notary_status" != Accepted ]]; then
  if [[ -n "$notary_status" ]]; then
    die "Apple notarization not accepted (status: $notary_status, id: ${notary_id:-unknown})"
  fi
  die "Apple notarization submission failed (exit $notary_rc)"
fi

verify_signature_metadata "$target"

# Standalone Mach-O executables cannot be stapled and are rejected by
# `spctl --assess --type execute` with errSecCSNotAppLike even when notarized.
# Verify Gatekeeper/notarization policy directly via codesign's online
# notarization check and explicit Developer ID + Team ID + notarized requirement.
gatekeeper_req="anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] and certificate leaf[field.1.2.840.113635.100.6.1.13] and certificate leaf[subject.OU] = \"${HYDRA_APPLE_TEAM_ID}\" and notarized"
gatekeeper_ok=0
for attempt in {1..13}; do
  if codesign --verify --strict --verbose=4 --check-notarization -R="$gatekeeper_req" "$target" >/dev/null 2>&1; then
    gatekeeper_ok=1
    break
  fi
  if (( attempt < 13 )); then
    sleep 5
  fi
done
if (( gatekeeper_ok != 1 )); then
  die "Gatekeeper notarization verification failed for $target"
fi

printf 'Signed, notarized, and verified %s (submission %s)\n' \
  "$(basename -- "$target")" "${notary_id:-unknown}"
