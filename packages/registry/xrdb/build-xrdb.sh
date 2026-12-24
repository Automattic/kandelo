#!/usr/bin/env bash
# Build xrdb 1.2.3 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
kandelo_upstream_configure --with-cpp=/usr/bin/cpp
kandelo_upstream_make
source "$REPO_ROOT/scripts/install-local-binary.sh"
cp "$PKG_BUILD/xrdb" "$PKG_BUILD/xrdb.wasm"
install_local_binary xrdb "$PKG_BUILD/xrdb.wasm" xrdb.wasm
