#!/usr/bin/env bash
# Build the Swift compiler (swift-frontend) and its standard library to run
# inside Kandelo and install them into the package output, laid out as the
# /usr tree they run from. swift-browser-bundle stages that output as the
# lazy swift.zip.
set -euo pipefail

script_dir="$(cd "$(dirname "$0")" && pwd -P)"
repo="$(cd "$script_dir/../../.." && pwd -P)"
source "$repo/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$script_dir"
kandelo_package_prepare_build_roots "$script_dir" wasm32

work="$KANDELO_PACKAGE_WORK_DIR"
checkout="$work/checkout"
mkdir -p "$checkout"
kandelo_package_stage_primary_source swift "$checkout/swift" "$work"
kandelo_package_stage_source_dependency swift-llvm-project-source "$checkout/llvm-project" "$work"
kandelo_package_stage_source_dependency swift-cmark-source "$checkout/cmark" "$work"
bash "$repo/sdk/swift/apply-patches.sh" "$checkout"

# Swift's compiler is partly written in Swift, so building the patched host
# compiler needs an existing Swift compiler. It is the flake's swift-bootstrap
# package (flake.nix and flake.lock are build inputs). Nix is not a dev-shell
# tool; scripts/dev-shell.sh exports the Nix that entered the shell as
# KANDELO_NIX_BIN. The out-link is a GC root for the length of the build.
: "${KANDELO_NIX_BIN:?run through scripts/dev-shell.sh, which sets KANDELO_NIX_BIN}"
"$KANDELO_NIX_BIN" build --accept-flake-config --out-link "$work/swift-bootstrap" \
    "$repo#swift-bootstrap"

host_build="$work/host"
bash "$repo/sdk/swift/build-host.sh" "$checkout" "$work/swift-bootstrap" "$host_build"
bash "$repo/sdk/swift/build-guest.sh" "$checkout" "$host_build" \
    "$WASM_POSIX_DEP_LIBCXX_DIR" "$WASM_POSIX_DEP_LIBUUID_DIR" "$work/guest"
usr="$work/guest/install/usr"

out="${WASM_POSIX_DEP_OUT_DIR:?build-swift.sh runs through the package resolver}"
rm -rf "$out/lib/swift" "$out/lib/swift_static" "$out/share/swift" "$out/share/licenses"
mkdir -p "$out/lib" "$out/share"
cp -R "$usr/lib/swift" "$usr/lib/swift_static" "$out/lib/"
cp -R "$usr/share/swift" "$usr/share/licenses" "$out/share/"

# build-guest.sh already fork-instrumented and ABI-stamped bin/swift-frontend;
# `auto` checks that the result carries the complete contract it needs.
export WASM_POSIX_INSTALL_LOCAL_MIRROR=0 WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
source "$repo/scripts/install-local-binary.sh"
install_local_binary swift "$usr/bin/swift-frontend" swift-frontend.wasm
