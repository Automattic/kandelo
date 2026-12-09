#!/usr/bin/env bash
# package-system build wrapper for the MariaDB test VFS image.
#
# The same builder supplies the browser runner and the package output.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
WORK_DIR="${WASM_POSIX_DEP_WORK_DIR:-$SCRIPT_DIR}"

mkdir -p "$WORK_DIR"
STAGE="$WORK_DIR/mariadb-test.kandelo-disk"
MARIADB_TEST_VFS_OUT="$STAGE" \
    bash "$REPO_ROOT/images/vfs/scripts/build-mariadb-test-vfs-image.sh" "$@"
[ -f "$STAGE" ] || { echo "ERROR: $STAGE not produced" >&2; exit 1; }

if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
    export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
fi
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary mariadb-test "$STAGE"
