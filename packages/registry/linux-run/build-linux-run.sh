#!/usr/bin/env bash
# Build the client for Kandelo's guest-local Linux service.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$HERE" wasm32
kandelo_package_select_source_root "$REPO_ROOT"

if [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ] && [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
    export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
fi

source "$REPO_ROOT/sdk/activate.sh"
export WASM_POSIX_SYSROOT="$REPO_ROOT/sysroot"
wasm32posix-cc -std=c11 -O2 -Wall -Wextra -Werror \
    "$KANDELO_PACKAGE_SOURCE_ROOT/packages/registry/linux-run/linux-run.c" \
    "$KANDELO_PACKAGE_SOURCE_ROOT/packages/registry/linux-run/linux-run-state.c" \
    "$KANDELO_PACKAGE_SOURCE_ROOT/packages/registry/linux-run/linux-run-agent.c" \
    -o "$KANDELO_PACKAGE_WORK_DIR/linux-run.wasm"

source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary linux-run "$KANDELO_PACKAGE_WORK_DIR/linux-run.wasm" linux-run.wasm
