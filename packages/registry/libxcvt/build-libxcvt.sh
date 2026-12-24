#!/usr/bin/env bash
# Build libxcvt 0.1.3 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
patch --fuzz=0 -p1 -d "$PKG_SRC" \
    < "$SCRIPT_DIR/patches/0001-build-follow-default-library.patch"
kandelo_upstream_meson
kandelo_upstream_ninja
kandelo_upstream_install_library
rm -rf "$PKG_OUT/bin" "$PKG_OUT/share"
