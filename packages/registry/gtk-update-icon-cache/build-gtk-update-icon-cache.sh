#!/usr/bin/env bash
# Build gtk-update-icon-cache from GTK 3.24.34 for Kandelo through the package
# resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# Upstream builds the program from these two files and does not link it with
# GTK. Compiling them here saves configuring GTK, which needs every library
# GTK uses. config.h would only add the two HAVE_ macros below.
: > "$PKG_BUILD/config.h"
# gdk-pixbuf's .pc file leaves out GIO, which a static link needs.
PKG_FLAGS="$($PKG_CONFIG --cflags gdk-pixbuf-2.0 gio-2.0)"
PKG_LINK="$($PKG_CONFIG --libs gdk-pixbuf-2.0 gio-2.0)"
# GLib code casts callbacks to types with more arguments; see
# docs/sdk-workarounds.md#callback-casts.
# shellcheck disable=SC2086 # lists of flags
wasm32posix-cc -O2 --kandelo-callback-casts \
    -DHAVE_UNISTD_H -DHAVE_FTW_H \
    -DGETTEXT_PACKAGE='"gtk30"' -DGTK_LOCALEDIR='"/usr/share/locale"' \
    -I"$PKG_BUILD" -I"$PKG_SRC/gtk" $PKG_DEP_CPPFLAGS $PKG_FLAGS \
    "$PKG_SRC/gtk/updateiconcache.c" $PKG_DEP_LDFLAGS $PKG_LINK \
    -o "$PKG_BUILD/gtk-update-icon-cache.wasm"
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary "$PKG_NAME" "$PKG_BUILD/gtk-update-icon-cache.wasm" gtk-update-icon-cache.wasm
