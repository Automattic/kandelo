#!/usr/bin/env bash
#
# Build PCRE2 10.44 (libpcre2-8.a) for wasm32-posix-kernel.
#
# 8-bit code unit width only, static, no JIT (wasm has no runtime code
# generation) and no pcre2grep/pcre2test. Cross-compiled through cmake
# with the wasm32posix-* toolchain drivers, the same shape as
# packages/registry/jsoncpp/build-jsoncpp.sh; PCRE2 ships prebuilt
# character tables, so no host executable runs during the build.
#
# Honors the dep-resolver build-script contract (see
# docs/package-management.md). When invoked via
# `cargo xtask build-deps resolve pcre2`, env vars are set by the
# resolver:
#
#     WASM_POSIX_DEP_OUT_DIR         # install prefix
#     WASM_POSIX_DEP_VERSION         # upstream version
#     WASM_POSIX_DEP_SOURCE_URL      # tarball URL
#     WASM_POSIX_DEP_SOURCE_SHA256   # expected sha256 of the tarball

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
SRC_DIR="$KANDELO_PACKAGE_WORK_DIR/pcre2-src"

PCRE2_VERSION="$WASM_POSIX_DEP_VERSION"
INSTALL_DIR="${WASM_POSIX_DEP_OUT_DIR:-$SCRIPT_DIR/pcre2-install}"
SOURCE_URL="$WASM_POSIX_DEP_SOURCE_URL"
SOURCE_SHA256="$WASM_POSIX_DEP_SOURCE_SHA256"

BUILD_DIR="$KANDELO_PACKAGE_WORK_DIR/pcre2-build"

if ! command -v wasm32posix-cc &>/dev/null; then
    echo "ERROR: wasm32posix-cc not found. Enter scripts/dev-shell.sh." >&2
    exit 1
fi

# --- Stage verified source ---
if [ ! -d "$SRC_DIR" ]; then
    echo "==> Staging verified pcre2 $PCRE2_VERSION source..."
    kandelo_package_stage_verified_source pcre2 "$SRC_DIR" \
        "${WASM_POSIX_DEP_SOURCE_DIR:-}" "$SOURCE_URL" "$SOURCE_SHA256" \
        "$KANDELO_PACKAGE_WORK_DIR"
fi

rm -rf "$BUILD_DIR"
# The resolver-created output directory is itself publication authority, so
# a recipe must populate that inode rather than delete and recreate it.
if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    if [ -n "$(find "$INSTALL_DIR" -mindepth 1 -print -quit)" ]; then
        echo "ERROR: pcre2 resolver output directory must start empty" >&2
        exit 1
    fi
else
    rm -rf "$INSTALL_DIR"
fi

echo "==> Configuring pcre2 for wasm32..."
cmake -S "$SRC_DIR" -B "$BUILD_DIR" \
    -DCMAKE_SYSTEM_NAME=Kandelo \
    -DCMAKE_MODULE_PATH="$REPO_ROOT/sdk/cmake" \
    -DCMAKE_SYSTEM_PROCESSOR=wasm32 \
    -DCMAKE_C_COMPILER=wasm32posix-cc \
    -DCMAKE_AR="$(command -v wasm32posix-ar)" \
    -DCMAKE_RANLIB="$(command -v wasm32posix-ranlib)" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY \
    -DCMAKE_INSTALL_PREFIX=/usr \
    -DCMAKE_INSTALL_LIBDIR=lib \
    -DBUILD_SHARED_LIBS=OFF \
    -DBUILD_STATIC_LIBS=ON \
    -DPCRE2_BUILD_PCRE2_8=ON \
    -DPCRE2_BUILD_PCRE2_16=OFF \
    -DPCRE2_BUILD_PCRE2_32=OFF \
    -DPCRE2_STATIC_PIC=ON \
    -DPCRE2_SUPPORT_JIT=OFF \
    -DPCRE2_SUPPORT_UNICODE=ON \
    -DPCRE2_BUILD_PCRE2GREP=OFF \
    -DPCRE2_BUILD_TESTS=OFF

echo "==> Building pcre2..."
cmake --build "$BUILD_DIR" -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)"

echo "==> Installing to $INSTALL_DIR..."
cmake --install "$BUILD_DIR" --prefix "$INSTALL_DIR"

# The resolver moves the install tree after building it. Make both metadata
# interfaces read their prefix from the installation they belong to.
sed -i.bak 's@^prefix=.*@prefix=$(CDPATH= cd -P -- "$(dirname -- "$0")/.." \&\& pwd -P) || exit 1@' \
    "$INSTALL_DIR/bin/pcre2-config"
rm "$INSTALL_DIR/bin/pcre2-config.bak"
for pc in "$INSTALL_DIR/lib/pkgconfig/"*.pc; do
    sed -i.bak 's|^prefix=.*|prefix=${pcfiledir}/../..|' "$pc"
    rm "$pc.bak"
done

# Upstream installs 2 MB of man pages + HTML docs unconditionally.
# Nothing consumes them; they would dominate the published archive.
rm -rf "$INSTALL_DIR/share"

if [ ! -f "$INSTALL_DIR/lib/libpcre2-8.a" ]; then
    echo "ERROR: Build failed — library not found at $INSTALL_DIR/lib/libpcre2-8.a" >&2
    exit 1
fi

echo "==> pcre2 $PCRE2_VERSION build complete!"
ls -lh "$INSTALL_DIR/lib/libpcre2-8.a"
