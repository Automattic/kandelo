#!/usr/bin/env bash
# Build and install the build machine's SDK driver (crates/kandelo-cc) at
# sdk/.build/bin/kandelo-cc, with its identity stamp and the witness
# sdk/src/kandelo-cc.sh checks. The SDK wrappers run this on demand; run it
# directly to prebuild.
#
# The stamp is xtask's closure key over the crate and this recipe
# (`workspace-closure-sha --crates kandelo-cc --recipe
# scripts/build-kandelo-cc.sh`), derived from Cargo's dependency graph
# rather than a hand list of files (Rust GPU slice 8, ruling F16). The
# witness (sdk/src/kandelo-cc-witness.sh) is the per-compile change check
# over the paths that key reads.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
OUT_DIR="$REPO_ROOT/sdk/.build/bin"
BIN="$OUT_DIR/kandelo-cc"
# Its own target directory: the SDK can be called from inside another cargo
# build (as rustc's linker), which holds the lock on the workspace target dir.
# xtask, which computes the stamp, runs from the same directory for the
# same reason.
TARGET_DIR="$REPO_ROOT/sdk/.build/kandelo-cc-target"

# shellcheck source=../sdk/src/kandelo-cc-witness.sh
source "$REPO_ROOT/sdk/src/kandelo-cc-witness.sh"

if ! command -v cargo >/dev/null 2>&1 || ! command -v rustc >/dev/null 2>&1; then
    echo "build-kandelo-cc: the SDK driver must be checked or built, and cargo/rustc are not on PATH." >&2
    echo "       Run inside scripts/dev-shell.sh." >&2
    exit 1
fi
HOST_TARGET="$(rustc -vV | awk '/^host/ {print $2}')"

# The SDK can be built on first use from inside a cross-compiling recipe.
# Cargo's native dependencies must use build-machine tools and flags, even
# when the caller has selected different defaults for its target.
host_cargo() {
    env -u CC -u CXX -u AR -u RANLIB -u AS -u LD -u NM -u CPP \
        -u CFLAGS -u CXXFLAGS -u CPPFLAGS -u LDFLAGS -u ARFLAGS \
        -u TARGET_CC -u TARGET_CXX -u TARGET_AR -u TARGET_RANLIB \
        -u TARGET_CFLAGS -u TARGET_CXXFLAGS -u TARGET_ARFLAGS \
        -u RUSTFLAGS -u CARGO_ENCODED_RUSTFLAGS -u CARGO_BUILD_RUSTFLAGS \
        -u CARGO_BUILD_TARGET -u CARGO_TARGET_DIR -u CARGO_BUILD_TARGET_DIR \
        -u RUSTC -u RUSTC_WRAPPER -u RUSTC_WORKSPACE_WRAPPER \
        cargo "$@"
}
closure() {
    (cd "$REPO_ROOT" && host_cargo run -q --locked --manifest-path "$REPO_ROOT/Cargo.toml" \
        -p xtask --target "$HOST_TARGET" --target-dir "$TARGET_DIR" -- \
        workspace-closure-sha --crates kandelo-cc --recipe scripts/build-kandelo-cc.sh "$@")
}

# Cargo releases its target lock before the install below. Keep one writer
# across the build and publication so another Cargo invocation cannot replace
# the executable while it is being installed.
if [ "${KANDELO_CC_BUILD_LOCK:-}" != "$OUT_DIR" ]; then
    mkdir -p "$OUT_DIR"
    KANDELO_CC_BUILD_LOCK="$OUT_DIR" exec python3 -c '
import fcntl, os, sys
lock = open(sys.argv[1], "w")
fcntl.flock(lock, fcntl.LOCK_EX)
os.set_inheritable(lock.fileno(), True)
os.execvp(sys.argv[2], sys.argv[2:])
' "$OUT_DIR/.kandelo-cc.lock" bash "$0" "$@"
fi

# Read the inputs after taking the lock. A parallel wrapper may have already
# installed the correct driver while this invocation was waiting.
PATHS_STAGE="$OUT_DIR/.kandelo-cc.$$.paths.tmp"
WITNESS_STAGE="$OUT_DIR/.kandelo-cc.$$.witness.tmp"
STAMP_STAGE="$OUT_DIR/.kandelo-cc.$$.inputs.tmp"
BIN_STAGE="$OUT_DIR/.kandelo-cc.$$.tmp"
trap 'rm -f "$BIN_STAGE" "$STAMP_STAGE" "$PATHS_STAGE" "$WITNESS_STAGE"' EXIT
if [ "${1:-}" = --if-stale ] && [ -x "$BIN" ] && [ -s "$BIN.witness" ] &&
    [ "$(kandelo_cc_witness "$REPO_ROOT" "$BIN.paths" 2>/dev/null)" = "$(cat "$BIN.witness" 2>/dev/null)" ]; then
    exit 0
fi
closure --list > "$PATHS_STAGE"
# The witness is taken before the key: an edit between the two leaves a
# witness that no longer matches, so the next run checks again.
kandelo_cc_witness "$REPO_ROOT" "$PATHS_STAGE" > "$WITNESS_STAGE"
STAMP="$(closure)"
[ -n "$STAMP" ] || { echo "build-kandelo-cc: xtask printed no stamp" >&2; exit 1; }
publish_witness() {
    mv -f "$PATHS_STAGE" "$BIN.paths"
    mv -f "$WITNESS_STAGE" "$BIN.witness"
}
if [ "${1:-}" = --if-stale ] && [ -x "$BIN" ] && [ "$STAMP" = "$(cat "$BIN.inputs" 2>/dev/null)" ]; then
    # Only the witness moved (an edit that was reverted, a touched file
    # with the same content elsewhere in the closure): keep the driver.
    publish_witness
    exit 0
fi
cd "$REPO_ROOT"

echo "==> Building the SDK driver (kandelo-cc) for $HOST_TARGET..."
host_cargo build \
        --manifest-path "$REPO_ROOT/Cargo.toml" \
        --locked \
        --release \
        -p kandelo-cc \
        --target "$HOST_TARGET" \
        --target-dir "$TARGET_DIR"

install -m 0755 "$TARGET_DIR/$HOST_TARGET/release/kandelo-cc" "$BIN_STAGE"
printf '%s\n' "$STAMP" > "$STAMP_STAGE"
mv -f "$BIN_STAGE" "$BIN"
mv -f "$STAMP_STAGE" "$BIN.inputs"
publish_witness
trap - EXIT
echo "==> Installed $BIN"
