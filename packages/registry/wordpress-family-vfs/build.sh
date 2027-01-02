#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "$0")/../../.." && pwd)"
: "${KANDELO_DEP_WORK_DIR:?image families require resolver-owned work space}"
: "${KANDELO_DEP_OUT_DIR:?image families require resolver-owned output space}"
cd "$root"
bash images/vfs/scripts/build-image-family.sh wordpress-family "$KANDELO_DEP_WORK_DIR/wordpress-family-vfs.kandelo-disk"
export KANDELO_INSTALL_LOCAL_MIRROR=0
export KANDELO_INSTALL_FORK_INSTRUMENTATION=disabled
source scripts/install-local-binary.sh
install_local_binary wordpress-family-vfs "$KANDELO_DEP_WORK_DIR/wordpress-family-vfs.kandelo-disk"
