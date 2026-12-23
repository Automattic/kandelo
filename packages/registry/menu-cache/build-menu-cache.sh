#!/usr/bin/env bash
# Build menu-cache 1.1.1 for Kandelo through the package resolver.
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
kandelo_upstream_configure --disable-gtk-doc
kandelo_upstream_make
source "$REPO_ROOT/scripts/upstream-program.sh"
for program in menu-cached menu-cache-gen; do
    cp "$PKG_BUILD"/menu-cache-*/"$program" "$KANDELO_PACKAGE_WORK_DIR/$program.wasm"
    install_local_binary menu-cache "$KANDELO_PACKAGE_WORK_DIR/$program.wasm" "$program.wasm"
done
