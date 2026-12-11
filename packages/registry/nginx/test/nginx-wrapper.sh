#!/bin/bash
# The upstream launcher runs in its checkout, outside Kandelo's node_modules.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
loader="$SCRIPT_DIR/../../../../node_modules/tsx/dist/loader.mjs"
if [ "${1:-}" = --guest-test ]; then
    shift
    exec node --experimental-wasm-exnref --import "$loader" "$SCRIPT_DIR/nginx-guest-test.ts" "$@"
fi
exec node --import "$loader" "$SCRIPT_DIR/nginx-wrapper.ts" "$@"
