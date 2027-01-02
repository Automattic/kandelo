#!/usr/bin/env bash
#
# Build gtkmm 3.24.2 (libgtkmm-3.0.a + libgdkmm-3.0.a) for
# Kandelo.
#
# 3.24.2 is the last autotools release of the gtkmm-3.0 ABI series
# (3.24.3 moved to meson-only), so the port rides the standard
# configure cross-compile pattern. C++ TUs need -fwasm-exceptions (see
# build-glibmm.sh). The unix-print check passes because the gtk3
# package installs gtk+-unix-print-3.0.pc.
#
# Honors the dep-resolver build-script contract (see
# docs/package-management.md). When invoked via
# `cargo xtask build-deps resolve gtkmm3`, env vars are set by the
# resolver:
#
#     KANDELO_DEP_OUT_DIR          # install prefix
#     KANDELO_DEP_VERSION          # upstream version
#     KANDELO_DEP_SOURCE_URL       # tarball URL
#     KANDELO_DEP_SOURCE_SHA256    # expected sha256 of the tarball
#     KANDELO_DEP_<DEP>_DIR        # one resolved prefix per depends_on
#                                       entry (gtk3, glibmm, cairomm,
#                                       pangomm, atkmm, gdk-pixbuf, atk,
#                                       pango, cairo, glib, harfbuzz,
#                                       libepoxy, fontconfig, freetype,
#                                       libsigcxx, libcxx)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
# shellcheck source=/dev/null
# WHY: two resolves of this recipe can run at once in one checkout (two
# test files missing the cache together). Each keeps its source and build
# tree under its own resolver work root so neither deletes the other's.
# A standalone run keeps them beside this script.
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
SRC_DIR="$KANDELO_PACKAGE_WORK_DIR/gtkmm3-src"

GTKMM_VERSION="$KANDELO_DEP_VERSION"
INSTALL_DIR="${KANDELO_DEP_OUT_DIR:-$SCRIPT_DIR/gtkmm3-install}"
SOURCE_URL="$KANDELO_DEP_SOURCE_URL"
SOURCE_SHA256="$KANDELO_DEP_SOURCE_SHA256"

BUILD_DIR="$KANDELO_PACKAGE_WORK_DIR/gtkmm3-build"

if ! command -v wasm32-kandelo-c++ &>/dev/null; then
    echo "ERROR: wasm32-kandelo-c++ not found. Enter scripts/dev-shell.sh." >&2
    exit 1
fi

GTK3_PREFIX="${KANDELO_DEP_GTK3_DIR:?KANDELO_DEP_GTK3_DIR not set (must be invoked via cargo xtask build-deps resolve gtkmm3)}"
GLIBMM_PREFIX="${KANDELO_DEP_GLIBMM_DIR:?KANDELO_DEP_GLIBMM_DIR not set}"
CAIROMM_PREFIX="${KANDELO_DEP_CAIROMM_DIR:?KANDELO_DEP_CAIROMM_DIR not set}"
PANGOMM_PREFIX="${KANDELO_DEP_PANGOMM_DIR:?KANDELO_DEP_PANGOMM_DIR not set}"
ATKMM_PREFIX="${KANDELO_DEP_ATKMM_DIR:?KANDELO_DEP_ATKMM_DIR not set}"
GDK_PIXBUF_PREFIX="${KANDELO_DEP_GDK_PIXBUF_DIR:?KANDELO_DEP_GDK_PIXBUF_DIR not set}"
ATK_PREFIX="${KANDELO_DEP_ATK_DIR:?KANDELO_DEP_ATK_DIR not set}"
PANGO_PREFIX="${KANDELO_DEP_PANGO_DIR:?KANDELO_DEP_PANGO_DIR not set}"
CAIRO_PREFIX="${KANDELO_DEP_CAIRO_DIR:?KANDELO_DEP_CAIRO_DIR not set}"
GLIB_PREFIX="${KANDELO_DEP_GLIB_DIR:?KANDELO_DEP_GLIB_DIR not set}"
HARFBUZZ_PREFIX="${KANDELO_DEP_HARFBUZZ_DIR:?KANDELO_DEP_HARFBUZZ_DIR not set}"
LIBEPOXY_PREFIX="${KANDELO_DEP_LIBEPOXY_DIR:?KANDELO_DEP_LIBEPOXY_DIR not set}"
FONTCONFIG_PREFIX="${KANDELO_DEP_FONTCONFIG_DIR:?KANDELO_DEP_FONTCONFIG_DIR not set}"
FREETYPE_PREFIX="${KANDELO_DEP_FREETYPE_DIR:?KANDELO_DEP_FREETYPE_DIR not set}"
LIBSIGCXX_PREFIX="${KANDELO_DEP_LIBSIGCXX_DIR:?KANDELO_DEP_LIBSIGCXX_DIR not set}"
# wasm32-kandelo-c++ resolves libc++ headers through the sysroot. Project a
# private sysroot with the resolved libcxx overlaid: the worktree SDK seed
# is an input tree for every package build and must hold no symlink
# (mariadb pattern — see scripts/package-build-roots.sh).
SDK_SYSROOT="${KANDELO_SYSROOT:-$REPO_ROOT/sysroot}"
SYSROOT="$(
    kandelo_package_prepare_private_sysroot gtkmm3 "$SDK_SYSROOT" libcxx
)"
export KANDELO_SYSROOT="$SYSROOT"

