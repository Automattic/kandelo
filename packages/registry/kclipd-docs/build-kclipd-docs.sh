#!/usr/bin/env bash
# Manual page for the clipboard agent kclipd, as kclipd-docs.zip, a lazy archive mounted at /usr/.
# Kandelo writes this command and its --help;
# kandelo_man_pages_own_commands lays out what it prints inside Kandelo.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$HERE" wasm32
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/install-package-man-pages.sh"
OWNER="${KANDELO_DEP_KCLIPD_DIR:?kclipd dependency dir required}"

kandelo_man_pages_own_commands --native kclipd-docs kclipd 0.1.0 \
    kclipd.1="$OWNER/kclipd.wasm"
