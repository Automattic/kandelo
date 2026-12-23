#!/usr/bin/env bash
# Build xinit 1.4.4 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
patch --fuzz=0 -p1 -d "$PKG_SRC" \
    < "$SCRIPT_DIR/patches/0001-startx-run-cookie-pipeline.patch"
# WHY MCOOKIE: configure looks on the build machine for a command that makes
# the session's access cookie. This is its choice for systems with neither
# mcookie(1) nor openssl(1), in the option names POSIX has.
# WHY RAWCPP: xinit's scripts are C preprocessor templates.
kandelo_upstream_configure \
    --with-xserver=/usr/bin/Xorg \
    --with-xterm=x-terminal-emulator \
    MCOOKIE="/usr/bin/od -A n -t x1 -N 16 /dev/urandom | /usr/bin/tr -d ' '" \
    RAWCPP="${CC_FOR_BUILD%/*}/cpp" \
    --without-launchd
kandelo_upstream_make
source "$REPO_ROOT/scripts/install-local-binary.sh"
cp "$PKG_BUILD/xinit" "$PKG_BUILD/xinit.wasm"
install_local_binary xinit "$PKG_BUILD/xinit.wasm" xinit.wasm
install_local_runtime_file xinit "$PKG_BUILD/startx" startx
