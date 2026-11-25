#!/usr/bin/env bash
# The Zig compiler for Kandelo guests, as one archive the shell mounts at
# /usr: bin/zig and the parts of lib/zig a guest compile reads.
set -euo pipefail

recipe_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
repo="$(cd "$recipe_dir/../../.." && pwd -P)"
source "$repo/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$recipe_dir"
kandelo_package_prepare_build_roots "$recipe_dir" wasm32
source "$repo/sdk/activate.sh"

zig_version="$(zig version)"
if [ "$zig_version" != 0.17.1 ]; then
    echo "ERROR: zig-toolchain needs the dev shell's Zig 0.17.1, found $zig_version" >&2
    exit 1
fi

work="$KANDELO_PACKAGE_WORK_DIR"
source_dir="$work/zig"
install="$work/install"
stage="$work/stage"
export ZIG_GLOBAL_CACHE_DIR="$work/zig-global-cache" ZIG_LOCAL_CACHE_DIR="$work/zig-local-cache"

kandelo_package_stage_primary_source zig-toolchain "$source_dir" "$work"
# The target patches are the ones the dev shell's Zig carries; the guest
# patch makes the guest compiler delegate object emission to the SDK's Clang.
for patch_file in "$repo"/sdk/zig/*.patch "$repo"/sdk/zig/guest/*.patch; do
    patch --batch --fuzz=0 -s -d "$source_dir" -p1 < "$patch_file"
done

(cd "$source_dir" && zig build -Dtarget=wasm32-kandelo-musl -Doptimize=ReleaseSmall \
    -Denable-llvm=false -Dstrip=true -Dversion-string=0.17.1 --prefix "$install")

mkdir -p "$stage/bin" "$stage/lib/zig" "$stage/share/doc/zig"
"$repo/scripts/run-wasm-fork-instrument.sh" "$install/bin/zig.wasm" -o "$stage/bin/zig"
# This compiler lowers through the SDK, so it has no use for the libc,
# libc++ and other C sources the full lib/zig carries for `zig cc`.
for name in std compiler compiler_rt init compiler_rt.zig ubsan_rt.zig c.zig zig.h; do
    cp -R "$install/lib/zig/$name" "$stage/lib/zig/"
done
cp "$source_dir/LICENSE" "$stage/share/doc/zig/LICENSE"

source "$repo/scripts/wasm-artifact-guards.sh"
wasm_require_fork_instrumentation_if_needed "$stage/bin/zig"

bundle="$work/zig.zip"
bash "$repo/images/vfs/scripts/create-deterministic-zip.sh" "$stage" "$bundle"
export WASM_POSIX_INSTALL_LOCAL_MIRROR=0 WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
source "$repo/scripts/install-local-binary.sh"
install_local_binary zig-toolchain "$bundle" zig.zip
