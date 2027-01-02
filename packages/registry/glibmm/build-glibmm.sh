#!/usr/bin/env bash
#
# Build glibmm 2.62.0 (libglibmm-2.4.a + libgiomm-2.4.a) for
# Kandelo.
#
# 2.62.0 is the last autotools release of the glibmm-2.4 ABI series
# (2.64 moved to meson-only), so the port rides the standard configure
# cross-compile pattern. C++ TUs need -fwasm-exceptions: glibmm throws
# Glib::Error across the C/C++ boundary, and without the flag clang
# lowers try/catch to `__cxa_throw; unreachable`.
#
# Honors the dep-resolver build-script contract (see
# docs/package-management.md). When invoked via
# `cargo xtask build-deps resolve glibmm`, env vars are set by the
# resolver:
#
#     KANDELO_DEP_OUT_DIR          # install prefix
#     KANDELO_DEP_VERSION          # upstream version
#     KANDELO_DEP_SOURCE_URL       # tarball URL
#     KANDELO_DEP_SOURCE_SHA256    # expected sha256 of the tarball
#     KANDELO_DEP_GLIB_DIR         # resolved glib prefix
#     KANDELO_DEP_LIBSIGCXX_DIR    # resolved libsigc++ prefix
#     KANDELO_DEP_LIBCXX_DIR       # resolved libc++/libc++abi prefix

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
SRC_DIR="$KANDELO_PACKAGE_WORK_DIR/glibmm-src"

GLIBMM_VERSION="$KANDELO_DEP_VERSION"
INSTALL_DIR="${KANDELO_DEP_OUT_DIR:-$SCRIPT_DIR/glibmm-install}"
SOURCE_URL="$KANDELO_DEP_SOURCE_URL"
SOURCE_SHA256="$KANDELO_DEP_SOURCE_SHA256"

BUILD_DIR="$KANDELO_PACKAGE_WORK_DIR/glibmm-build"

if ! command -v wasm32-kandelo-c++ &>/dev/null; then
    echo "ERROR: wasm32-kandelo-c++ not found. Enter scripts/dev-shell.sh." >&2
    exit 1
fi

GLIB_PREFIX="${KANDELO_DEP_GLIB_DIR:?KANDELO_DEP_GLIB_DIR not set (must be invoked via cargo xtask build-deps resolve glibmm)}"
LIBSIGCXX_PREFIX="${KANDELO_DEP_LIBSIGCXX_DIR:?KANDELO_DEP_LIBSIGCXX_DIR not set}"
# wasm32-kandelo-c++ resolves libc++ headers through the sysroot. Project a
# private sysroot with the resolved libcxx overlaid: the worktree SDK seed
# is an input tree for every package build and must hold no symlink
# (mariadb pattern — see scripts/package-build-roots.sh).
SDK_SYSROOT="${KANDELO_SYSROOT:-$REPO_ROOT/sysroot}"
SYSROOT="$(
    kandelo_package_prepare_private_sysroot glibmm "$SDK_SYSROOT" libcxx
)"
export KANDELO_SYSROOT="$SYSROOT"

# --- Stage verified source ---
if [ ! -d "$SRC_DIR" ]; then
    echo "==> Staging verified glibmm $GLIBMM_VERSION source..."
    kandelo_package_stage_verified_source glibmm "$SRC_DIR" \
        "${KANDELO_DEP_SOURCE_DIR:-}" "$SOURCE_URL" "$SOURCE_SHA256" \
        "$KANDELO_PACKAGE_WORK_DIR"
    patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/src/libcxx-contenttype-string.patch"
    # Keep the upstream interface test consistent with GLib's explicit
    # unary adapter without changing the installed C++ library sources.
    patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/src/wasm-interface-init-contract.patch"
fi

# Fresh build dir each run — autoconf bakes --prefix into Makefiles.
rm -rf "$BUILD_DIR"
# The resolver-created output directory is itself publication authority, so
# a recipe must populate that inode rather than delete and recreate it.
if [ -n "${KANDELO_DEP_OUT_DIR:-}" ]; then
    if [ -n "$(find "$INSTALL_DIR" -mindepth 1 -print -quit)" ]; then
        echo "ERROR: glibmm resolver output directory must start empty" >&2
        exit 1
    fi
else
    rm -rf "$INSTALL_DIR"
fi
mkdir -p "$BUILD_DIR"

PC_PATH="$GLIB_PREFIX/lib/pkgconfig"
PC_PATH="$PC_PATH:$LIBSIGCXX_PREFIX/lib/pkgconfig"

echo "==> Configuring glibmm for wasm32..."
(
    cd "$BUILD_DIR"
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

    echo "==> Building glibmm..."
    make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)" -C glib/glibmm
    make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)" -C gio/giomm

    echo "==> Installing to $INSTALL_DIR..."
    make -C glib/glibmm install
    make -C gio/giomm install
    # Top-level install-data-am places the umbrella headers (glibmm.h,
    # giomm.h), the generated config headers, and the .pc files without
    # recursing into tools/tests/examples the way `make install` would.
    make install-data-am
)

for lib in libglibmm-2.4.a libgiomm-2.4.a; do
    if [ ! -f "$INSTALL_DIR/lib/$lib" ]; then
        echo "ERROR: Build failed — library not found at $INSTALL_DIR/lib/$lib" >&2
        exit 1
    fi
done

echo "==> glibmm $GLIBMM_VERSION build complete!"
ls -lh "$INSTALL_DIR/lib/"lib*mm-2.4.a
