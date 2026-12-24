#!/usr/bin/env bash
# Build GLib 2.84.4's gio-launch-desktop for Kandelo through the package
# resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# Upstream's build compiles this one file into the program, and links nothing
# to it. The `glib` recipe explains why GLib's Meson build is not used.
wasm32posix-cc -O2 "$PKG_SRC/gio/gio-launch-desktop.c" -o "$PKG_BUILD/gio-launch-desktop.wasm"
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary gio-launch-desktop "$PKG_BUILD/gio-launch-desktop.wasm" gio-launch-desktop.wasm
