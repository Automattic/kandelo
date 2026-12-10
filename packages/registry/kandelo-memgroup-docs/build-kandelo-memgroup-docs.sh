#!/usr/bin/env bash
# The manual page for kandelo-memgroup, which starts a program in a memory
# group, as kandelo-memgroup-docs.zip, a lazy archive mounted at /usr/.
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
OWNER="${WASM_POSIX_DEP_KANDELO_MEMGROUP_DIR:?kandelo-memgroup dependency dir required}"

kandelo_man_pages_own_commands kandelo-memgroup-docs kandelo-memgroup 0.1.0 \
    kandelo-memgroup.1="$OWNER/kandelo-memgroup.wasm"
