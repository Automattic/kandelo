#!/bin/bash
set -euo pipefail

# Build dlopen example: shared library (.so) + main program
#
# Usage: bash examples/dlopen/build.sh

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
# WHY: the SDK resolves the sysroot and glue dir by walking up from the
# current directory (find_project_root in crates/kandelo-cc/src/toolchain.rs), not from
# this script's location. Invoked with a cwd inside a different Kandelo
# checkout it would link against THAT checkout's sysroot while the check
# below validated this one. Pin the cwd so both agree.
cd "$REPO_ROOT"
SYSROOT="$REPO_ROOT/sysroot"

find_llvm_bin() {
    if [ -n "${LLVM_BIN:-}" ] && [ -x "$LLVM_BIN/clang" ]; then
        echo "$LLVM_BIN"
        return
    fi
    if [ -n "${LLVM_PREFIX:-}" ] && [ -x "$LLVM_PREFIX/bin/clang" ]; then
        echo "$LLVM_PREFIX/bin"
        return
    fi
    if command -v clang >/dev/null 2>&1; then
        dirname "$(command -v clang)"
        return
    fi
    echo "Error: LLVM/clang not found. Run scripts/dev-shell.sh or set LLVM_BIN/LLVM_PREFIX." >&2
    exit 1
}

LLVM_BIN="$(find_llvm_bin)"

# The SDK owns both link contracts this example needs: link_flags() for the
# executable and shared_link_flags() for the side module (crates/kandelo-cc/src/flags.rs).
# This script used to carry its own copy of each, kept in step by hand (the
# 8 MiB stack reservation had to be added here separately when the SDK
# adopted it). An example is the first thing a reader copies, so it must show
# the supported way to build, not a private one.
#
# Absolute path, never a bare `wasm32-kandelo-cc`: a bare name resolves through
# PATH and can pick up a different worktree's SDK.
#
# Deliberately NOT named CC. That name is already exported in the dev shell,
# and bash keeps the export attribute when you assign to an exported name, so
# the value would reach every child process this script starts.
WASM32_CC="$REPO_ROOT/sdk/bin/wasm32-kandelo-cc"

if [ ! -f "$SYSROOT/lib/libc.a" ]; then
    echo "Error: sysroot not found. Run scripts/build-musl.sh first." >&2
    exit 1
fi

echo "=== Building dlopen example ==="

# 1. Build shared library (hello-lib.so)
#
# `-shared -fPIC` selects the SDK's side-module link: it supplies -nostdlib,
# --experimental-pic, --shared, --shared-memory, --export-all and
# --allow-undefined (shared_link_flags()), so no separate wasm-ld step and no
# intermediate object are needed.
echo "  Compiling hello-lib.so..."
"$WASM32_CC" -shared -fPIC -O2 \
    "$SCRIPT_DIR/hello-lib.c" -o "$SCRIPT_DIR/hello-lib.so"
"$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" --entry env.fork \
    "$SCRIPT_DIR/hello-lib.so" -o "$SCRIPT_DIR/hello-lib.so"

# 2. Build main program (main.wasm) with dlopen support
#
# `-ldl` is how the SDK spells the dlopen glue this program needs; the driver
# adds libc/glue/dlopen.c to the link for it (parse_args/link_dl,
# crates/kandelo-cc/src/driver.rs). Everything else the old LINK_FLAGS listed -- the syscall
# glue, compiler_rt.c, crt1.o, libc.a, -nostdlib and every -Wl, flag -- the
# driver supplies too, along with the target, the sysroot and the codegen
# flags. -O2 is the only compile choice left here.
echo "  Compiling main.wasm..."
"$WASM32_CC" -O2 -ldl "$SCRIPT_DIR/main.c" -o "$SCRIPT_DIR/main.wasm"
"$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" \
    "$SCRIPT_DIR/main.wasm" -o "$SCRIPT_DIR/main.wasm"

echo "=== Build complete ==="
echo "  Library: $SCRIPT_DIR/hello-lib.so"
echo "  Program: $SCRIPT_DIR/main.wasm"
echo ""
echo "Run with:"
echo "  npx tsx examples/dlopen/serve.ts"
