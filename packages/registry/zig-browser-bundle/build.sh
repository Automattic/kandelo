#!/usr/bin/env bash
set -euo pipefail

script_dir="$(cd "$(dirname "$0")" && pwd -P)"
repo="$(cd "$script_dir/../../.." && pwd -P)"
source "$repo/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$script_dir"
kandelo_package_prepare_build_roots "$script_dir" wasm32

work="$KANDELO_PACKAGE_WORK_DIR"
source_dir="$work/zig-$WASM_POSIX_DEP_VERSION"
install="$work/install"
kandelo_package_stage_primary_source zig-browser-bundle "$source_dir" "$work"

# Keep Zig's caches in the private work root rather than the user's home.
export ZIG_GLOBAL_CACHE_DIR="$work/zig-global-cache"
export ZIG_LOCAL_CACHE_DIR="$work/zig-local-cache"
rm -rf "$install"
# The standalone script owns patching, the guest compiler build and fork
# instrumentation, so the package and the documented manual build agree.
bash "$repo/sdk/zig/build-guest-compiler.sh" "$source_dir" "$install"

bundle="$work/zig.zip"
bash "$script_dir/stage-bundle.sh" "$install" "$source_dir/LICENSE" "$bundle"

export WASM_POSIX_INSTALL_LOCAL_MIRROR=0 WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
source "$repo/scripts/install-local-binary.sh"
install_local_binary zig-browser-bundle "$bundle" zig.zip
