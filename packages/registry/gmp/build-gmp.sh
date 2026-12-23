#!/usr/bin/env bash
# Build gmp 6.3.0 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# Upstream's assembly has no WebAssembly version; the C code is complete.
kandelo_upstream_configure --disable-assembly
kandelo_upstream_make
kandelo_upstream_install_library
