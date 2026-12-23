#!/usr/bin/env bash
# Build fast_float 8.1.0 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
mkdir -p "$PKG_OUT/include"
cp -R "$PKG_SRC/include/fast_float" "$PKG_OUT/include/"
