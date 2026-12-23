#!/usr/bin/env bash
# Build lxde-common 0.99.4 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
patch --fuzz=0 -p1 -d "$PKG_SRC" < "$SCRIPT_DIR/patches/0001-openbox-menu-path.patch"
# The release is a source archive without generated files.
(cd "$PKG_SRC" && ./autogen.sh)
kandelo_upstream_configure
kandelo_upstream_make
source "$REPO_ROOT/scripts/upstream-program.sh"
kandelo_upstream_stage
# The defaults of a new user, as every distribution adapts them. Upstream's
# start Firefox and XScreenSaver, and name a GTK 2 theme.
install -m 0644 "$SCRIPT_DIR/config/panel" "$PKG_STAGE/etc/xdg/lxpanel/LXDE/panels/panel"
install -m 0644 "$SCRIPT_DIR/config/autostart" "$SCRIPT_DIR/config/desktop.conf" \
    "$PKG_STAGE/etc/xdg/lxsession/LXDE/"
kandelo_upstream_data lxde-common.zip
