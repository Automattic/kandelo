#!/bin/bash
# Build and install the build machine's wasm-fork-instrument.
# `--if-stale` keeps an installed tool that matches the current sources.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
HOST_TARGET="${HOST_TARGET:-$(rustc -vV | awk '/^host/ {print $2}')}"
TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
OUT_DIR="$REPO_ROOT/tools/bin"
BIN="$OUT_DIR/wasm-fork-instrument"
STAMP="$BIN.input-hash"

# shellcheck source=fork-instrument-tool-input-hash.sh
source "$REPO_ROOT/scripts/fork-instrument-tool-input-hash.sh"

# Cargo releases its target lock before the install below, and every cargo
# build deletes and re-creates the executable. Keep one writer across both, as
# build-kandelo-cc.sh does, so a parallel build cannot remove the file while
# this one installs it.
mkdir -p "$OUT_DIR"
if [ "${KANDELO_FORK_TOOL_BUILD_LOCK:-}" != "$OUT_DIR" ]; then
    KANDELO_FORK_TOOL_BUILD_LOCK="$OUT_DIR" exec python3 -c '
import fcntl, os, sys
lock = open(sys.argv[1], "w")
fcntl.flock(lock, fcntl.LOCK_EX)
os.set_inheritable(lock.fileno(), True)
os.execvp(sys.argv[2], sys.argv[2:])
' "$OUT_DIR/.wasm-fork-instrument.lock" bash "$0" "$@"
fi

# A parallel caller may have installed the current tool while this one waited.
if [ "${1:-}" = --if-stale ] && [ -x "$BIN" ] &&
    [ "$(fork_instrument_tool_input_hash "$REPO_ROOT")" = "$(cat "$STAMP" 2>/dev/null)" ]; then
    exit 0
fi

echo "==> Building wasm-fork-instrument for $HOST_TARGET..."
# This is a native build even when a guest recipe invokes it.
# Keep guest compiler flags out of cc-rs dependencies such as bundled SQLite.
env -u CC -u CXX -u AR -u RANLIB \
    -u CFLAGS -u CXXFLAGS -u CPPFLAGS -u LDFLAGS \
    CARGO_TARGET_DIR="$TARGET_DIR" cargo build \
    --manifest-path "$REPO_ROOT/Cargo.toml" \
    --profile instrumenter \
    -p fork-instrument \
    --target "$HOST_TARGET"

BIN_STAGE="$OUT_DIR/.wasm-fork-instrument.$$.tmp"
STAMP_STAGE="$OUT_DIR/.wasm-fork-instrument.$$.input-hash.tmp"
trap 'rm -f "$BIN_STAGE" "$STAMP_STAGE"' EXIT
install -m 0755 \
    "$TARGET_DIR/$HOST_TARGET/instrumenter/wasm-fork-instrument" \
    "$BIN_STAGE"

"$BIN_STAGE" --help >/dev/null
fork_instrument_tool_input_hash "$REPO_ROOT" > "$STAMP_STAGE"
mv -f "$BIN_STAGE" "$BIN"
mv -f "$STAMP_STAGE" "$STAMP"
trap - EXIT
echo "==> Installed $BIN"
