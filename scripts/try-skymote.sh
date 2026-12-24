#!/usr/bin/env bash
# Start the Workers of a Skymote checkout with the model of its tests, and run a command with their address.
# Usage: try-skymote.sh <checkout> <command> [argument ...]
set -euo pipefail

checkout=$(realpath "$1")
shift
state=$(mktemp -d)
port=${PORT:-18787}

(
  cd "$checkout"
  CI=1 WRANGLER_SEND_METRICS=false exec setsid nix develop -c npx wrangler dev \
    -c packages/skymote/test/worker/wrangler.jsonc -c packages/script-worker/wrangler.jsonc \
    --port "$port" --inspector-port "$((port + 1))" --persist-to "$state" --local
) >"$state/log" 2>&1 &
server=$!
trap 'kill -- "-$server" || true; wait "$server" || true; rm -rf "$state"' EXIT

for _ in {1..180}; do
  # It answers, and wants a token.
  if [ "$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$port")" = 401 ]; then
    ACP_CLI_SKYMOTE=127.0.0.1:$port "$@"
    exit
  fi
  sleep 0.5
done
cat "$state/log" >&2
exit 1
