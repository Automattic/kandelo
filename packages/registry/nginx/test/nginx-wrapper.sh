#!/bin/bash
# The upstream launcher runs in its checkout, outside Kandelo's node_modules.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
exec node --import "$SCRIPT_DIR/../../../../node_modules/tsx/dist/loader.mjs" "$SCRIPT_DIR/nginx-wrapper.ts" "$@"
