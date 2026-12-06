#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 3 ]]; then
    printf 'Usage: %s <D SDK directory> <wasm32 libcxx package directory> <output-directory>\n' "$0" >&2
    exit 2
fi

sdk_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$sdk_dir/../.." && pwd)"
sdk="$(cd "$1" && pwd)"
libcxx="$(cd "$2" && pwd)"
mkdir -p "$3"
work="$(mktemp -d "$(cd "$3" && pwd)/kandelo-guest-d.XXXXXXXX")"
printf 'Guest D build directory: %s\n' "$work"

cd "$REPO_ROOT"
source sdk/activate.sh
source scripts/package-build-roots.sh
source sdk/d/lib.sh
: "${KANDELO_LLVM_DEV:?Run this script from scripts/dev-shell.sh}"
: "${KANDELO_D_LLVM_PREFIX:?Set this to the optional d-llvm flake package}"
llvm_prefix="$(cd "$KANDELO_D_LLVM_PREFIX" && pwd)"
kandelo_d_require_llvm "$llvm_prefix/bin/llvm-config"
export WASM_POSIX_DEP_WORK_DIR="$work" WASM_POSIX_DEP_LIBCXX_DIR="$libcxx"
export WASM_POSIX_SYSROOT
WASM_POSIX_SYSROOT="$(kandelo_package_prepare_private_sysroot guest-d "$REPO_ROOT/sysroot" libcxx)"

# The resolver stages the pinned llvm-project source, as it does for the
# d-browser-bundle package.
kandelo_package_stage_source_dependency llvm-project-source "$work/llvm-pristine" "$work"
kandelo_d_prepare_llvm_source "$work/llvm-pristine" "$work/llvm-source"
rm -rf "$work/llvm-pristine"
kandelo_d_build_guest_tree "$sdk" "$work/llvm-source" "$llvm_prefix/bin/llvm-tblgen" "$work"
printf 'Guest D SDK /usr tree: %s\n' "$work/usr"
