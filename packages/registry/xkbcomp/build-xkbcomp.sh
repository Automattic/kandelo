#!/usr/bin/env bash
# Build xkbcomp 1.5.0 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
kandelo_upstream_configure
kandelo_upstream_make
source "$REPO_ROOT/scripts/install-local-binary.sh"
cp "$PKG_BUILD/xkbcomp" "$PKG_BUILD/xkbcomp.wasm"
install_local_binary xkbcomp "$PKG_BUILD/xkbcomp.wasm" xkbcomp.wasm
