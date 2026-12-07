#!/usr/bin/env bash
# Build the libjpeg API library of libjpeg-turbo from its upstream CMake graph
# as a reproducible PIC archive.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
source "$REPO_ROOT/sdk/activate.sh"
LIBJPEG_TURBO_VERSION="$WASM_POSIX_DEP_VERSION"
WORK_DIR="$(kandelo_package_make_work_dir libjpeg-turbo)"
cleanup() {
    status=$?
    trap - EXIT
    if [ "${WASM_POSIX_KEEP_BUILD_DIR:-0}" = "1" ]; then
        echo "==> Preserving libjpeg-turbo build directory: $WORK_DIR" >&2
    else
        rm -rf "$WORK_DIR"
    fi
    exit "$status"
}
trap cleanup EXIT

TARGET_ARCH="${WASM_POSIX_DEP_TARGET_ARCH:-wasm32}"
OUT_DIR="${WASM_POSIX_DEP_OUT_DIR:-$SCRIPT_DIR/libjpeg-turbo-install}"
SRC_DIR="$WORK_DIR/source"
BUILD_DIR="$WORK_DIR/build"
STAGE_DIR="$WORK_DIR/stage"

if [ "$TARGET_ARCH" != "wasm32" ]; then
    echo "ERROR: libjpeg-turbo currently supports only wasm32, got $TARGET_ARCH" >&2
    exit 1
fi

SYSROOT="${WASM_POSIX_SYSROOT:-$REPO_ROOT/sysroot}"
export WASM_POSIX_SYSROOT="$SYSROOT"
if ! command -v cmake >/dev/null 2>&1; then
    echo "ERROR: required libjpeg-turbo build tool is unavailable: cmake" >&2
    exit 1
fi
if [ ! -f "$SYSROOT/lib/libc.a" ]; then
    echo "ERROR: wasm32 sysroot not found at $SYSROOT" >&2
    exit 1
fi

CC="$(command -v wasm32posix-cc || true)"
AR="$(command -v wasm32posix-ar || true)"
RANLIB="$(command -v wasm32posix-ranlib || true)"
NM="$(command -v wasm32posix-nm || true)"
STRIP="$(command -v wasm32posix-strip || true)"
for tool in "$CC" "$AR" "$RANLIB" "$NM" "$STRIP"; do
    if [ -z "$tool" ] || ! command -v "$tool" >/dev/null 2>&1; then
        echo "ERROR: required libjpeg-turbo SDK tool is unavailable: ${tool:-<empty>}" >&2
        exit 1
    fi
done

kandelo_package_stage_primary_source libjpeg-turbo "$SRC_DIR" "$WORK_DIR"

prefix_map_flags() {
    local producer_path="$1"
    local stable_path="$2"
    printf '%s' "-ffile-prefix-map=$producer_path=$stable_path -fdebug-prefix-map=$producer_path=$stable_path -fmacro-prefix-map=$producer_path=$stable_path"
}

REPRODUCIBLE_FLAGS="$(prefix_map_flags "$WORK_DIR" /usr/src/libjpeg-turbo-build)"
REPRODUCIBLE_FLAGS+=" $(prefix_map_flags "$REPO_ROOT" /usr/src/kandelo)"

export LC_ALL=C
export TZ=UTC
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-0}"
export ZERO_AR_DATE=1

# WITH_SIMD=OFF: upstream has no WebAssembly SIMD module, so the portable C
# code paths are the complete implementation on this target.
echo "==> Configuring libjpeg-turbo from the upstream CMake graph..."
cmake -S "$SRC_DIR" -B "$BUILD_DIR" \
    -DCMAKE_SYSTEM_NAME=Kandelo \
    -DCMAKE_MODULE_PATH="$REPO_ROOT/sdk/cmake" \
    -DCMAKE_SYSTEM_PROCESSOR=wasm32 \
    -DCMAKE_C_COMPILER="$CC" \
    -DCMAKE_AR="$AR" \
    -DCMAKE_RANLIB="$RANLIB" \
    -DCMAKE_STRIP="$STRIP" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_C_FLAGS_RELEASE="-O2 -DNDEBUG -fPIC $REPRODUCIBLE_FLAGS" \
    -DCMAKE_FIND_ROOT_PATH="$SYSROOT" \
    -DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER \
    -DCMAKE_FIND_ROOT_PATH_MODE_LIBRARY=ONLY \
    -DCMAKE_FIND_ROOT_PATH_MODE_INCLUDE=ONLY \
    -DCMAKE_FIND_ROOT_PATH_MODE_PACKAGE=ONLY \
    -DCMAKE_INSTALL_PREFIX="$STAGE_DIR" \
    -DCMAKE_INSTALL_LIBDIR=lib \
    -DCMAKE_INSTALL_INCLUDEDIR=include \
    -DENABLE_SHARED=OFF \
    -DENABLE_STATIC=ON \
    -DWITH_SIMD=OFF \
    -DWITH_TURBOJPEG=OFF \
    -DWITH_TOOLS=OFF \
    -DWITH_TESTS=OFF \
    -DWITH_FUZZ=OFF

