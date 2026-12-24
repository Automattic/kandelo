#!/usr/bin/env bash
# Build keybinder 0.3.2 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# GLib code casts callbacks to types with more arguments; see
# docs/sdk-workarounds.md#callback-casts.
PKG_CFLAGS="-O2 --kandelo-callback-casts"
kandelo_upstream_configure --disable-introspection --disable-gtk-doc
kandelo_upstream_make SUBDIRS=libkeybinder
kandelo_upstream_install_library SUBDIRS=libkeybinder
