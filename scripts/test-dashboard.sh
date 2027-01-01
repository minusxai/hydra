#!/usr/bin/env bash
# Run the shipped dashboard with a local fixture instead of polling a hub.
set -euo pipefail
cd "$(dirname "$0")/.."
chrome=${CHROME_BIN:-}
if [[ -z $chrome ]]; then
  for name in chromium chromium-browser google-chrome google-chrome-stable "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"; do
    if command -v "$name" >/dev/null; then chrome=$name; break; fi
  done
fi
if [[ -z $chrome ]]; then echo "Install Chromium or set CHROME_BIN" >&2; exit 1; fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
grep -qx 'poll()' apps/dashboard/app.js
{
  sed '/\/\* __HYDRA_STYLES__ \*\//,$d' apps/dashboard/index.html
  cat apps/dashboard/styles.css
  sed -n '/\/\* __HYDRA_STYLES__ \*\//,/\/\* __HYDRA_APP__ \*\//p' apps/dashboard/index.html \
    | sed '1d;$d'
  sed '/^poll()$/d' apps/dashboard/app.js
  echo '</script>'
  cat test/dashboard.browser.html
  echo '</body></html>'
} > "$tmp/dashboard.html"
if grep -q '__HYDRA_' "$tmp/dashboard.html"; then
  echo "Dashboard markers were not expanded" >&2
  exit 1
fi
flags=(--headless --disable-gpu --no-first-run --disable-background-networking
  --disable-component-update --disable-extensions --disable-sync --disable-dev-shm-usage
  --host-resolver-rules='MAP * ~NOTFOUND' --user-data-dir="$tmp/profile"
  --virtual-time-budget=5000 --dump-dom)
# These throwaway fixtures never need access to the login keychain.
if [[ $OSTYPE == darwin* ]]; then flags+=(--use-mock-keychain); fi
if [[ -f /.dockerenv ]]; then flags+=(--no-sandbox); fi
run_page() {
  local page attempt browser
  page="file://$(cd "$tmp" && pwd)/$1.html"
  # The page needs a few seconds. Chromium itself can hang before it dumps the page.
  for attempt in 1 2; do
    rm -rf "$tmp/profile"
    "$chrome" "${flags[@]}" "$page" > "$tmp/result" 2> "$tmp/chrome.log" &
    browser=$!
    for ((i = 0; i < 240; i++)); do kill -0 "$browser" 2>/dev/null || break; sleep 0.25; done
    if ! kill -0 "$browser" 2>/dev/null; then
      wait "$browser" || { tail -15 "$tmp/chrome.log" >&2; exit 1; }
      break
    fi
    kill -9 "$browser"; wait "$browser" 2>/dev/null || true
    echo "Chromium hung for 60 seconds (attempt $attempt)" >&2
    [[ $attempt == 1 ]] || exit 1
  done
  if ! grep -q "^<html [^>]*data-$2=\"passed\"" "$tmp/result"; then
    grep -A30 '<pre id="failure">' "$tmp/result" >&2 || tail -12 "$tmp/chrome.log" >&2
    exit 1
  fi
  grep -oE '[0-9]+ (browser tests|site assertions) passed' "$tmp/result"
}

run_page dashboard dashboard
cp docs/home.css docs/home.js "$tmp/"
for name in index state-model; do
  {
    sed '/^<\/body>/,$d' "docs/$name.html"
    cat test/site.browser.html
    echo '</body></html>'
  } > "$tmp/$name.html"
  run_page "$name" check
done

# Exercise the generated runner page with its actual search data and scripts.
cp docs/docs/*.js docs/docs/guide.css "$tmp/"
{
  sed '/^<\/body>/,$d' docs/docs/runner.html
  cat test/docs.browser.html
  echo '</body></html>'
} > "$tmp/runner.html"
run_page runner check
