#!/usr/bin/env bash
# Apply the Kandelo patches to pristine Swift 6.4.2 sources, in the order
# README.md describes. Both the host and the guest compiler build from the
# patched tree.
#
# usage: sdk/swift/apply-patches.sh <checkout>
#
# <checkout> holds swift and llvm-project from the swift-6.4.2-RELEASE tag
# (and cmark, which needs no patch).
set -euo pipefail

if [ "$#" -ne 1 ]; then
    sed -n '6p' "$0" >&2
    exit 2
fi

checkout=$(cd "$1" && pwd)
repo=$(cd "$(dirname "$0")/../.." && pwd)
swift_patches=(target musl sdk runtime host)
for name in "${swift_patches[@]}"; do
    patch -p1 --forward --batch -d "$checkout/swift" \
        < "$repo/sdk/swift/swift-6.4.2-kandelo-$name.patch"
done
for patch_file in \
    "$repo/sdk/swift/llvm-project-swift-6.4.2-kandelo.patch" \
    "$repo/sdk/swift/llvm-project-swift-6.4.2-kandelo-spawn.patch" \
    "$repo/packages/registry/clang/patches/0004-wasm-path-statvfs.patch"; do
    patch -p1 --forward --batch -d "$checkout/llvm-project" < "$patch_file"
done
