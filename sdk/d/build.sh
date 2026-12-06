#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 2 ]]; then
    printf 'Usage: %s <output-directory> <host-ldmd2>\n' "$0" >&2
    exit 2
fi

sdk_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$sdk_dir/../.." && pwd)"
bootstrap="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"
if [[ ! -x "$bootstrap" ]]; then
    printf 'LDC bootstrap compiler is unavailable at %s\n' "$bootstrap" >&2
    exit 1
fi
: "${KANDELO_LLVM_DEV:?Run this script from scripts/dev-shell.sh}"
: "${KANDELO_D_LLVM_PREFIX:?Set this to the optional d-llvm flake package}"
llvm_prefix="$(cd "$KANDELO_D_LLVM_PREFIX" && pwd)"

mkdir -p "$1"
work="$(mktemp -d "$(cd "$1" && pwd)/kandelo-d.XXXXXXXX")"
printf 'D SDK build directory: %s\n' "$work"

cd "$REPO_ROOT"
source sdk/activate.sh
source scripts/package-build-roots.sh
source sdk/d/lib.sh
kandelo_d_require_llvm "$llvm_prefix/bin/llvm-config"
bash scripts/build-musl.sh --ensure --core-only
export WASM_POSIX_SYSROOT="${WASM_POSIX_SYSROOT:-$REPO_ROOT/sysroot}"

# The LDC release, URL and checksum come from the package manifest.
kandelo_package_load_source_metadata packages/registry/d-browser-bundle
kandelo_package_stage_verified_source d-browser-bundle "$work/ldc-pristine" "" \
    "$WASM_POSIX_DEP_SOURCE_URL" "$WASM_POSIX_DEP_SOURCE_SHA256" "$work"
kandelo_d_prepare_ldc_source "$work/ldc-pristine" "$work/release-src"
rm -rf "$work/ldc-pristine"
kandelo_d_build_host_sdk "$work" "$bootstrap" "$llvm_prefix/bin/llvm-config"
printf 'D SDK is available at %s\n' "$work"
