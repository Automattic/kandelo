#!/usr/bin/env bash
# Link libc.so from the same musl sources and overlay as the SDK's libc.a.
# WHY shell: it only runs the libc build and the SDK's linker.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
source "$REPO_ROOT/sdk/activate.sh"
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
WORK_DIR="$(kandelo_package_make_work_dir libc-shared)"
trap 'rm -rf "$WORK_DIR"' EXIT

bash "$SCRIPT_DIR/compile-objects.sh" "$WORK_DIR"
cd "$WORK_DIR"
xargs wasm32posix-cc -shared -O2 -o libc.so \
    -Wl,-soname,libc.musl-wasm32.so.1 -Wl,--kandelo-libc -Wl,--kandelo-table-bound-dynsym < objects

export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary libc-shared libc.so libc-shared.so
