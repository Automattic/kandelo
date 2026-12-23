#!/usr/bin/env bash
# Build libXScrnSaver 1.2.5 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# WHY preset: the probe runs malloc(0), and a cross build cannot. musl
# returns a unique pointer.
kandelo_upstream_configure \
    --enable-malloc0returnsnull=no
kandelo_upstream_make
kandelo_upstream_install_library
