#!/usr/bin/env bash
# Hermetic tests for scripts/sign-macos.sh using mocked macOS signing tools.
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "$0")/.." && pwd)
script="$repo_root/scripts/sign-macos.sh"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

export HOME="$tmp/user home"
export RUNNER_TEMP="$tmp/runner temp"
mock_bin="$tmp/mocks"
mock_state="$tmp/state"
mkdir -p "$HOME" "$RUNNER_TEMP" "$mock_bin" "$mock_state"

# Deterministic synthetic test values (not real Apple credentials).
TEST_TEAM_ID='AB12CD34EF'
TEST_IDENTITY_HASH='0123456789ABCDEF0123456789ABCDEF01234567'
TEST_CERT_RAW='SYNTHETIC-PKCS12-PAYLOAD-SECRET-DO-NOT-LOG'
TEST_CERT_B64=$(printf '%s' "$TEST_CERT_RAW" | base64 | tr -d '\n')
TEST_CERT_B64_MULTILINE="${TEST_CERT_B64:0:12}"$'\n'"${TEST_CERT_B64:12}"$'\n'
TEST_CERT_PASS='super-secret-p12-passphrase-9876'
TEST_KEY_RAW=$'-----BEGIN PRIVATE KEY-----\nSYNTHETIC-P8-KEY-MATERIAL-DO-NOT-LOG\n-----END PRIVATE KEY-----\n'
TEST_KEY_B64=$(printf '%s' "$TEST_KEY_RAW" | base64 | tr -d '\n')
TEST_KEY_ID='KEYID12345'
TEST_ISSUER_ID='11111111-2222-3333-4444-555555555555'
TEST_SUBMISSION_ID='aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee'

DEFAULT_IDENTITIES=$(printf '  1) %s "Developer ID Application: Example Corp (%s)"\n     1 valid identities found' "$TEST_IDENTITY_HASH" "$TEST_TEAM_ID")

DEFAULT_DISPLAY=$(printf '%s\n' \
  'Executable=/placeholder/hydra' \
  'Identifier=hydra' \
  'Format=Mach-O thin (arm64)' \
  'CodeDirectory v=20500 size=1024 flags=0x10000(runtime) hashes=10+7 location=embedded' \
  "Authority=Developer ID Application: Example Corp (${TEST_TEAM_ID})" \
  'Authority=Developer ID Certification Authority' \
  'Authority=Apple Root CA' \
  'Timestamp=Jan 1, 2027 at 12:00:00 PM' \
  "TeamIdentifier=${TEST_TEAM_ID}")

DEFAULT_NOTARY_JSON="{\"id\":\"${TEST_SUBMISSION_ID}\",\"message\":\"Successfully received submission info\",\"status\":\"Accepted\"}"

cat >"$mock_bin/uname" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == -s ]]; then
  printf '%s\n' "${MOCK_UNAME:-Darwin}"
else
  printf '%s\n' "${MOCK_UNAME:-Darwin}"
fi
EOF

cat >"$mock_bin/file" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "${MOCK_FILE_DESC:-Mach-O 64-bit executable arm64}"
EOF

cat >"$mock_bin/sleep" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'sleep %s\n' "$*" >>"$MOCK_LOG"
EOF

cat >"$mock_bin/ditto" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'ditto %s\n' "$*" >>"$MOCK_LOG"
if [[ "${MOCK_DITTO_FAIL:-0}" == 1 ]]; then
  echo 'ditto simulated failure' >&2
  exit 1
fi
[[ $# -eq 5 && "$1" == -c && "$2" == -k && "$3" == --norsrc ]] || {
  echo "unexpected ditto args: $*" >&2
  exit 91
}
src=$4
archive=$5
[[ -f "$src" ]] || { echo "missing ditto source: $src" >&2; exit 91; }
case "$archive" in
  "$RUNNER_TEMP"/*.zip|"$RUNNER_TEMP"/*/*.zip) ;;
  *) echo "archive outside RUNNER_TEMP: $archive" >&2; exit 91 ;;
esac
printf 'ZIP:%s\n' "$(basename -- "$src")" >"$archive"
EOF

