#!/usr/bin/env bash
# Build simdutf 8.2.0 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# The library is C++. The private sysroot adds libc++'s headers.
export WASM_POSIX_SYSROOT
WASM_POSIX_SYSROOT="$(kandelo_package_prepare_private_sysroot \
    "$PKG_NAME" "$REPO_ROOT/sysroot" libcxx)"
cmake -S "$PKG_SRC" -B "$PKG_BUILD" \
    -DCMAKE_SYSTEM_NAME=Kandelo -DCMAKE_MODULE_PATH="$REPO_ROOT/sdk/cmake" \
    -DCMAKE_SYSTEM_PROCESSOR=wasm32 \
    -DCMAKE_C_COMPILER=wasm32posix-cc -DCMAKE_CXX_COMPILER=wasm32posix-c++ \
    -DCMAKE_AR="$(command -v wasm32posix-ar)" \
    -DCMAKE_RANLIB="$(command -v wasm32posix-ranlib)" \
    -DCMAKE_CXX_FLAGS=-fwasm-exceptions -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY \
    -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_INSTALL_LIBDIR=lib \
    -DBUILD_SHARED_LIBS=OFF -DSIMDUTF_TESTS=OFF -DSIMDUTF_TOOLS=OFF \
    -DSIMDUTF_ICONV=OFF
kandelo_upstream_make
kandelo_upstream_install_library
