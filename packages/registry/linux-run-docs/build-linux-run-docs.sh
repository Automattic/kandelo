#!/usr/bin/env bash
# Generate linux-run.1 from the Kandelo program and install the lazy archive.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$HERE" wasm32
source "$REPO_ROOT/scripts/install-package-man-pages.sh"
OWNER="${WASM_POSIX_DEP_LINUX_RUN_DIR:?linux-run dependency dir required}"

kandelo_man_pages_own_commands linux-run-docs linux-run 0.1.0 \
    linux-run.1="$OWNER/linux-run.wasm"
