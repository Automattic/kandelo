#!/usr/bin/env bash
# Build lxpanel 0.11.1 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
patch --fuzz=0 -p1 -d "$PKG_SRC" < "$SCRIPT_DIR/patches/0001-toplevel-allocation-origin.patch"
patch --fuzz=0 -p1 -d "$PKG_SRC" < "$SCRIPT_DIR/patches/0002-return-event-results.patch"
# Upstream's Makefiles write generated files where only the source tree has
# directories for them.
PKG_BUILD="$PKG_SRC"
# GLib code casts callbacks to types with more arguments; see
# docs/sdk-workarounds.md#callback-casts.
PKG_CFLAGS="-O2 --kandelo-callback-casts"
# The release is a source archive without generated files.
(cd "$PKG_SRC" && ./autogen.sh)
kandelo_upstream_configure --enable-gtk3 --disable-alsa \
    --with-plugins=cpu,deskno,kbled,monitors,netstatus,xkb
source "$REPO_ROOT/scripts/upstream-program.sh"
kandelo_upstream_make pkglib_LTLIBRARIES=

PLUGIN_DIR="$PKG_STAGE/usr/lib/lxpanel/plugins"
for plugin in cpu deskno kbled monitors netstatus xkb; do
    kandelo_upstream_libtool_module plugins "$plugin" "$PLUGIN_DIR/$plugin.so"
done
# Link the panel again, now that what its plugins need is known.
EXPORTS="$(kandelo_upstream_module_exports \
    "$WASM_POSIX_DEP_RUNTIME_LIBRARY_IMPORTS" "$PLUGIN_DIR"/*.so)"
rm "$PKG_BUILD/src/lxpanel"
kandelo_upstream_make pkglib_LTLIBRARIES= LDFLAGS="$PKG_DEP_LDFLAGS $EXPORTS"
MISSING="$(kandelo_upstream_xtask side-module-imports --missing \
    "$PKG_BUILD/src/lxpanel" "$PLUGIN_DIR"/*.so)"
if [ -n "$MISSING" ]; then
    echo "ERROR: the plugins use symbols the panel does not provide: $MISSING" >&2
    exit 1
fi
for plugin in cpu deskno kbled monitors netstatus xkb; do
    install_local_runtime_file lxpanel "$PLUGIN_DIR/$plugin.so" "plugins/$plugin.so"
done
rm -r "$PLUGIN_DIR"
kandelo_upstream_stage pkglib_LTLIBRARIES=
kandelo_upstream_programs lxpanel lxpanelctl
kandelo_upstream_data lxpanel-data.zip
