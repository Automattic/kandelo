#!/usr/bin/env bash
# Build libexif 0.6.25 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
kandelo_upstream_configure --disable-docs --disable-nls
kandelo_upstream_make
kandelo_upstream_install_library
