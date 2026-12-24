#!/usr/bin/env bash
# Build shared-mime-info 2.4 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# update-mime-database is C++. The private sysroot adds libc++'s headers.
export WASM_POSIX_SYSROOT
WASM_POSIX_SYSROOT="$(kandelo_package_prepare_private_sysroot \
    "$PKG_NAME" "$REPO_ROOT/sysroot" libcxx)"
# The build also renders the specification to HTML, which it does not install,
# and xmlto downloads a DTD for that. true(1) stands in for xmlto.
NO_XMLTO="$KANDELO_PACKAGE_WORK_DIR/no-xmlto.ini"
printf "[binaries]\nxmlto = 'true'\n" > "$NO_XMLTO"
kandelo_upstream_meson --cross-file "$NO_XMLTO" -Dbuild-tests=false
kandelo_upstream_ninja
source "$REPO_ROOT/scripts/upstream-program.sh"
kandelo_upstream_stage
kandelo_upstream_programs update-mime-database
kandelo_upstream_data shared-mime-info-data.zip
