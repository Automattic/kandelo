#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
# WHY: cargo's lock serializes builds in a shared target dir, but the copy
# out of $OUT below runs after cargo releases it, so a concurrent resolve
# could swap the file mid-copy. A resolver build gets a private target dir
# under its work root; a standalone run keeps the checkout's target/.
if [ -z "${CARGO_TARGET_DIR:-}" ] && [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ]; then
    CARGO_TARGET_DIR="$WASM_POSIX_DEP_WORK_DIR/target"
fi
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
export CARGO_TARGET_DIR
OUT="$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/kandelo_kernel.wasm"
source "$REPO_ROOT/scripts/wasm-artifact-guards.sh"
source "$SCRIPT_DIR/required-host-exports.sh"

cd "$REPO_ROOT"

# A released cargo also takes -Z options when RUSTC_BOOTSTRAP=1 is set, as
# when Kandelo's kernel is built inside Kandelo.
if ! cargo -Z help >/dev/null 2>&1; then
    if command -v nix >/dev/null 2>&1; then
        echo "build-kernel: active cargo does not accept -Z options; re-entering scripts/dev-shell.sh" >&2
        exec bash "$REPO_ROOT/scripts/dev-shell.sh" bash "$SCRIPT_DIR/build-kernel.sh"
    fi
    echo "build-kernel: active cargo does not support -Z build-std and nix is unavailable" >&2
    exit 1
fi

# --locked: never rewrite the checkout's Cargo.lock from a package build.
# KIFS authenticates every data block and index page. Optimize the compression
# rounds for throughput within the otherwise size-optimized kernel.
cargo --config 'profile.release.package.sha2.opt-level=3' build --locked --release -p kandelo -Z build-std=core,alloc

if [ ! -f "$OUT" ]; then
    echo "build-kernel: expected output not found: $OUT" >&2
    exit 1
fi

wasm_require_kernel_host_exports "$OUT" "$REPO_ROOT/abi/snapshot.json"

wasm_require_target_aware_exec_authority "$OUT"

if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    # WHY: a resolver build owns only its sealed output directory. Writing a
    # checkout-wide resolver mirror here would leak an untracked side effect
    # across package transactions and destroy the caller's candidate identity.
    mkdir -p "$WASM_POSIX_DEP_OUT_DIR"
    cp "$OUT" "$WASM_POSIX_DEP_OUT_DIR/kandelo-kernel.wasm"
    echo "build-kernel: installed $WASM_POSIX_DEP_OUT_DIR/kandelo-kernel.wasm"
    exit 0
fi

# NOTE: standalone (non-resolver) runs used to also `install_local_binary
# kernel "$OUT" kandelo-kernel.wasm` here, writing a second, ambient
# `local-binaries/kandelo-kernel.wasm` copy alongside the engine's own
# canonical `local-binaries/source-only-v1/kernel.wasm`. That is the
# divergent second copy the single-tier design
# (docs/plans/2026-08-26-unified-build-front-door-design.md, "Component 2:
# One artifact tier") intends to eliminate: the engine is the sole owner of
# where a built kernel lives, so a standalone build-kernel.sh run installs
# only the host/wasm copy below, which is a distinct, still-needed
# convenience path (e.g. for a dev-server kernel), not a resolver tier.
mkdir -p "$REPO_ROOT/host/wasm"
cp "$OUT" "$REPO_ROOT/host/wasm/kandelo-kernel.wasm"
echo "build-kernel: installed host/wasm/kandelo-kernel.wasm"
