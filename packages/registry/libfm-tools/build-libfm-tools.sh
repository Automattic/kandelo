#!/usr/bin/env bash
# Build libfm-tools 1.4.1 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# The same source as libfm's, with the same patch.
patch --fuzz=0 -p1 -d "$PKG_SRC" < "$SCRIPT_DIR/../libfm/patches/0001-app-chooser-cleanup-arguments.patch"
# Upstream's Makefiles write generated files where only the source tree has
# directories for them.
PKG_BUILD="$PKG_SRC"
# GLib code casts callbacks to types with more arguments; see
# docs/sdk-workarounds.md#callback-casts.
PKG_CFLAGS="-O2 --kandelo-callback-casts"
# The release is a source archive without generated files.
(cd "$PKG_SRC" && ./autogen.sh)
# Upstream's shared libfm finds this library by itself; a static one cannot.
PKG_LIBS="-lfm-extra"
kandelo_upstream_configure --with-gtk=3 --enable-exif --disable-gtk-doc
# The modules are built below; see kandelo_upstream_libtool_module.
source "$REPO_ROOT/scripts/upstream-program.sh"
EXPORTS="$(kandelo_upstream_module_exports "$WASM_POSIX_DEP_RUNTIME_LIBRARY_IMPORTS")"
# Upstream's test programs link too little to have what the modules import.
kandelo_upstream_make LDFLAGS="$PKG_DEP_LDFLAGS $EXPORTS" \
    pkglib_LTLIBRARIES= noinst_PROGRAMS=
kandelo_upstream_stage pkglib_LTLIBRARIES= noinst_PROGRAMS=
kandelo_upstream_programs libfm-pref-apps lxshortcut
kandelo_upstream_data libfm-data.zip
