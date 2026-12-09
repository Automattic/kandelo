#!/usr/bin/env bash
# Build the Zig compiler to run inside Kandelo and install it, its standard
# library and its license into the package output. zig-browser-bundle stages
# that output as the lazy zig.zip.
set -euo pipefail

script_dir="$(cd "$(dirname "$0")" && pwd -P)"
repo="$(cd "$script_dir/../../.." && pwd -P)"
source "$repo/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$script_dir"
kandelo_package_prepare_build_roots "$script_dir" wasm32

work="$KANDELO_PACKAGE_WORK_DIR"
source_dir="$work/zig-$WASM_POSIX_DEP_VERSION"
install="$work/install"
kandelo_package_stage_primary_source zig "$source_dir" "$work"

# Keep Zig's caches in the private work root rather than the user's home.
export ZIG_GLOBAL_CACHE_DIR="$work/zig-global-cache"
export ZIG_LOCAL_CACHE_DIR="$work/zig-local-cache"
rm -rf "$install"
# The standalone script owns patching, the guest compiler build and fork
# instrumentation, so the package and the documented manual build agree.
bash "$repo/sdk/zig/build-guest-compiler.sh" "$source_dir" "$install"

# These trees are the C and C++ sources and headers Zig compiles when it
# builds libc, libc++, libunwind or TSan for a target. This compiler is built
# without LLVM, so it cannot compile C objects (`zig cc` reports that Aro does
# not support that yet). C and C++ for the Kandelo target go through the guest
# C/C++ SDK, which also supplies the libc headers. Keep lib/include, which
# holds the compiler builtin headers used when translating C.
for tree in libc libcxx libcxxabi libunwind libtsan; do
    rm -rf "$install/lib/zig/$tree"
done

out="${WASM_POSIX_DEP_OUT_DIR:?build-zig.sh runs through the package resolver}"
rm -rf "$out/lib/zig" "$out/share/licenses/zig"
mkdir -p "$out/lib" "$out/share/licenses/zig"
cp -R "$install/lib/zig" "$out/lib/zig"
cp "$source_dir/LICENSE" "$out/share/licenses/zig/LICENSE"

# build-guest-compiler.sh already fork-instrumented bin/zig; `auto` checks
# that the result carries the complete contract its fork import needs.
export WASM_POSIX_INSTALL_LOCAL_MIRROR=0 WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
source "$repo/scripts/install-local-binary.sh"
install_local_binary zig "$install/bin/zig" zig.wasm
