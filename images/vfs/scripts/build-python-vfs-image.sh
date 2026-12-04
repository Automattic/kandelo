#!/usr/bin/env bash
#
# Build a Python stdlib VFS image for the browser demo.
# Produces: apps/browser-demos/public/python.kandelo-disk
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"

cd "$REPO_ROOT"

echo "==> Building Python VFS image..."
npx tsx "$SCRIPT_DIR/build-python-vfs-image.ts"

echo "==> Done."
ls -lh apps/browser-demos/public/python.kandelo-disk
