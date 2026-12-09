#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
work="$(mktemp -d "${WASM_POSIX_DEP_WORK_DIR:-${TMPDIR:-/tmp}}/kandelo-python-vfs.XXXXXX")"
trap 'rm -rf -- "$work"' EXIT
vfs="$work/python-vfs.kandelo-disk"
bash "$REPO_ROOT/images/vfs/scripts/build-python-vfs-image.sh" "$vfs"

if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
    # The sealed output is a composite VFS archive, not a Wasm module that the
    # installer may rewrite with fork instrumentation.
    export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
fi
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary python-vfs "$vfs"
