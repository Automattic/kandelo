#!/usr/bin/env bash
#
# Build a WordPress VFS image for the browser demo.
# Produces: apps/browser-demos/public/wordpress.kandelo-disk
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"

cd "$REPO_ROOT"

echo "==> Building WordPress VFS image..."
VFS_OUTPUT="${1:-$REPO_ROOT/apps/browser-demos/public/wordpress.kandelo-disk}"
npx tsx "$SCRIPT_DIR/build-wp-vfs-image.ts" "$VFS_OUTPUT"

echo "==> Done."
ls -lh "$VFS_OUTPUT"
