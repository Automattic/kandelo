#!/usr/bin/env bash
#
# Package Node, its native helpers, and upstream npm as independently fetched
# assets. The shell registers /usr/bin/node as a symlink to the interpreter.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
OUT_DIR="${WASM_POSIX_DEP_OUT_DIR:-}"
WORK_DIR="${WASM_POSIX_DEP_WORK_DIR:-}"
NODE_DIR="${WASM_POSIX_DEP_NODE_DIR:-}"
AMARO_DIR="${WASM_POSIX_DEP_NODE_AMARO_DIR:-}"
UNDICI_DIR="${WASM_POSIX_DEP_NODE_UNDICI_LLHTTP_DIR:-}"
SOURCE_DIR="${WASM_POSIX_DEP_SOURCE_DIR:-}"
TARGET_ARCH="${WASM_POSIX_DEP_TARGET_ARCH:-}"

fail() { echo "build-node-browser-bundle: $*" >&2; exit 2; }

require_real_directory() {
    local label="$1" path="$2"
    case "$path" in /*) ;; *) fail "$label must be an absolute resolver-owned directory: $path" ;; esac
    if [ ! -d "$path" ] || [ -L "$path" ]; then fail "$label must be a real directory: $path"; fi
}

[ "$TARGET_ARCH" = wasm32 ] || fail "browser bundle supports only wasm32"
require_real_directory WASM_POSIX_DEP_OUT_DIR "$OUT_DIR"
require_real_directory WASM_POSIX_DEP_WORK_DIR "$WORK_DIR"
require_real_directory WASM_POSIX_DEP_NODE_DIR "$NODE_DIR"
require_real_directory WASM_POSIX_DEP_NODE_AMARO_DIR "$AMARO_DIR"
require_real_directory WASM_POSIX_DEP_NODE_UNDICI_LLHTTP_DIR "$UNDICI_DIR"
require_real_directory WASM_POSIX_DEP_SOURCE_DIR "$SOURCE_DIR"

node_wasm="$NODE_DIR/node.wasm"
[ -f "$node_wasm" ] || fail "node.wasm not found under $NODE_DIR"
[ -f "$SOURCE_DIR/deps/npm/bin/npm-cli.js" ] || fail "bundled npm not found in pinned Node archive"
[ -f "$AMARO_DIR/lib/libnode-amaro.so" ] || fail "native Amaro dependency is missing"
[ -f "$UNDICI_DIR/lib/libnode-undici-llhttp.so" ] || fail "native Undici parser dependency is missing"

: "${WASM_POSIX_XTASK_BIN:?the Node bundle requires resolver-supplied xtask}"

interpreter="$WORK_DIR/spidermonkey-node.wasm.zst"
native_archive="$WORK_DIR/node-native.zip"
npm_archive="$WORK_DIR/npm.zip"
staged="$WORK_DIR/node-archives"
zstd -q -f -19 -o "$interpreter" "$node_wasm"
rm -rf -- "$staged"
"$WASM_POSIX_XTASK_BIN" vfs-image stage-node-archives \
    "$SOURCE_DIR/deps/npm" "$staged" \
    "$AMARO_DIR/lib/libnode-amaro.so" "$AMARO_DIR/lib/libnode-amaro-shared.wasm" \
    "$UNDICI_DIR/lib/libnode-undici-llhttp.so" "$UNDICI_DIR/lib/libnode-undici-llhttp-shared.wasm"
bash "$REPO_ROOT/images/vfs/scripts/create-deterministic-zip.sh" "$staged/native" "$native_archive"
bash "$REPO_ROOT/images/vfs/scripts/create-deterministic-zip.sh" "$staged/npm" "$npm_archive"

export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary node-browser-bundle "$interpreter" spidermonkey-node.wasm.zst
install_local_binary node-browser-bundle "$native_archive" node-native.zip
install_local_binary node-browser-bundle "$npm_archive" npm.zip
