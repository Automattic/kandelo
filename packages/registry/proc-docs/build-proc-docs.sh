#!/usr/bin/env bash
# Package the authored proc(5) man page (packages/registry/proc-docs/proc.5)
# as a root-relative lazy-archive zip. The page documents this kernel's
# /proc files, so it is authored in-tree rather than vendored.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32

STAGE="$KANDELO_PACKAGE_WORK_DIR/stage"
rm -rf "$STAGE"
mkdir -p "$STAGE/share/man/man5"
cp "$SCRIPT_DIR/proc.5" "$STAGE/share/man/man5/proc.5"

ARCHIVE="$KANDELO_PACKAGE_WORK_DIR/proc-docs.zip"
rm -f "$ARCHIVE"
bash "$REPO_ROOT/images/vfs/scripts/create-deterministic-zip.sh" "$STAGE" "$ARCHIVE"

# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/install-local-binary.sh"
if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    WASM_POSIX_INSTALL_LOCAL_MIRROR=0 WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled \
        install_local_binary proc-docs "$ARCHIVE" proc-docs.zip
else
    WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled \
        install_local_binary proc-docs "$ARCHIVE" proc-docs.zip
fi
