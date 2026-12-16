#!/usr/bin/env bash
#
# Build gcc-aliases.zip, a lazy archive mounted at /usr whose bin/gcc and
# bin/g++ link to the SDK's clang and clang++.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
WORK_DIR="${WASM_POSIX_DEP_WORK_DIR:?WASM_POSIX_DEP_WORK_DIR is required}"

staging="$WORK_DIR/staging"
rm -rf "$staging"
mkdir -p "$staging/bin"
ln -s clang "$staging/bin/gcc"
ln -s clang++ "$staging/bin/g++"

archive="$WORK_DIR/gcc-aliases.zip"
bash "$REPO_ROOT/images/vfs/scripts/create-deterministic-zip.sh" "$staging" "$archive"

export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary gcc-aliases "$archive" gcc-aliases.zip