# --- Stage verified source ---
if [ ! -d "$SRC_DIR" ]; then
    echo "==> Staging verified gtkmm $GTKMM_VERSION source..."
    kandelo_package_stage_verified_source gtkmm3 "$SRC_DIR" \
        "${KANDELO_DEP_SOURCE_DIR:-}" "$SOURCE_URL" "$SOURCE_SHA256" \
        "$KANDELO_PACKAGE_WORK_DIR"
fi

# Fresh build dir each run — autoconf bakes --prefix into Makefiles.
rm -rf "$BUILD_DIR"
# The resolver-created output directory is itself publication authority, so
# a recipe must populate that inode rather than delete and recreate it.
if [ -n "${KANDELO_DEP_OUT_DIR:-}" ]; then
    if [ -n "$(find "$INSTALL_DIR" -mindepth 1 -print -quit)" ]; then
        echo "ERROR: gtkmm3 resolver output directory must start empty" >&2
        exit 1
    fi
else
    rm -rf "$INSTALL_DIR"
fi
mkdir -p "$BUILD_DIR"

PC_PATH="$GTK3_PREFIX/lib/pkgconfig"
for prefix in "$GLIBMM_PREFIX" "$CAIROMM_PREFIX" "$PANGOMM_PREFIX" \
              "$ATKMM_PREFIX" "$GDK_PIXBUF_PREFIX" "$ATK_PREFIX" \
              "$PANGO_PREFIX" "$CAIRO_PREFIX" "$GLIB_PREFIX" \
              "$HARFBUZZ_PREFIX" "$LIBEPOXY_PREFIX" "$LIBSIGCXX_PREFIX"; do
    PC_PATH="$PC_PATH:$prefix/lib/pkgconfig"
done
# cairo and pango are meson-built static libraries, so their .pc files
# list every link dependency as a public Requires (zlib, pixman,
# libxml2 via fontconfig, ...). pkg-config needs the whole closure,
# which the resolver composes.
PC_PATH="$PC_PATH:${KANDELO_DEP_PKG_CONFIG_PATH:?KANDELO_DEP_PKG_CONFIG_PATH not set}"

echo "==> Configuring gtkmm for wasm32..."
(
    cd "$BUILD_DIR"
    # cairomm's headers pull cairo-ft.h; the host pkg-config does not
    # reliably traverse Requires.private for --cflags (see
    # build-cairomm.sh), so pass the freetype/fontconfig includes.
    CPPFLAGS="-I$FONTCONFIG_PREFIX/include -I$FREETYPE_PREFIX/include/freetype2" \
    CXXFLAGS="-O2 -fwasm-exceptions" \
    PKG_CONFIG_PATH="$PC_PATH" \
    "$SRC_DIR/configure" \
        --host="$(wasm32-kandelo-configure --print-host)" \
        --prefix="$INSTALL_DIR" \
        --enable-static \
        --disable-shared \
        --disable-documentation \
        CC=wasm32-kandelo-cc \
        CXX=wasm32-kandelo-c++ \
        AR=wasm32-kandelo-ar \
        RANLIB=wasm32-kandelo-ranlib

    echo "==> Building gtkmm..."
    make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)" -C gdk/gdkmm
    make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)" -C gtk/gtkmm

    echo "==> Installing to $INSTALL_DIR..."
    make -C gdk/gdkmm install
    make -C gtk/gtkmm install
    make install-data-am
)

for lib in libgtkmm-3.0.a libgdkmm-3.0.a; do
    if [ ! -f "$INSTALL_DIR/lib/$lib" ]; then
        echo "ERROR: Build failed — library not found at $INSTALL_DIR/lib/$lib" >&2
        exit 1
    fi
done

echo "==> gtkmm $GTKMM_VERSION build complete!"
ls -lh "$INSTALL_DIR/lib/"lib*mm-3.0.a
