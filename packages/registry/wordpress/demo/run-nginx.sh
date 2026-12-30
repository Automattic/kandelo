#!/usr/bin/env bash
#
# Build (if needed) and run WordPress behind nginx + PHP-FPM on kandelo.
# Uses SQLite for storage (no MariaDB needed).
#
# Usage:
#   bash packages/registry/wordpress/demo/run-nginx.sh [port]
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../../.." && pwd)"

echo "=== WordPress + nginx + PHP-FPM on kandelo ==="

# Step 1: Kernel wasm + musl sysroot
if ! "$REPO_ROOT/scripts/resolve-binary.sh" kernel.wasm >/dev/null 2>&1 || \
   [ ! -f "$REPO_ROOT/sysroot/lib/libc.a" ]; then
    echo "--- Building kernel + sysroot ---"
    bash "$REPO_ROOT/run.sh" setup
else
    echo "--- Kernel + sysroot: OK ---"
fi

# Step 2: SDK tools
if ! command -v wasm32-kandelo-cc &>/dev/null; then
    echo "--- Installing SDK tools ---"
    cd "$REPO_ROOT/sdk" && npm link && cd "$REPO_ROOT"
else
    echo "--- SDK tools: OK ---"
fi

# Step 3: WordPress VFS image
if ! "$REPO_ROOT/scripts/resolve-binary.sh" programs/wordpress.kandelo-disk >/dev/null 2>&1; then
    echo "--- Building WordPress VFS image ---"
    bash "$REPO_ROOT/run.sh" build wp-vfs
else
    echo "--- WordPress VFS image: OK ---"
fi

# Step 4: Host dependencies
if [ ! -d "$REPO_ROOT/node_modules" ]; then
    echo "--- Installing host dependencies ---"
    cd "$REPO_ROOT" && npm install && cd "$REPO_ROOT"
fi

echo ""
echo "--- Starting WordPress behind nginx + PHP-FPM ---"
exec npx tsx "$SCRIPT_DIR/serve-nginx.ts" "$@"
