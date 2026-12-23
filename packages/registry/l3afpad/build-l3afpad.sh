#!/usr/bin/env bash
# Build l3afpad 0.8.18.1.11 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
patch --fuzz=0 -p1 -d "$PKG_SRC" < "$SCRIPT_DIR/patches/0001-return-event-results.patch"
# GLib code casts callbacks to types with more arguments; see
# docs/sdk-workarounds.md#callback-casts.
PKG_CFLAGS="-O2 --kandelo-callback-casts"
# The release is a source archive without generated files.
(cd "$PKG_SRC" && ./autogen.sh)
kandelo_upstream_configure
kandelo_upstream_make
source "$REPO_ROOT/scripts/upstream-program.sh"
kandelo_upstream_stage
kandelo_upstream_programs l3afpad
kandelo_upstream_data l3afpad-data.zip
