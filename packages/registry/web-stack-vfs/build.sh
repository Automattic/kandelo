#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "$0")/../../.." && pwd)"
: "${KANDELO_DEP_WORK_DIR:?image families require resolver-owned work space}"
: "${KANDELO_DEP_OUT_DIR:?image families require resolver-owned output space}"
cd "$root"
bash images/vfs/scripts/build-image-family.sh web-stack "$KANDELO_DEP_WORK_DIR/web-stack-vfs.kandelo-disk"
export KANDELO_INSTALL_LOCAL_MIRROR=0
export KANDELO_INSTALL_FORK_INSTRUMENTATION=disabled
source scripts/install-local-binary.sh
install_local_binary web-stack-vfs "$KANDELO_DEP_WORK_DIR/web-stack-vfs.kandelo-disk"
