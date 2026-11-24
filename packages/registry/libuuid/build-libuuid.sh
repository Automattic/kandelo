#!/usr/bin/env bash
#
# Build libuuid.a from util-linux for Kandelo. util-linux's configure can
# build any one of its libraries and programs alone; everything except
# libuuid is disabled.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
WORK_DIR="$KANDELO_PACKAGE_WORK_DIR"
SRC_DIR="$WORK_DIR/util-linux-src"
INSTALL_DIR="${KANDELO_PACKAGE_OUT_DIR:-$WORK_DIR/libuuid-install}"

# shellcheck source=/dev/null
source "$REPO_ROOT/sdk/activate.sh"
command -v wasm32posix-configure >/dev/null || {
    echo "ERROR: wasm32posix-configure not found after sourcing sdk/activate.sh." >&2
    exit 1
}

if [ ! -d "$SRC_DIR" ]; then
    echo "==> Staging verified util-linux $WASM_POSIX_DEP_VERSION source..."
    kandelo_package_stage_verified_source libuuid "$SRC_DIR" \
        "${WASM_POSIX_DEP_SOURCE_DIR:-}" "$WASM_POSIX_DEP_SOURCE_URL" \
        "$WASM_POSIX_DEP_SOURCE_SHA256" "$WORK_DIR"
fi
cd "$SRC_DIR"

if [ ! -f Makefile ]; then
    echo "==> Configuring util-linux (libuuid only)..."
    wasm32posix-configure \
        --prefix="$INSTALL_DIR" \
        --disable-all-programs \
        --enable-libuuid \
        --disable-shared \
        --disable-nls \
        --disable-asciidoc \
        --disable-poman \
        --without-python \
        --without-systemd \
        --without-udev \
        --without-ncursesw \
        --without-tinfo \
        --without-readline \
        --without-econf
fi

echo "==> Building libuuid..."
make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)" libuuid.la
make install-usrlib_execLTLIBRARIES install-uuidincHEADERS

for f in lib/libuuid.a include/uuid/uuid.h; do
    [ -f "$INSTALL_DIR/$f" ] || { echo "ERROR: expected libuuid output missing: $f" >&2; exit 1; }
done
echo "==> libuuid build complete"
