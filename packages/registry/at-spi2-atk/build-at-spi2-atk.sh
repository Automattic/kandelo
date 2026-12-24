#!/usr/bin/env bash
# Build at-spi2-atk 2.38.0 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# GLib code casts callbacks to types with more arguments; see
# docs/sdk-workarounds.md#callback-casts.
PKG_CFLAGS="--kandelo-callback-casts"
kandelo_upstream_meson -Dtests=false
# The other target is a plugin for GTK 2.
kandelo_upstream_ninja atk-adaptor/libatk-bridge-2.0.a
kandelo_upstream_install_library --tags devel
