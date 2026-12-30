#!/usr/bin/env bash
# package-system build wrapper for the LAMP-stack VFS image (WordPress + MariaDB).
# Delegates to images/vfs/scripts/build-lamp-vfs-image.sh.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"

if [ -n "${KANDELO_DEP_OUT_DIR:-}" ]; then
    if [ "${KANDELO_RESOLUTION_POLICY:-}" = source-only-v1 ]; then
        : "${KANDELO_DEP_SOURCE_DIR:?SourceOnly LAMP builds require verified WordPress source}"
    fi
    : "${KANDELO_DEP_MARIADB_DIR:?resolver LAMP builds require declared MariaDB runtime files}"
fi

VFS="$REPO_ROOT/apps/browser-demos/public/lamp.kandelo-disk"
if [ -n "${KANDELO_DEP_OUT_DIR:-}" ]; then
    : "${KANDELO_DEP_WORK_DIR:?resolver VFS builds require KANDELO_DEP_WORK_DIR}"
    VFS="$KANDELO_DEP_WORK_DIR/lamp.kandelo-disk"
fi
bash "$REPO_ROOT/images/vfs/scripts/build-lamp-vfs-image.sh" "$VFS"

[ -f "$VFS" ] || { echo "ERROR: $VFS not produced by builder" >&2; exit 1; }

if [ -n "${KANDELO_DEP_OUT_DIR:-}" ]; then
    export KANDELO_INSTALL_LOCAL_MIRROR=0
    export KANDELO_INSTALL_FORK_INSTRUMENTATION=disabled
fi
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary lamp "$VFS"
