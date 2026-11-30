#!/usr/bin/env bash
# Build and install the build machine's SDK driver (crates/kandelo-cc) at
# sdk/.build/bin/kandelo-cc, with the input stamp sdk/src/kandelo-cc.sh
# checks. The SDK wrappers run this on demand; run it directly to prebuild.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
OUT_DIR="$REPO_ROOT/sdk/.build/bin"
BIN="$OUT_DIR/kandelo-cc"
# Its own target directory: the SDK can be called from inside another cargo
# build (as rustc's linker), which holds the lock on the workspace target dir.
TARGET_DIR="$REPO_ROOT/sdk/.build/kandelo-cc-target"
LOCK_DIR="$OUT_DIR/.kandelo-cc.lock"

# shellcheck source=../sdk/src/kandelo-cc-inputs.sh
source "$REPO_ROOT/sdk/src/kandelo-cc-inputs.sh"

if ! command -v cargo >/dev/null 2>&1 || ! command -v rustc >/dev/null 2>&1; then
    echo "build-kandelo-cc: the SDK driver must be built, and cargo/rustc are not on PATH." >&2
    echo "       Run inside scripts/dev-shell.sh." >&2
    exit 1
fi

mkdir -p "$OUT_DIR"

# Cargo releases its target lock when the build process exits. The install
# below is outside that lock, so two wrappers can delete release/kandelo-cc
# before either install reads it. One directory lock covers the rebuild and
# the install. Waiters recheck the stamp and leave when the winner installed
# a current driver. A holder that died is replaced; an empty pid is still
# starting and is left alone.
hold_lock() {
    local holder
    while ! mkdir "$LOCK_DIR" 2>/dev/null; do
        holder="$(cat "$LOCK_DIR/pid" 2>/dev/null || true)"
        if [ -n "$holder" ] && ! kill -0 "$holder" 2>/dev/null; then
            rm -rf "$LOCK_DIR"
            continue
        fi
        sleep 0.2
    done
    printf '%s\n' "$$" > "$LOCK_DIR/pid"
}

release_lock() {
    if [ -d "$LOCK_DIR" ] && [ "$(cat "$LOCK_DIR/pid" 2>/dev/null || true)" = "$$" ]; then
        rm -rf "$LOCK_DIR"
    fi
}

hold_lock
cleanup() {
    if [ -n "${BIN_STAGE:-}" ]; then
        rm -f "$BIN_STAGE" "$STAMP_STAGE"
    fi
    release_lock
}
trap cleanup EXIT

# Record the inputs before building: a source edited during the build then
# leaves a stamp that no longer matches, and the next run rebuilds. Skip the
# build when a waiter finds that stamp already installed.
STAMP="$(kandelo_cc_inputs_stamp "$REPO_ROOT")"
if [ -x "$BIN" ] && [ "$STAMP" = "$(cat "$BIN.inputs" 2>/dev/null || true)" ]; then
    exit 0
fi
HOST_TARGET="$(rustc -vV | awk '/^host/ {print $2}')"

echo "==> Building the SDK driver (kandelo-cc) for $HOST_TARGET..."
# A package build reaches the SDK with flags meant for its own Rust target;
# none of them apply to the driver. Cargo also reads `.cargo/config.toml` from
# the caller's working directory and its parents. SpiderMonkey's tree replaces
# crates.io with third_party/rust, which does not contain this workspace's
# locked crates, so the rebuild has to run from this repo.
cd "$REPO_ROOT"
env -u RUSTFLAGS -u CARGO_ENCODED_RUSTFLAGS -u CARGO_BUILD_RUSTFLAGS \
    -u CARGO_BUILD_TARGET -u CARGO_TARGET_DIR -u CARGO_BUILD_TARGET_DIR \
    -u RUSTC -u RUSTC_WRAPPER -u RUSTC_WORKSPACE_WRAPPER \
    cargo build \
        --manifest-path "$REPO_ROOT/Cargo.toml" \
        --locked \
        --release \
        -p kandelo-cc \
        --target "$HOST_TARGET" \
        --target-dir "$TARGET_DIR"

mkdir -p "$OUT_DIR"
BIN_STAGE="$OUT_DIR/.kandelo-cc.$$.tmp"
STAMP_STAGE="$OUT_DIR/.kandelo-cc.$$.inputs.tmp"
install -m 0755 "$TARGET_DIR/$HOST_TARGET/release/kandelo-cc" "$BIN_STAGE"
printf '%s\n' "$STAMP" > "$STAMP_STAGE"
mv -f "$BIN_STAGE" "$BIN"
mv -f "$STAMP_STAGE" "$BIN.inputs"
echo "==> Installed $BIN"
