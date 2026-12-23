#!/usr/bin/env bash
# Build xrandr 1.5.4 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
kandelo_upstream_configure
kandelo_upstream_make
source "$REPO_ROOT/scripts/install-local-binary.sh"
cp "$PKG_BUILD/xrandr" "$PKG_BUILD/xrandr.wasm"
install_local_binary xrandr "$PKG_BUILD/xrandr.wasm" xrandr.wasm
