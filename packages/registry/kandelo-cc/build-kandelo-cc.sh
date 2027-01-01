#!/usr/bin/env bash
set -euo pipefail

# Build the SDK driver (crates/kandelo-cc) for wasm32-unknown-kandelo-std,
# in resolver-owned roots.
#
# The crate lives in the repository workspace, whose other members target
# other platforms. Copy the driver and its local dependency closure into a
# private workspace under the work dir, so nothing is written to the checkout
# and Cargo resolves only its graph against the repository's Cargo.lock.
# Development dependencies are not part of the packaged program.

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"

# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/package-build-roots.sh"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/package-stage-crates.sh"
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
WORK_DIR="$KANDELO_PACKAGE_WORK_DIR"
TRIPLE="wasm32-unknown-kandelo-std"

for tool in cargo rustc wasm32posix-cc; do
    command -v "$tool" >/dev/null || { echo "ERROR: $tool not found; enter scripts/dev-shell.sh" >&2; exit 1; }
done

SRC_DIR="$WORK_DIR/src"
rm -rf "$SRC_DIR"
kandelo_stage_crates "$REPO_ROOT" kandelo-cc "$SRC_DIR"

TARGET_DIR="$WORK_DIR/target"
(
    # Kandelo's Rust build environment (private std, the libc fork, vendored
    # crates, remapped paths), kept to this subshell: install_local_binary
    # later runs the repository's own host tools through cargo.
    # shellcheck source=/dev/null
    source "$REPO_ROOT/scripts/package-rust-build-env.sh"
    # WHY: The embedded and standalone fork instrumenters share the same
    # target-specific Rust crate ports.
    kandelo_package_rust_build_env "$REPO_ROOT" "$SRC_DIR" "$WORK_DIR" \
        "$REPO_ROOT/packages/registry/wasm-fork-instrument/patches"
    export CC_wasm32_unknown_kandelo_std=wasm32posix-cc
    export AR_wasm32_unknown_kandelo_std=llvm-ar
    # The private sysroot's prebuilt std carries no LLVM bitcode, so the
    # workspace release profile's LTO cannot run for this target.
    export CARGO_PROFILE_RELEASE_LTO=false
    echo "==> Building kandelo-cc for $TRIPLE..."
    cd "$SRC_DIR"
    cargo build --locked --release --target "$TRIPLE" --target-dir "$TARGET_DIR" \
        -p kandelo-cc --bin kandelo-cc --bin kandelo-rustc-wrapper
)
for program in kandelo-cc kandelo-rustc-wrapper; do
    [ -f "$TARGET_DIR/$TRIPLE/release/$program.wasm" ] || { echo "ERROR: $program.wasm not built" >&2; exit 1; }
done

cd "$REPO_ROOT"
if [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ] && [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
    export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
fi
source "$REPO_ROOT/scripts/install-local-binary.sh"
for program in kandelo-cc kandelo-rustc-wrapper; do
    install_local_binary kandelo-cc "$TARGET_DIR/$TRIPLE/release/$program.wasm" "$program.wasm"
done