cat >"$mock_bin/security" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
sub=${1:-}
shift || true

# Only the search list can change. Never modify an existing keychain.
case "$sub" in
  list-keychains)
    [[ "$1 $2" == "-d user" ]] || exit 99
    if [[ $# == 2 ]]; then
      printf '    "/original path/a"\n    "/original path/b"\n'
    elif [[ $# == 6 && "$3" == -s && "$4" == "$(cat "$MOCK_STATE/kc_path")" && "$5" == '/original path/a' && "$6" == '/original path/b' ]]; then
      touch "$MOCK_STATE/added"
    elif [[ $# == 5 && "$3" == -s && "$4" == '/original path/a' && "$5" == '/original path/b' ]]; then
      rm -f "$MOCK_STATE/added"
    else
      exit 99
    fi
    exit 0
    ;;
  default-keychain)
    echo "FORBIDDEN user keychain mutation: security $sub" >&2
    exit 99
    ;;
esac
for arg in "$@"; do
  case "$arg" in
    *login.keychain*|*/Library/Keychains/*)
      echo "FORBIDDEN user keychain path: $arg" >&2
      exit 99
      ;;
  esac
done

assert_isolated_kc() {
  local kc=$1
  case "$kc" in
    "$RUNNER_TEMP"/*) ;;
    *) echo "keychain outside RUNNER_TEMP: $kc" >&2; exit 99 ;;
  esac
}

file_mode() {
  stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1"
}

case "$sub" in
  create-keychain)
    [[ $# -eq 3 && "$1" == -p && -n "$2" ]] || exit 92
    assert_isolated_kc "$3"
    printf 'security create-keychain %s\n' "$3" >>"$MOCK_LOG"
    printf '%s' "$2" >"$MOCK_STATE/kc_pass"
    printf '%s' "$3" >"$MOCK_STATE/kc_path"
    : >"$3"
    ;;
  set-keychain-settings)
    [[ $# -eq 3 && "$1" == -lut && "$2" == 3600 ]] || exit 92
    assert_isolated_kc "$3"
    [[ -f "$3" ]] || exit 92
    printf 'security set-keychain-settings %s\n' "$3" >>"$MOCK_LOG"
    ;;
  unlock-keychain)
    [[ $# -eq 3 && "$1" == -p ]] || exit 92
    assert_isolated_kc "$3"
    [[ "$2" == "$(cat "$MOCK_STATE/kc_pass")" ]] || exit 92
    [[ "$3" == "$(cat "$MOCK_STATE/kc_path")" ]] || exit 92
    printf 'security unlock-keychain %s\n' "$3" >>"$MOCK_LOG"
    ;;
  import)
    printf 'security import\n' >>"$MOCK_LOG"
    p12=${1:-}
    [[ -f "$p12" ]] || exit 92
    assert_isolated_kc "$p12"
    [[ "$(file_mode "$p12")" == 600 ]] || { echo "p12 not mode 600" >&2; exit 92; }
    cmp -s "$p12" "$MOCK_STATE/expected.p12" || { echo "decoded p12 mismatch" >&2; exit 92; }
    # Expect: <p12> -k <kc> -f pkcs12 -P <pass> -x -T /usr/bin/codesign -T /usr/bin/security
    [[ $# -eq 12 && "$2" == -k && "$4" == -f && "$5" == pkcs12 && "$6" == -P && "$8" == -x ]] || exit 92
    [[ "$9" == -T && "${10}" == /usr/bin/codesign && "${11}" == -T && "${12}" == /usr/bin/security ]] || exit 92
    [[ "$3" == "$(cat "$MOCK_STATE/kc_path")" ]] || exit 92
    [[ "$7" == "$EXPECTED_CERT_PASS" ]] || exit 92
    if [[ "${MOCK_SECURITY_IMPORT_FAIL:-0}" == 1 ]]; then
      echo "simulated import failure with secret $7" >&2
      exit 1
    fi
    echo '1 identity imported.'
    ;;
  set-key-partition-list)
    printf 'security set-key-partition-list\n' >>"$MOCK_LOG"
    [[ $# -eq 6 && "$1" == -S && "$2" == 'apple-tool:,apple:,codesign:' && "$3" == -s && "$4" == -k ]] || exit 92
    [[ "$5" == "$(cat "$MOCK_STATE/kc_pass")" ]] || exit 92
    [[ "$6" == "$(cat "$MOCK_STATE/kc_path")" ]] || exit 92
    if [[ "${MOCK_PARTITION_FAIL:-0}" == 1 ]]; then
      echo "simulated partition failure $5" >&2
      exit 1
    fi
    ;;
  find-certificate)
    [[ "$2" == 'Developer ID Certification Authority' && "$3" == "$(cat "$MOCK_STATE/kc_path")" && "${MOCK_NO_CHAIN:-0}" == 0 ]] || exit 92
    ;;
  find-identity)
    [[ -f "$MOCK_STATE/added" ]] || exit 92
    printf 'security find-identity\n' >>"$MOCK_LOG"
    [[ $# -eq 4 && "$1" == -v && "$2" == -p && "$3" == codesigning ]] || exit 92
    [[ "$4" == "$(cat "$MOCK_STATE/kc_path")" ]] || exit 92
    if [[ "${MOCK_FIND_IDENTITY_FAIL:-0}" == 1 ]]; then
      exit 1
    fi
    printf '%s\n' "$MOCK_IDENTITIES"
    ;;
  delete-keychain)
    [[ $# -eq 1 ]] || exit 92
    assert_isolated_kc "$1"
    printf 'security delete-keychain %s\n' "$1" >>"$MOCK_LOG"
    rm -f "$1"
    ;;
  *)
    echo "unexpected security subcommand: $sub" >&2
    exit 92
    ;;
esac
EOF

cat >"$mock_bin/codesign" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

case "${1:-}" in
  --force)
    # Signing: --force --sign <hash> --keychain <kc> --options runtime --timestamp <target>
    printf 'codesign sign\n' >>"$MOCK_LOG"
    [[ $# -eq 9 && "$2" == --sign && "$4" == --keychain && "$6" == --options && "$7" == runtime && "$8" == --timestamp ]] || {
      echo "unexpected codesign sign args: $*" >&2
      exit 93
    }
    [[ "$3" == "$EXPECTED_IDENTITY_HASH" ]] || { echo "unexpected sign identity: $3" >&2; exit 93; }
    [[ "$5" == "$(cat "$MOCK_STATE/kc_path")" && -f "$5" ]] || { echo "unexpected sign keychain: $5" >&2; exit 93; }
    [[ -f "$9" ]] || exit 93
    if [[ "${MOCK_CODESIGN_SIGN_FAIL:-0}" == 1 ]]; then
      echo 'simulated codesign failure' >&2
      exit 1
    fi
    printf 'SIGNED:%s\n' "$3" >>"$9"
    ;;
  --verify)
    if [[ "${4:-}" == --check-notarization ]]; then
      printf 'codesign gatekeeper-verify\n' >>"$MOCK_LOG"
      [[ $# -eq 6 && "$2" == --strict && "$3" == --verbose=4 ]] || exit 93
      expected_req="-R=anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] and certificate leaf[field.1.2.840.113635.100.6.1.13] and certificate leaf[subject.OU] = \"${EXPECTED_TEAM_ID}\" and notarized"
      [[ "$5" == "$expected_req" ]] || {
        echo "unexpected gatekeeper requirement: $5" >&2
        exit 93
      }
      [[ -f "$6" ]] || exit 93
      count_file="$MOCK_STATE/gk_count"
      count=0
      if [[ -f "$count_file" ]]; then count=$(cat "$count_file"); fi
      count=$((count + 1))
      printf '%d' "$count" >"$count_file"
      if (( count <= ${MOCK_GATEKEEPER_FAIL_UNTIL:-0} )); then
        echo 'test-requirement: code failed to satisfy specified code requirement(s)' >&2
        exit 3
      fi
      printf '%s: valid on disk\n%s: explicit requirement satisfied\n' "$6" "$6" >&2
    else
      printf 'codesign verify\n' >>"$MOCK_LOG"
      [[ $# -eq 4 && "$2" == --strict && "$3" == --verbose=4 && -f "$4" ]] || exit 93
      count_file="$MOCK_STATE/verify_count"
      count=0
      if [[ -f "$count_file" ]]; then count=$(cat "$count_file"); fi
      count=$((count + 1))
      printf '%d' "$count" >"$count_file"
      if [[ "${MOCK_VERIFY_FAIL_ON:-0}" == "$count" ]]; then
        echo 'code object is not signed at all' >&2
        exit 1
      fi
      printf '%s: valid on disk\n' "$4" >&2
    fi
    ;;
  --display)
    printf 'codesign display\n' >>"$MOCK_LOG"
    [[ $# -eq 3 && "$2" == --verbose=4 && -f "$3" ]] || exit 93
    if [[ "${MOCK_DISPLAY_FAIL:-0}" == 1 ]]; then
      exit 1
    fi
    count_file="$MOCK_STATE/display_count"
    count=0
    if [[ -f "$count_file" ]]; then count=$(cat "$count_file"); fi
    count=$((count + 1))
    printf '%d' "$count" >"$count_file"
    if [[ "${MOCK_DISPLAY_SECOND_OUT:-}" != "" && "$count" -ge 2 ]]; then
      printf '%s\n' "$MOCK_DISPLAY_SECOND_OUT" >&2
    else
      printf '%s\n' "$MOCK_DISPLAY_OUT" >&2
    fi
    ;;
  *)
    echo "unexpected codesign args: $*" >&2
    exit 93
    ;;
esac
EOF

cat >"$mock_bin/xcrun" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'xcrun notarytool submit\n' >>"$MOCK_LOG"
# Expect: notarytool submit <archive> --key <p8> --key-id <id> --issuer <uuid> --wait --timeout 30m --output-format json
[[ $# -eq 14 && "$1" == notarytool && "$2" == submit && "$4" == --key && "$6" == --key-id && "$8" == --issuer ]] || {
  echo "unexpected xcrun args: $*" >&2
  exit 94
}
[[ "${10}" == --wait && "${11}" == --timeout && "${12}" == 30m && "${13}" == --output-format && "${14}" == json ]] || {
  echo "unexpected notarytool flags: $*" >&2
  exit 94
}
archive=$3
p8=$5
kid=$7
iss=$9
[[ -f "$archive" ]] || { echo "missing archive: $archive" >&2; exit 94; }
[[ -f "$p8" ]] || { echo "missing p8: $p8" >&2; exit 94; }
mode=$(stat -f %Lp "$p8" 2>/dev/null || stat -c %a "$p8")
[[ "$mode" == 600 ]] || { echo "p8 not mode 600: $mode" >&2; exit 94; }
cmp -s "$p8" "$MOCK_STATE/expected.p8" || { echo "decoded p8 mismatch" >&2; exit 94; }
[[ "$kid" == "$EXPECTED_KEY_ID" ]] || exit 94
[[ "$iss" == "$EXPECTED_ISSUER_ID" ]] || exit 94
if [[ -n "${MOCK_NOTARY_STDERR:-}" ]]; then
  printf '%s\n' "$MOCK_NOTARY_STDERR" >&2
fi
if [[ -n "${MOCK_NOTARY_JSON:-}" ]]; then
  printf '%s\n' "$MOCK_NOTARY_JSON"
fi
exit "${MOCK_NOTARY_EXIT:-0}"
EOF

chmod +x "$mock_bin"/*

tests_run=0

reset_case() {
  rm -rf "$mock_state" "$tmp/out.txt" "$tmp/work"
  mkdir -p "$mock_state" "$tmp/work/dir with space"
  export MOCK_LOG="$mock_state/calls.log"
  export MOCK_STATE="$mock_state"
  : >"$MOCK_LOG"

  target="$tmp/work/dir with space/hydra"
  printf 'MACHO-ORIGINAL\n' >"$target"
  chmod 755 "$target"

  printf '%s' "$TEST_CERT_RAW" >"$mock_state/expected.p12"
  printf '%s' "$TEST_KEY_RAW" >"$mock_state/expected.p8"

  export EXPECTED_TEAM_ID="$TEST_TEAM_ID"
  export EXPECTED_IDENTITY_HASH="$TEST_IDENTITY_HASH"
  export EXPECTED_CERT_PASS="$TEST_CERT_PASS"
  export EXPECTED_KEY_ID="$TEST_KEY_ID"
  export EXPECTED_ISSUER_ID="$TEST_ISSUER_ID"

  export HYDRA_MAC_CERT_BASE64="$TEST_CERT_B64_MULTILINE"
  export HYDRA_MAC_CERT_PASSWORD="$TEST_CERT_PASS"
  export HYDRA_APPLE_TEAM_ID="$TEST_TEAM_ID"
  export HYDRA_APPLE_KEY_BASE64="$TEST_KEY_B64"
  export HYDRA_APPLE_KEY_ID="$TEST_KEY_ID"
  export HYDRA_APPLE_ISSUER_ID="$TEST_ISSUER_ID"

  export MOCK_UNAME='Darwin'
  export MOCK_FILE_DESC='Mach-O 64-bit executable arm64'
  export MOCK_IDENTITIES="$DEFAULT_IDENTITIES"
  export MOCK_DISPLAY_OUT="$DEFAULT_DISPLAY"
  export MOCK_DISPLAY_SECOND_OUT=''
  export MOCK_NOTARY_JSON="$DEFAULT_NOTARY_JSON"
  export MOCK_NOTARY_STDERR=''
  export MOCK_NOTARY_EXIT=0
  export MOCK_SECURITY_IMPORT_FAIL=0
  export MOCK_PARTITION_FAIL=0
  export MOCK_FIND_IDENTITY_FAIL=0
  export MOCK_CODESIGN_SIGN_FAIL=0
  export MOCK_VERIFY_FAIL_ON=0
  export MOCK_DISPLAY_FAIL=0
  export MOCK_DITTO_FAIL=0
  export MOCK_GATEKEEPER_FAIL_UNTIL=0
}

assert_clean_and_no_leaks() {
  local out_file=$1
  [[ ! -e "$mock_state/added" ]] || { echo "Search list not restored" >&2; exit 1; }
  local leftovers
  leftovers=$(find "$RUNNER_TEMP" -mindepth 1 -maxdepth 2 2>/dev/null || true)
  if [[ -n "$leftovers" ]]; then
    echo "FAIL: temporary artifacts left in RUNNER_TEMP: $leftovers" >&2
    exit 1
  fi
  local secret
  for secret in \
    "$TEST_CERT_RAW" \
    "$TEST_CERT_B64" \
    "$TEST_CERT_PASS" \
    'SYNTHETIC-P8-KEY-MATERIAL-DO-NOT-LOG' \
    "$TEST_KEY_B64" \
    "$TEST_KEY_ID" \
    "$TEST_ISSUER_ID"; do
    if grep -Fq -- "$secret" "$out_file"; then
      echo "FAIL: secret leaked to output" >&2
      exit 1
    fi
  done
  if [[ -f "$mock_state/kc_pass" ]]; then
    local kc_pass
    kc_pass=$(cat "$mock_state/kc_pass")
    if [[ -n "$kc_pass" ]] && grep -Fq -- "$kc_pass" "$out_file"; then
      echo "FAIL: temporary keychain password leaked to output" >&2
      exit 1
    fi
  fi
}

run_expect_success() {
  local desc=$1
  shift
  tests_run=$((tests_run + 1))
  if ! PATH="$mock_bin:$PATH" "$script" "$@" >"$tmp/out.txt" 2>&1; then
    echo "FAIL ($desc): expected success, got error:" >&2
    cat "$tmp/out.txt" >&2
    exit 1
  fi
  assert_clean_and_no_leaks "$tmp/out.txt"
}

run_expect_failure() {
  local desc=$1 expected_msg=$2 expected_rc=${3:-1}
  shift 3
  tests_run=$((tests_run + 1))
  local rc=0
  PATH="$mock_bin:$PATH" "$script" "$@" >"$tmp/out.txt" 2>&1 || rc=$?
  if (( rc == 0 )); then
    echo "FAIL ($desc): expected failure, succeeded unexpectedly" >&2
    cat "$tmp/out.txt" >&2
    exit 1
  fi
  if [[ "$expected_rc" != any && "$rc" -ne "$expected_rc" ]]; then
    echo "FAIL ($desc): expected exit $expected_rc, got $rc" >&2
    cat "$tmp/out.txt" >&2
    exit 1
  fi
  if ! grep -Fq -- "$expected_msg" "$tmp/out.txt"; then
    echo "FAIL ($desc): expected message '$expected_msg', got:" >&2
    cat "$tmp/out.txt" >&2
    exit 1
  fi
  assert_clean_and_no_leaks "$tmp/out.txt"
}

# 1. Happy path: signs in place, notarizes, verifies, cleans up, no secret leaks.
reset_case
run_expect_success 'happy path arm64' "$target"
grep -qx "SIGNED:${TEST_IDENTITY_HASH}" "$target"
grep -Fq "Signed, notarized, and verified hydra (submission ${TEST_SUBMISSION_ID})" "$tmp/out.txt"
grep -q '^security delete-keychain ' "$MOCK_LOG"
grep -q '^codesign sign$' "$MOCK_LOG"
grep -q '^xcrun notarytool submit$' "$MOCK_LOG"
grep -q '^codesign gatekeeper-verify$' "$MOCK_LOG"
if grep -q '^sleep ' "$MOCK_LOG"; then
  echo 'FAIL: unexpected sleep on immediate Gatekeeper verification success' >&2
  exit 1
fi

# 2. Happy path: x86_64 and universal Mach-O + Gatekeeper propagation retry.
reset_case
export MOCK_FILE_DESC='Mach-O 64-bit executable x86_64'
export MOCK_GATEKEEPER_FAIL_UNTIL=1
run_expect_success 'happy path x86_64 with one Gatekeeper retry' "$target"
grep -q '^sleep 5$' "$MOCK_LOG"

reset_case
export MOCK_FILE_DESC='Mach-O universal binary with 2 architectures: [x86_64] [arm64]'
run_expect_success 'happy path universal binary' "$target"

# 3. CLI and target validation failures.
reset_case
run_expect_failure 'no args' 'Usage: scripts/sign-macos.sh PATH_TO_BINARY' 2
run_expect_failure 'too many args' 'Usage: scripts/sign-macos.sh PATH_TO_BINARY' 2 "$target" extra
run_expect_failure 'missing file' 'Target binary not found' 1 "$tmp/work/does-not-exist"
ln -s "$target" "$tmp/work/hydra-link"
run_expect_failure 'symlink target' 'Refusing to sign symlink' 1 "$tmp/work/hydra-link"

reset_case
export MOCK_FILE_DESC='ELF 64-bit LSB pie executable, x86-64'
run_expect_failure 'non-Mach-O target' 'not a macOS Mach-O executable' 1 "$target"

reset_case
export MOCK_UNAME='Linux'
run_expect_failure 'non-Darwin host' 'must run on Darwin' 1 "$target"

# 4. Missing required environment variables.
for var in \
  HYDRA_MAC_CERT_BASE64 \
  HYDRA_MAC_CERT_PASSWORD \
  HYDRA_APPLE_TEAM_ID \
  HYDRA_APPLE_KEY_BASE64 \
  HYDRA_APPLE_KEY_ID \
  HYDRA_APPLE_ISSUER_ID; do
  reset_case
  unset "$var"
  run_expect_failure "missing $var" "$var" 1 "$target"
done

# 5. Malformed environment variable values (fail closed).
reset_case
export HYDRA_APPLE_TEAM_ID='badteam'
run_expect_failure 'invalid team id' 'Invalid HYDRA_APPLE_TEAM_ID format' 1 "$target"

reset_case
export HYDRA_APPLE_TEAM_ID='AB12CD34EF" or true'
run_expect_failure 'team id injection' 'Invalid HYDRA_APPLE_TEAM_ID format' 1 "$target"

reset_case
export HYDRA_APPLE_KEY_ID='bad key!'
run_expect_failure 'invalid key id' 'Invalid HYDRA_APPLE_KEY_ID format' 1 "$target"

reset_case
export HYDRA_APPLE_ISSUER_ID='not-a-uuid'
run_expect_failure 'invalid issuer id' 'Invalid HYDRA_APPLE_ISSUER_ID format' 1 "$target"

reset_case
export HYDRA_MAC_CERT_BASE64='not!valid!base64!'
run_expect_failure 'invalid cert base64' 'Invalid base64 encoding in HYDRA_MAC_CERT_BASE64' 1 "$target"

reset_case
export HYDRA_MAC_CERT_BASE64='aGVsbG8'
run_expect_failure 'unpadded cert base64' 'Invalid base64 encoding in HYDRA_MAC_CERT_BASE64' 1 "$target"

reset_case
HYDRA_APPLE_KEY_BASE64=$(printf 'not-a-pem-key' | base64 | tr -d '\n')
export HYDRA_APPLE_KEY_BASE64
run_expect_failure 'non-PEM p8 key' 'does not contain a valid PEM private key' 1 "$target"

# 6. Keychain & identity discovery failures (verify cleanup + no password leak!).
reset_case
export MOCK_SECURITY_IMPORT_FAIL=1
run_expect_failure 'pkcs12 import failure' 'Failed to import PKCS#12 certificate' 1 "$target"
grep -q '^security delete-keychain ' "$MOCK_LOG"

reset_case
export MOCK_PARTITION_FAIL=1
run_expect_failure 'partition list failure' 'Failed to configure temporary keychain partition list' 1 "$target"
grep -q '^security delete-keychain ' "$MOCK_LOG"

reset_case
export MOCK_IDENTITIES='     0 valid identities found'
run_expect_failure 'no valid identity' "No valid Developer ID Application signing identity found for team ${TEST_TEAM_ID}" 1 "$target"
grep -q '^security delete-keychain ' "$MOCK_LOG"

reset_case
export MOCK_IDENTITIES="  1) ${TEST_IDENTITY_HASH} \"Developer ID Application: Other Corp (ZZZZ999999)\""
run_expect_failure 'wrong team identity' "No valid Developer ID Application signing identity found for team ${TEST_TEAM_ID}" 1 "$target"

reset_case
export MOCK_IDENTITIES="  1) ${TEST_IDENTITY_HASH} \"Apple Development: Example Corp (${TEST_TEAM_ID})\""
run_expect_failure 'non-Developer-ID identity' "No valid Developer ID Application signing identity found for team ${TEST_TEAM_ID}" 1 "$target"

reset_case
MOCK_IDENTITIES=$(printf '  1) %s "Developer ID Application: Example Corp (%s)"\n  2) FEDCBA9876543210FEDCBA9876543210FEDCBA98 "Developer ID Application: Example Corp (%s)"\n     2 valid identities found' \
  "$TEST_IDENTITY_HASH" "$TEST_TEAM_ID" "$TEST_TEAM_ID")
export MOCK_IDENTITIES
run_expect_failure 'ambiguous multiple identities' 'Multiple Developer ID Application signing identities found' 1 "$target"

# 7. Signing & archiving failures.
reset_case
export MOCK_CODESIGN_SIGN_FAIL=1
run_expect_failure 'codesign sign failure' 'codesign failed' 1 "$target"
grep -q '^security delete-keychain ' "$MOCK_LOG"

reset_case
export MOCK_DITTO_FAIL=1
run_expect_failure 'ditto archive failure' 'Failed to create temporary notarization archive' 1 "$target"

# 8. Notarization failure cases (including secret non-leakage even if notarytool stderr mentions IDs).
reset_case
export MOCK_NOTARY_JSON="{\"id\":\"${TEST_SUBMISSION_ID}\",\"status\":\"Invalid\"}"
export MOCK_NOTARY_STDERR="debug key=${TEST_KEY_ID} issuer=${TEST_ISSUER_ID}"
run_expect_failure 'notarization Invalid' "Apple notarization not accepted (status: Invalid, id: ${TEST_SUBMISSION_ID})" 1 "$target"

reset_case
export MOCK_NOTARY_JSON="{\"id\":\"${TEST_SUBMISSION_ID}\",\"status\":\"Rejected\"}"
run_expect_failure 'notarization Rejected' "Apple notarization not accepted (status: Rejected, id: ${TEST_SUBMISSION_ID})" 1 "$target"

reset_case
export MOCK_NOTARY_JSON='{"id":"abc"}'
run_expect_failure 'notarization missing status' 'Apple notarization submission failed' 1 "$target"

reset_case
export MOCK_NOTARY_JSON='not json at all'
export MOCK_NOTARY_EXIT=1
export MOCK_NOTARY_STDERR="auth error key=${TEST_KEY_ID} issuer=${TEST_ISSUER_ID}"
run_expect_failure 'notarytool non-zero exit' 'Apple notarization submission failed (exit 1)' 1 "$target"

# 9. Post-signing & post-notarization verification failures.
reset_case
export MOCK_VERIFY_FAIL_ON=1
run_expect_failure 'pre-notary strict verify failure' 'Strict code signature verification failed' 1 "$target"

reset_case
export MOCK_VERIFY_FAIL_ON=2
run_expect_failure 'post-notary strict verify failure' 'Strict code signature verification failed' 1 "$target"

reset_case
MOCK_DISPLAY_OUT=$(printf '%s\n' "$DEFAULT_DISPLAY" | sed "s/TeamIdentifier=${TEST_TEAM_ID}/TeamIdentifier=ZZZZ999999/")
export MOCK_DISPLAY_OUT
run_expect_failure 'wrong TeamIdentifier' "Unexpected TeamIdentifier in code signature (expected ${TEST_TEAM_ID})" 1 "$target"

reset_case
MOCK_DISPLAY_SECOND_OUT=$(printf '%s\n' "$DEFAULT_DISPLAY" | sed "s/TeamIdentifier=${TEST_TEAM_ID}/TeamIdentifier=ZZZZ999999/")
export MOCK_DISPLAY_SECOND_OUT
run_expect_failure 'post-notary wrong TeamIdentifier' "Unexpected TeamIdentifier in code signature (expected ${TEST_TEAM_ID})" 1 "$target"

reset_case
MOCK_DISPLAY_OUT=$(printf '%s\n' "$DEFAULT_DISPLAY" | sed "s/Developer ID Application/Apple Development/")
export MOCK_DISPLAY_OUT
run_expect_failure 'wrong leaf Authority' 'not signed with a Developer ID Application certificate' 1 "$target"

reset_case
MOCK_DISPLAY_OUT=$(printf '%s\n' "$DEFAULT_DISPLAY" | sed 's/flags=0x10000(runtime)/flags=0x0(none)/')
export MOCK_DISPLAY_OUT
run_expect_failure 'missing hardened runtime' 'missing hardened runtime flag' 1 "$target"

reset_case
MOCK_DISPLAY_OUT=$(printf '%s\n' "$DEFAULT_DISPLAY" | sed 's/^Timestamp=.*/Signed Time=Jan 1, 2027 at 12:00:00 PM/')
export MOCK_DISPLAY_OUT
run_expect_failure 'missing secure timestamp' 'missing a secure timestamp' 1 "$target"

reset_case
export MOCK_GATEKEEPER_FAIL_UNTIL=13
run_expect_failure 'Gatekeeper notarization rejected' 'Gatekeeper notarization verification failed' 1 "$target"

reset_case
export MOCK_NO_CHAIN=1
run_expect_failure 'incomplete certificate chain' 'Include the Developer ID intermediate' 1 "$target"
unset MOCK_NO_CHAIN

# 10. Missing required command fails closed.
reset_case
restricted_path="$tmp/restricted-bin"
mkdir -p "$restricted_path"
printf '#!/bin/sh\necho Darwin\n' >"$restricted_path/uname"
chmod +x "$restricted_path/uname"
tests_run=$((tests_run + 1))
rc=0
PATH="$restricted_path" /bin/bash "$script" "$target" >"$tmp/out.txt" 2>&1 || rc=$?
if (( rc == 0 )) || ! grep -Fq 'Required command not found:' "$tmp/out.txt"; then
  echo 'FAIL (missing required command): expected failure' >&2
  cat "$tmp/out.txt" >&2
  exit 1
fi
assert_clean_and_no_leaks "$tmp/out.txt"

printf 'macOS signing tests passed (%d cases)\n' "$tests_run"
