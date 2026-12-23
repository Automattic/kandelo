#!/usr/bin/env bash
# Build libfm 1.4.1 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
patch --fuzz=0 -p1 -d "$PKG_SRC" < "$SCRIPT_DIR/patches/0001-app-chooser-cleanup-arguments.patch"
# Upstream's Makefiles write generated files where only the source tree has
# directories for them.
PKG_BUILD="$PKG_SRC"
# GLib code casts callbacks to types with more arguments; see
# docs/sdk-workarounds.md#callback-casts.
PKG_CFLAGS="-O2 --kandelo-callback-casts"
# The release is a source archive without generated files.
(cd "$PKG_SRC" && ./autogen.sh)
kandelo_upstream_configure --with-gtk=3 --enable-exif --disable-gtk-doc
# The modules are built below; see kandelo_upstream_libtool_module.
kandelo_upstream_make pkglib_LTLIBRARIES=
source "$REPO_ROOT/scripts/upstream-program.sh"
for module in vfs-menu vfs-search gtk-fileprop-x-desktop gtk-fileprop-x-shortcut gtk-menu-actions gtk-menu-trash; do
    kandelo_upstream_libtool_module src/modules "${module//-/_}" \
        "$PKG_OUT/lib/libfm/modules/$module.so"
    kandelo_upstream_xtask side-module-imports "$PKG_OUT/lib/libfm/modules/$module.so" \
        -o "$PKG_OUT/lib/libfm/modules/$module-imports.txt"
done
# A static link needs the libraries upstream leaves to the shared library.
sed -i.orig 's/^Version:/Requires.private: libfm-extra libmenu-cache libexif\n&/' "$PKG_BUILD/libfm.pc"
kandelo_upstream_install_library pkglib_LTLIBRARIES=
# libfm-extra is a package of its own, which libmenu-cache was built with.
rm "$PKG_OUT/lib/libfm-extra.a" "$PKG_OUT/lib/pkgconfig/libfm-extra.pc"
rm -rf "$PKG_OUT/bin" "$PKG_OUT/share"
