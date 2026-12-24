#!/usr/bin/env bash
# Build libwnck 43.3 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
for change in "$SCRIPT_DIR"/patches/*.patch; do
    patch --fuzz=0 -p1 -d "$PKG_SRC" < "$change"
done
# GLib code casts callbacks to types with more arguments; see
# docs/sdk-workarounds.md#callback-casts.
PKG_CFLAGS="--kandelo-callback-casts"
kandelo_upstream_meson -Dintrospection=disabled -Dstartup_notification=enabled \
    -Dinstall_tools=false
kandelo_upstream_ninja
kandelo_upstream_install_library
