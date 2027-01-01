#!/usr/bin/env bash
# Verify one immutable release before promoting its checksum pin to the site.
set -euo pipefail
tag=${1:-}
if [[ ! $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[a-zA-Z0-9.-]+)?$ ]]; then
  echo "Usage: scripts/verify-release.sh vX.Y.Z" >&2
  exit 2
fi
repo=minusxai/hydra
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
gh release verify "$tag" -R "$repo"
commit=$(gh api "repos/$repo/commits/$tag" --jq .sha)
[[ $commit =~ ^[0-9a-f]{40}$ ]] || { echo "Invalid tag commit" >&2; exit 1; }
gh release download "$tag" -R "$repo" --pattern SHA256SUMS.txt --pattern "hydra-$tag-*"
for suffix in SHA256SUMS.txt darwin-{arm64,x64}.tar.gz linux-{arm64,x64}.tar.gz win32-x64.zip client-bundle.tar.gz; do
  file=$suffix
  if [[ $file != SHA256SUMS.txt ]]; then file="hydra-$tag-$suffix"; fi
  gh release verify-asset "$tag" "$file" -R "$repo"
  gh attestation verify "$file" --repo "$repo" --deny-self-hosted-runners \
    --signer-workflow "$repo/.github/workflows/release.yml" \
    --source-ref "refs/tags/$tag" --source-digest "$commit"
done
# Compare the complete manifest, including exact filenames and ordering.
export LC_ALL=C
if command -v sha256sum >/dev/null; then hash=(sha256sum); else hash=(shasum -a 256); fi
"${hash[@]}" hydra-* | cmp - SHA256SUMS.txt
echo "Verified $tag at $commit. Installer manifest pin:"
"${hash[@]}" SHA256SUMS.txt
