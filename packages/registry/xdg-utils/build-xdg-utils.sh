#!/usr/bin/env bash
# Build xdg-utils for Kandelo as xdg-utils.zip, mounted at /usr. See
# scripts/package-guest-script-tree.sh.
#
# Upstream's make writes each command's --help text from its DocBook page
# with xmlto. The pages name the DocBook 4.1.2 DTD, which the dev shell
# does not carry (it has 4.4 and 4.5), and they use none of its entities,
# so xmlto runs without validating them. configure keeps a preset XMLTO
# only when it is an absolute path.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$HERE"
source "$REPO_ROOT/scripts/package-guest-script-tree.sh"
export XMLTO="$(command -v xmlto) --skip-validation"
kandelo_package_guest_script_tree xdg-utils xdg-utils.zip
