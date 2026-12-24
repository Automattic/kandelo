#!/usr/bin/env bash
# Build nettle 3.10.2 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# Upstream's assembly has no WebAssembly version. Its examples and test
# programs are not part of the library.
kandelo_upstream_configure --disable-assembler --disable-documentation \
    --disable-openssl
kandelo_upstream_make SUBDIRS=
kandelo_upstream_install_library SUBDIRS=
