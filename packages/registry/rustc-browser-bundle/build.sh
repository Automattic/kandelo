#!/usr/bin/env bash
# Package the already instrumented executables as individual lazy downloads.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
source "$repo/scripts/package-build-roots.sh"
if [ "${WASM_POSIX_DEP_TARGET_ARCH:-}" != wasm32 ]; then
    echo "rustc-browser-bundle requires the wasm32 Rust toolchain" >&2
    exit 2
fi
kandelo_package_prepare_build_roots "$here" wasm32
rustc_dir="${WASM_POSIX_DEP_RUSTC_DIR:?resolver must provide the rustc dependency}"
source "$repo/scripts/install-local-binary.sh"
export WASM_POSIX_INSTALL_LOCAL_MIRROR=0

for tool in rustc rustdoc clippy-driver; do
    output="$WASM_POSIX_DEP_WORK_DIR/$tool.wasm.zst"
    zstd -q -19 -o "$output" "$rustc_dir/$tool.wasm"
    install_local_binary rustc-browser-bundle "$output" "$tool.wasm.zst"
done
