#!/usr/bin/env bash
# Build lxterminal 0.4.1 for Kandelo through the package resolver.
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
kandelo_upstream_configure --enable-gtk3
kandelo_upstream_make
source "$REPO_ROOT/scripts/upstream-program.sh"
kandelo_upstream_stage
kandelo_upstream_programs lxterminal
kandelo_upstream_data lxterminal-data.zip
