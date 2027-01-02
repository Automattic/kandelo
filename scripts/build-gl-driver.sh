#!/usr/bin/env bash
set -euo pipefail

# Install the GL driver (crates/kandelo-gl) in the SDK sysroot as
# lib/libEGL.a and lib/libGLESv2.a, with lib/pkgconfig/egl.pc and
# glesv2.pc, so a program's ordinary `-lEGL -lGLESv2` reaches it with no
# package dependency.
#
# Usage (inside scripts/dev-shell.sh):
#   scripts/build-gl-driver.sh [--arch wasm32-kandelo|wasm64-kandelo]
#
# scripts/build-musl.sh runs this after the musl core is current, with or
# without --core-only, so every path that provisions a sysroot installs the
# driver. The driver is a layer of its own, not part of the musl core: its
# freshness stamp is .kandelo-gl.input-hash, so a driver edit rebuilds only
# this layer and leaves libc, and every package that does not link the
# driver, untouched. Packages that link it declare the same inputs in their
# build.toml (docs/sdk-guide.md, "Sysroot platform libraries").
#
# wasm64 gets no GL archive: the driver is wasm32 only, so a wasm64 `-lEGL`
# fails to link (docs/architecture.md, Known gaps).

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ARCH="wasm32-kandelo"
while [ $# -gt 0 ]; do
    case "$1" in
        --arch)
            [ $# -ge 2 ] || { echo "Error: --arch requires a value" >&2; exit 1; }
            ARCH="$2"; shift 2 ;;
        *) echo "Unknown argument: $1" >&2; exit 1 ;;
    esac
done
case "$ARCH" in
    wasm32-kandelo) SYSROOT="$REPO_ROOT/sysroot" ;;
    wasm64-kandelo) exit 0 ;;
    *) echo "Error: unsupported arch '$ARCH'. Use wasm32-kandelo or wasm64-kandelo." >&2; exit 1 ;;
esac

# shellcheck source=build-step-input-hash.sh
source "$REPO_ROOT/scripts/build-step-input-hash.sh"

LIB_DIR="$SYSROOT/lib"
PC_DIR="$LIB_DIR/pkgconfig"
STAMP="$SYSROOT/.kandelo-gl.input-hash"
RECIPE=crates/kandelo-gl/build-archive.sh

if [ ! -d "$LIB_DIR" ]; then
    echo "Error: $LIB_DIR is missing; run scripts/build-musl.sh first." >&2
    exit 1
fi

# The archive's bytes come from the driver's Cargo closure and its recipe,
# which xtask keys the same way for every caller (`workspace-closure-sha
# --recipe`). The Khronos headers are listed because the recipe checks the
# archive's entry points against them: a header that gains a function
# makes the installed archive wrong without changing a crate.
#
# A caller's Rust flags, target or compiler wrapper must not change which
# key this computes, or fail it, so xtask runs in a clean Cargo environment.
#
# WHY a prepared xtask is preferred: local-build runs this script for many
# packages at once and names its own xtask in KANDELO_XTASK_BIN. A
# `cargo run` that rebuilds the shared target/<host>/debug/xtask replaces it
# after taking Cargo's lock, while earlier callers that released the lock may
# still be starting that file. macOS can then kill the starting process with
# SIGKILL, which prints nothing. (Cargo before 1.102 did this on macOS even
# with nothing to rebuild.)
gl_input_hash() {
    local host closure ended status=0
    local -a xtask
    if [ -n "${KANDELO_XTASK_BIN:-}" ]; then
        xtask=("$KANDELO_XTASK_BIN")
    else
        host="$(rustc -vV | sed -n 's/^host: //p')" || return
        xtask=(cargo run -q --locked -p xtask --target "$host" --)
    fi
    # Bash does not apply `set -e` inside this function's $( ) callers, so
    # check the status here: a failure must not pass for an empty key.
    closure="$(cd "$REPO_ROOT" && env -u RUSTFLAGS -u CARGO_ENCODED_RUSTFLAGS \
        -u CARGO_BUILD_RUSTFLAGS -u CARGO_BUILD_TARGET -u CARGO_TARGET_DIR \
        -u CARGO_BUILD_TARGET_DIR -u RUSTC -u RUSTC_WRAPPER -u RUSTC_WORKSPACE_WRAPPER \
        "${xtask[@]}" \
        workspace-closure-sha --crates kandelo-gl --recipe "$RECIPE")" || status=$?
    if [ "$status" -ne 0 ]; then
        ended="exit status $status"
        [ "$status" -le 128 ] || ended="$ended (killed by signal $((status - 128)))"
        echo "Error: computing the kandelo-gl closure key failed with $ended: ${xtask[*]}" >&2
        return "$status"
    fi
    [ -n "$closure" ] || { echo "Error: xtask succeeded but printed no kandelo-gl closure key: ${xtask[*]}" >&2; return 1; }
    repo_input_hash "$REPO_ROOT" \
        scripts/build-gl-driver.sh \
        scripts/build-step-input-hash.sh \
        "$RECIPE" \
        sdk/rust/wasm32-unknown-kandelo.json \
        scripts/write-graphics-pkgconfig.sh \
        libc/musl-overlay/include/EGL \
        libc/musl-overlay/include/GLES2 \
        libc/musl-overlay/include/GLES3 \
        "literal:CLOSURE=$closure"
}

