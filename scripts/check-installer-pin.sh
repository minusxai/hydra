#!/usr/bin/env bash
# The site and both installer entry points must promote the same verified bytes.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version=//p' docs/install.sh)
pin=$(sed -n 's/^manifest_sha256=//p' docs/install.sh)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && $pin =~ ^[a-f0-9]{64}$ ]]
[[ $(awk -F"'" '/^ +\$version = / {print $2}' docs/install.ps1) == "$version" ]]
[[ $(awk -F"'" '/^ +\$manifestSha256 = / {print $2}' docs/install.ps1) == "$pin" ]]

# The original public release predates attestations. Remove this pin at promotion.
if [[ $version == 0.4.0 ]]; then
  [[ $pin == 414c022686434913564735697b5d22931b1513d6e4ab495d5465105d7f8f41e9 ]]
else
  scripts/verify-release.sh "v$version" | grep -Fx "$pin  SHA256SUMS.txt"
fi
echo "Installer pins match v$version"