JOBS="$(sysctl -n hw.ncpu 2>/dev/null || nproc)"
echo "==> Building and installing libjpeg-turbo (-j$JOBS)..."
cmake --build "$BUILD_DIR" --target install --parallel "$JOBS"

# Publish only manifest-declared outputs. Upstream also installs CMake package
# metadata and documentation; they are excluded from this resolver package.
EXPECTED_OUTPUTS=(
    lib/libjpeg.a
    include/jpeglib.h
    include/jconfig.h
    include/jmorecfg.h
    include/jerror.h
    lib/pkgconfig/libjpeg.pc
)
mkdir -p "$OUT_DIR/lib/pkgconfig" "$OUT_DIR/include"
for relative in "${EXPECTED_OUTPUTS[@]}"; do
    case "$relative" in
        # The pkg-config variable must remain literal in the generated descriptor.
        # shellcheck disable=SC2016
        *.pc) sed \
            -e 's|^prefix=.*|prefix=${pcfiledir}/../..|' \
            -e 's|^exec_prefix=.*|exec_prefix=${prefix}|' \
            -e 's|^libdir=.*|libdir=${exec_prefix}/lib|' \
            -e 's|^includedir=.*|includedir=${prefix}/include|' \
            "$STAGE_DIR/$relative" > "$OUT_DIR/$relative" ;;
        *) cp "$STAGE_DIR/$relative" "$OUT_DIR/$relative" ;;
    esac
    if [ ! -s "$OUT_DIR/$relative" ]; then
        echo "ERROR: libjpeg-turbo declared output is missing or empty: $relative" >&2
        exit 1
    fi
done

symbols="$($NM "$OUT_DIR/lib/libjpeg.a" 2>/dev/null)"
for required_symbol in jpeg_CreateCompress jpeg_CreateDecompress jpeg_mem_src jpeg_mem_dest; do
    if ! grep -q " T ${required_symbol}\$" <<<"$symbols"; then
        echo "ERROR: libjpeg.a does not export $required_symbol" >&2
        exit 1
    fi
done

# Link a real Kandelo executable that compresses and decompresses one image,
# then audit its imports against the shared process import contract.
SMOKE_SOURCE="$WORK_DIR/libjpeg-smoke.c"
SMOKE_WASM="$WORK_DIR/libjpeg-smoke.wasm"
cat > "$SMOKE_SOURCE" <<'SMOKE'
#include <stdio.h>
#include <stdlib.h>
#include <jpeglib.h>

int main(void) {
    struct jpeg_compress_struct compress;
    struct jpeg_decompress_struct decompress;
    struct jpeg_error_mgr error;
    unsigned char pixel[3] = { 255, 0, 0 };
    unsigned char *buffer = NULL;
    unsigned long size = 0;
    JSAMPROW row = pixel;

    compress.err = jpeg_std_error(&error);
    jpeg_create_compress(&compress);
    jpeg_mem_dest(&compress, &buffer, &size);
    compress.image_width = 1;
    compress.image_height = 1;
    compress.input_components = 3;
    compress.in_color_space = JCS_RGB;
    jpeg_set_defaults(&compress);
    jpeg_start_compress(&compress, TRUE);
    jpeg_write_scanlines(&compress, &row, 1);
    jpeg_finish_compress(&compress);
    jpeg_destroy_compress(&compress);

    decompress.err = jpeg_std_error(&error);
    jpeg_create_decompress(&decompress);
    jpeg_mem_src(&decompress, buffer, size);
    if (jpeg_read_header(&decompress, TRUE) != JPEG_HEADER_OK) {
        return 1;
    }
    jpeg_destroy_decompress(&decompress);
    free(buffer);
    return 0;
}
SMOKE
"$CC" -O2 -I"$OUT_DIR/include" "$SMOKE_SOURCE" "$OUT_DIR/lib/libjpeg.a" -o "$SMOKE_WASM"
bash "$REPO_ROOT/scripts/check-package-imports.sh" --require-startup "$SMOKE_WASM"

# The package must be movable between resolver cache roots. Reject producer
# checkout, temporary-build, and destination paths in every declared output.
for forbidden in "$WORK_DIR" "$REPO_ROOT" "$OUT_DIR"; do
    for relative in "${EXPECTED_OUTPUTS[@]}"; do
        if grep -aFq "$forbidden" "$OUT_DIR/$relative"; then
            echo "ERROR: libjpeg-turbo output $relative contains producer path: $forbidden" >&2
            exit 1
        fi
    done
done

echo "==> libjpeg-turbo $LIBJPEG_TURBO_VERSION build complete"
shasum -a 256 "$OUT_DIR/lib/libjpeg.a"
