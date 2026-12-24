#!/usr/bin/env bash
# Build startup-notification 0.12 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# WHY preset: the probe runs realloc(NULL, n), and a cross build cannot. ISO C
# requires it to work, and musl's does.
# Its X probe links -lX11 alone, and a static libX11 needs libxcb too.
PKG_LIBS="$($PKG_CONFIG --libs-only-l x11)"
kandelo_upstream_configure lf_cv_sane_realloc=yes
kandelo_upstream_make
# Upstream's .pc file does not say what the library itself links, which only a
# static link needs.
echo "Requires.private: x11 x11-xcb xcb-aux" >> "$PKG_BUILD/libstartup-notification-1.0.pc"
kandelo_upstream_install_library
