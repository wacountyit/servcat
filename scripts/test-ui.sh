#!/usr/bin/env bash
# Runs the workflow editor's tests in a headless Chrome or Chromium.
set -euo pipefail
cd "$(dirname "$0")/.."

for name in "${CHROME:-}" google-chrome chromium chromium-browser; do
  if [ -n "$name" ] && command -v "$name" > /dev/null; then browser=$name; break; fi
done
: "${browser:?needs Chrome or Chromium; set CHROME to its path}"

profile=$(mktemp -d)
trap 'rm -rf "$profile"' EXIT
page=$(timeout 60 "$browser" --headless --no-sandbox --disable-gpu --user-data-dir="$profile" \
  --virtual-time-budget=20000 --dump-dom "file://$PWD/crates/server/tests-ui/editor.html" 2> /dev/null)
result=$(grep -Pzo '(?s)<pre id="result">.*?</pre>' <<< "$page" | tr -d '\0' | sed 's/<[^>]*>//g')
echo "$result"
[[ $result == PASSED* ]]
