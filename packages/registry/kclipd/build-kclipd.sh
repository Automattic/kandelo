#!/usr/bin/env bash
# Build kclipd, the clipboard agent of Kandelo's Wayland desktops.
# Source: programs/kclipd.c. <kandelo/clipboard.h> comes from the SDK sysroot.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$HERE" wasm32
kandelo_package_select_source_root "$REPO_ROOT"
SOURCE="$KANDELO_PACKAGE_SOURCE_ROOT/programs/kclipd.c"
WORK_DIR="$KANDELO_PACKAGE_WORK_DIR"
if [ ! -f "$SOURCE" ] || [ -L "$SOURCE" ]; then
    echo "ERROR: kclipd source must be a regular file: $SOURCE" >&2
    exit 1
fi

DEP_PKG_CONFIG_PATH="${KANDELO_DEP_PKG_CONFIG_PATH:?resolve kclipd through cargo xtask build-deps}"
PROTOCOL="${KANDELO_DEP_WAYLAND_PROTOCOLS_DIR:?resolve kclipd through cargo xtask build-deps}/share/wayland-protocols/staging/ext-data-control/ext-data-control-v1.xml"
[ -f "$PROTOCOL" ] || { echo "ERROR: protocol XML not found: $PROTOCOL" >&2; exit 1; }

if [ -n "${KANDELO_DEP_WORK_DIR:-}" ] && [ -n "${KANDELO_DEP_OUT_DIR:-}" ]; then
    export KANDELO_INSTALL_LOCAL_MIRROR=0
    export KANDELO_INSTALL_FORK_INSTRUMENTATION=auto
fi

source "$REPO_ROOT/sdk/activate.sh"
export KANDELO_SYSROOT="$REPO_ROOT/sysroot"

wayland-scanner private-code  "$PROTOCOL" "$WORK_DIR/ext-data-control-v1-protocol.c"
wayland-scanner client-header "$PROTOCOL" "$WORK_DIR/ext-data-control-v1-client-protocol.h"

read -r -a WAYLAND <<< "$(PKG_CONFIG_PATH="$DEP_PKG_CONFIG_PATH" \
    wasm32-kandelo-pkg-config --static --cflags --libs wayland-client)"
wasm32-kandelo-cc -std=c11 -O2 -Wall -Wextra -Wno-unused-parameter -D_DEFAULT_SOURCE \
    -I"$WORK_DIR" \
    "$SOURCE" "$WORK_DIR/ext-data-control-v1-protocol.c" \
    "${WAYLAND[@]}" \
    -o "$WORK_DIR/kclipd.wasm"

source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary kclipd "$WORK_DIR/kclipd.wasm" kclipd.wasm
