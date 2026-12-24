#!/usr/bin/env bash
# Build libtasn1 4.21.0 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
kandelo_upstream_configure --disable-doc
kandelo_upstream_make -C lib
kandelo_upstream_install_library -C lib
