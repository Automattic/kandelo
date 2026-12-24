#!/usr/bin/env bash
# Build vte 0.84.3 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
for change in "$SCRIPT_DIR"/patches/*.patch; do
    patch --fuzz=0 -p1 -d "$PKG_SRC" < "$change"
done
# The library is C++. The private sysroot adds libc++'s headers.
export WASM_POSIX_SYSROOT
WASM_POSIX_SYSROOT="$(kandelo_package_prepare_private_sysroot \
    "$PKG_NAME" "$REPO_ROOT/sysroot" libcxx)"
# GLib code casts callbacks to types with more arguments; see
# docs/sdk-workarounds.md#callback-casts.
PKG_CFLAGS="-fwasm-exceptions --kandelo-callback-casts"
# fast_float is headers without a .pc file.
PKG_CPPFLAGS="-D__kandelo__ -I$WASM_POSIX_DEP_FAST_FLOAT_DIR/include"
# Not a patch: VTE supports systems without packet mode. Remove it when
# docs/posix-status.md lists TIOCPKT as implemented.
PKG_CPPFLAGS+=" -include $SCRIPT_DIR/include/kandelo-no-packet-mode.h"
# With GnuTLS, VTE encrypts the scrollback it keeps in temporary files.
kandelo_upstream_meson -Dgtk4=false -Dgir=false -Dvapi=false -Dglade=false \
    -Dgnutls=true -D_systemd=false -Dapp=false -Ddocs=false
kandelo_upstream_ninja src/libvte-2.91.a
kandelo_upstream_install_library --tags devel
