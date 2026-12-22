#!/usr/bin/env bash
# Starts ServCat on an empty database and runs the browser tests in e2e/.
#
#   E2E_DATABASE_URL  the empty database, e.g. mysql://root:testroot@127.0.0.1:33307/servcat_e2e
#   E2E_DOCKER=1      run the browser in Playwright's container instead of with
#                     this machine's Node (Linux only: it shares the host's network)
set -euo pipefail
cd "$(dirname "$0")/.."
: "${E2E_DATABASE_URL:?set it to an empty database; see TESTING.md}"

port=${E2E_PORT:-18080}
export E2E_BASE_URL="http://127.0.0.1:$port" E2E_WEBHOOK_PORT="${E2E_WEBHOOK_PORT:-18099}"
E2E_PASSWORD="e2e-$(head -c 12 /dev/urandom | od -An -tx1 | tr -d ' \n')"
export E2E_PASSWORD

cargo build --bin servcat-server
work=$(mktemp -d)
env -i PATH="$PATH" HOME="$work" DATABASE_URL="$E2E_DATABASE_URL" SERVER_BIND_ADDR="127.0.0.1:$port" \
  JWT_SIGNING_SECRET="$E2E_PASSWORD-$E2E_PASSWORD-$E2E_PASSWORD" UPLOADS_DIR="$work/uploads" \
  BOOTSTRAP_ADMIN_EMAIL=admin@example.com BOOTSTRAP_ADMIN_PASSWORD="$E2E_PASSWORD" \
  SEED_DEMO_DATA=true DEMO_USER_PASSWORD="$E2E_PASSWORD" \
  WEBHOOK_URL="http://127.0.0.1:$E2E_WEBHOOK_PORT/tickets" RUST_LOG=info \
  "$PWD/target/debug/servcat-server" > "$work/server.log" 2>&1 &
server=$!
trap 'kill "$server" 2> /dev/null || true; rm -rf "$work"' EXIT
for _ in $(seq 120); do
  curl -fs "$E2E_BASE_URL/health/ready" > /dev/null && break
  kill -0 "$server" 2> /dev/null || { cat "$work/server.log"; exit 1; }
  sleep 0.5
done

cd e2e
if [ -n "${E2E_DOCKER:-}" ]; then
  version=$(sed -n 's/.*"@playwright\/test": "\(.*\)".*/\1/p' package.json)
  run=(docker run --rm --network host --ipc host --user "$(id -u):$(id -g)" -e HOME=/tmp
    -e E2E_BASE_URL -e E2E_WEBHOOK_PORT -e E2E_PASSWORD -v "$PWD:/e2e" -w /e2e
    "mcr.microsoft.com/playwright:v$version-noble")
else
  run=()
fi
if ! "${run[@]}" sh -c '[ -d node_modules ] || npm ci --no-fund --no-audit; npx playwright test "$@"' sh "$@"; then
  tail -n 30 "$work/server.log"
  exit 1
fi
