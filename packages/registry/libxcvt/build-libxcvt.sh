#!/usr/bin/env bash
# Build libxcvt 0.1.3 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
kandelo_upstream_meson
# Upstream builds a shared library whatever the default library type is, so
# archive its object. The cvt program would link the shared one; skip it.
kandelo_upstream_ninja lib/libxcvt.so.0.1.3
mkdir -p "$PKG_STAGE/usr/lib"
wasm32posix-ar rcs "$PKG_STAGE/usr/lib/libxcvt.a" "$PKG_BUILD"/lib/libxcvt.so.0.1.3.p/*.o
kandelo_upstream_install_library --tags devel
