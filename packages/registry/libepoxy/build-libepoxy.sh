#!/usr/bin/env bash
# Build libepoxy 1.5.10 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
patch --fuzz=0 -p1 -d "$PKG_SRC" < "$SCRIPT_DIR/patches/0001-use-a-statically-linked-egl.patch"
kandelo_upstream_meson -Dglx=yes -Degl=yes -Dx11=true -Dtests=false
kandelo_upstream_ninja
kandelo_upstream_install_library
