#!/usr/bin/env bash
# Build lxsession 0.5.7 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
patch --fuzz=0 -p1 -d "$PKG_SRC" < "$SCRIPT_DIR/patches/0001-logout-background-place-and-scale.patch"
# Upstream's Makefiles write generated files where only the source tree has
# directories for them.
PKG_BUILD="$PKG_SRC"
# GLib code casts callbacks to types with more arguments; see
# docs/sdk-workarounds.md#callback-casts.
PKG_CFLAGS="-O2 --kandelo-callback-casts"
# The release is a source archive without generated files.
(cd "$PKG_SRC" && ./autogen.sh)
# lxpolkit, the only part that needs polkit, is left out: Kandelo has no
# polkit daemon for it to talk to.
POLKIT_CFLAGS=" " POLKIT_LIBS=" " kandelo_upstream_configure --enable-gtk3
PROGRAMS=(lxsession/lxsession lxsettings-daemon/lxsettings-daemon
    xdg-autostart/lxsession-xdg-autostart lxsession-logout/lxsession-logout
    lxsession-default-apps/lxsession-default-apps lxsession-edit/lxsession-edit
    lxsession-db/lxsession-db lxclipboard/lxclipboard)
BUILT="bin_PROGRAMS=${PROGRAMS[*]}"
kandelo_upstream_make "$BUILT"
source "$REPO_ROOT/scripts/upstream-program.sh"
kandelo_upstream_stage "$BUILT"
find "$PKG_STAGE" -name 'lxpolkit*' ! -type d -delete
kandelo_upstream_programs "${PROGRAMS[@]##*/}"
kandelo_upstream_data lxsession-data.zip