gl_layer_is_current() {
    [ -f "$LIB_DIR/libGLESv2.a" ] &&
        [ -f "$PC_DIR/egl.pc" ] &&
        [ -f "$PC_DIR/glesv2.pc" ] &&
        build_step_is_current "$LIB_DIR/libEGL.a" "$STAMP" "$1"
}

INPUT_HASH="$(gl_input_hash)"
if [ "${KANDELO_BOOTSTRAP_FORCE_REBUILD:-0}" != 1 ] && gl_layer_is_current "$INPUT_HASH"; then
    echo "==> sysroot GL driver up to date ($INPUT_HASH)"
    exit 0
fi

# Package builds check the sysroot concurrently. One builder per sysroot;
# the others wait here and then find the layer current. The lock is separate
# from the musl core's, so a driver rebuild never blocks a libc check.
if [ "${KANDELO_GL_BUILD_LOCK:-}" != "$SYSROOT" ]; then
    KANDELO_GL_BUILD_LOCK="$SYSROOT" exec python3 -c '
import fcntl, os, sys
lock = open(sys.argv[1], "w")
fcntl.flock(lock, fcntl.LOCK_EX)
os.set_inheritable(lock.fileno(), True)
os.execvp(sys.argv[2], sys.argv[2:])
' "$SYSROOT.gl-build-lock" bash "$0" --arch "$ARCH"
fi

# The outputs are about to change. Without the stamp, a reader that checks
# while they do finds the layer stale and waits for the lock instead of
# trusting a half-replaced set.
rm -f "$STAMP"
STAGE="$(mktemp -d "$LIB_DIR/.kandelo-gl.XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT

# The target directory persists across sysroot builds, so a libc rebuild
# that replaces the sysroot reinstalls the driver without recompiling it.
# The recipe remaps the checkout and target paths, so the bytes do not
# depend on where the worktree is and equal any other --out build
# (scripts/test-sysroot-gl.sh).
echo "==> Building the GL driver (crates/kandelo-gl) into libEGL.a and libGLESv2.a..."
CARGO_TARGET_DIR="$REPO_ROOT/target/sysroot-kandelo-gl" \
    bash "$REPO_ROOT/$RECIPE" --out "$STAGE/libEGL.a"

# An archive that names this checkout makes every program linking it depend
# on where the checkout lives. Fail here rather than as a cache-winner
# mismatch between two worktrees hours later.
if LC_ALL=C grep -qaF "$REPO_ROOT" "$STAGE/libEGL.a"; then
    echo "ERROR: the GL driver archive embeds the checkout path $REPO_ROOT" >&2
    exit 1
fi

# One archive under both names: wasm-ld keeps the first archive that names a
# symbol, so a link naming both takes every member from one copy.
cp "$STAGE/libEGL.a" "$STAGE/libGLESv2.a"
bash "$REPO_ROOT/scripts/write-graphics-pkgconfig.sh" gles "$STAGE/pkgconfig"

# Do not label the outputs current if their sources changed during the build.
FINAL_INPUT_HASH="$(gl_input_hash)"
if [ "$INPUT_HASH" != "$FINAL_INPUT_HASH" ]; then
    echo "ERROR: GL driver inputs changed during the build; not installing" >&2
    exit 1
fi
mkdir -p "$PC_DIR"
mv -f "$STAGE/libEGL.a" "$LIB_DIR/libEGL.a"
mv -f "$STAGE/libGLESv2.a" "$LIB_DIR/libGLESv2.a"
mv -f "$STAGE/pkgconfig/egl.pc" "$PC_DIR/egl.pc"
mv -f "$STAGE/pkgconfig/glesv2.pc" "$PC_DIR/glesv2.pc"
write_build_stamp "$STAMP" "$INPUT_HASH"
echo "==> sysroot GL driver installed ($INPUT_HASH)"
