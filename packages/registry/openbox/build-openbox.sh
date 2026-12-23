#!/usr/bin/env bash
# Build openbox 3.6.1 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# GLib code casts callbacks to types with more arguments; see
# docs/sdk-workarounds.md#callback-casts.
PKG_CFLAGS="-O2 --kandelo-callback-casts"
# obxprop links libX11 alone; a static libX11 needs what a shared one would load.
PKG_LIBS="-lxcb -lXau -lXdmcp"
kandelo_upstream_configure --disable-imlib2
kandelo_upstream_make
source "$REPO_ROOT/scripts/upstream-program.sh"
kandelo_upstream_stage
# They talk to GDM and to GNOME 2's panel.
rm "$PKG_STAGE"/usr/bin/gdm-control "$PKG_STAGE"/usr/bin/gnome-panel-control
kandelo_upstream_programs openbox obxprop
kandelo_upstream_data openbox-data.zip
