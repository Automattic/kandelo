#!/usr/bin/env bash
# Build pcmanfm 1.4.0 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# GLib code casts callbacks to types with more arguments; see
# docs/sdk-workarounds.md#callback-casts.
PKG_CFLAGS="-O2 --kandelo-callback-casts"
# The release is a source archive without generated files.
(cd "$PKG_SRC" && ./autogen.sh)
kandelo_upstream_configure --with-gtk=3
source "$REPO_ROOT/scripts/upstream-program.sh"
EXPORTS="$(kandelo_upstream_module_exports "$WASM_POSIX_DEP_RUNTIME_LIBRARY_IMPORTS")"
kandelo_upstream_make LDFLAGS="$PKG_DEP_LDFLAGS $EXPORTS"
kandelo_upstream_stage
kandelo_upstream_programs pcmanfm
kandelo_upstream_data pcmanfm-data.zip
