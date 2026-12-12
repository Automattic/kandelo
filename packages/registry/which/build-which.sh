#!/usr/bin/env bash
# Cross-compile GNU which for Kandelo with wasm32posix-cc.
#
# A direct build writes packages/registry/which/which.wasm. Resolver builds
# write only below their declared work and output roots.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$HERE"
# shellcheck source=/dev/null
kandelo_package_prepare_build_roots "$HERE" wasm32

WORK_DIR="$KANDELO_PACKAGE_WORK_DIR"
SRC="$WORK_DIR/which-src"
OUT_BIN="$WORK_DIR/which.wasm"
SYSROOT="$REPO_ROOT/sysroot"
WHICH_VERSION="$WASM_POSIX_DEP_VERSION"
SOURCE_URL="$WASM_POSIX_DEP_SOURCE_URL"
SOURCE_SHA256="$WASM_POSIX_DEP_SOURCE_SHA256"
VERIFIED_SOURCE_DIR="${WASM_POSIX_DEP_SOURCE_DIR:-}"
SOURCE_MARKER="$SRC/.kandelo-which-source"

if [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ] && [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
    export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
fi

source "$REPO_ROOT/sdk/activate.sh"
export WASM_POSIX_SYSROOT="$SYSROOT"

expected_source_marker="$(printf '%s\n%s\n%s' \
    "$WHICH_VERSION" "$SOURCE_URL" "$SOURCE_SHA256")"
if [ -d "$SRC" ] && \
   [ "$(cat "$SOURCE_MARKER" 2>/dev/null || true)" != "$expected_source_marker" ]; then
    rm -rf "$SRC" "$OUT_BIN"
fi
if [ ! -d "$SRC" ]; then
    echo "==> Staging verified GNU which $WHICH_VERSION source..."
    kandelo_package_stage_verified_source which "$SRC" \
        "$VERIFIED_SOURCE_DIR" "$SOURCE_URL" "$SOURCE_SHA256" "$WORK_DIR"
    printf '%s\n' "$expected_source_marker" >"$SOURCE_MARKER"
fi

cd "$SRC"

# Wasm32 type sizes so configure does not guess from a failed run.
export ac_cv_sizeof_long=4
export ac_cv_sizeof_long_long=8
export ac_cv_sizeof_int=4
export ac_cv_sizeof_size_t=4

if [ ! -f Makefile ]; then
    echo "==> Configuring GNU which..."
    wasm32posix-configure 2>&1 | tail -20
fi

echo "==> Building GNU which..."
make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)" 2>&1 | tail -20

if [ ! -f "$SRC/which" ]; then
    echo "ERROR: which binary not found after build" >&2
    exit 1
fi
cp "$SRC/which" "$OUT_BIN"
ls -la "$OUT_BIN"
echo "==> which.wasm built."

cd "$REPO_ROOT"
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary which "$OUT_BIN" which.wasm
