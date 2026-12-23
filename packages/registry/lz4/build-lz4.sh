#!/usr/bin/env bash
# Build lz4 1.10.0 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# The Meson project is in a subdirectory of the release.
PKG_SRC="$PKG_SRC/build/meson"
kandelo_upstream_meson -Dprograms=false -Dtests=false -Dcontrib=false -Dexamples=false
kandelo_upstream_ninja
kandelo_upstream_install_library
