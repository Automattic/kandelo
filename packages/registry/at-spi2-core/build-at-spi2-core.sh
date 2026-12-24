#!/usr/bin/env bash
# Build at-spi2-core 2.44.1 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# GLib code casts callbacks to types with more arguments; see
# docs/sdk-workarounds.md#callback-casts.
PKG_CFLAGS="--kandelo-callback-casts"
# X11 support is for assistive technologies that watch the keyboard.
kandelo_upstream_meson -Dx11=no -Dintrospection=no -Ddocs=false
kandelo_upstream_ninja atspi/libatspi.a
# For a static library Meson publishes the compile flags of everything linked
# into it. This one names the log domain of an internal part, and would
# replace the domain of every program that uses the library.
sed -i.orig 's/ -DG_LOG_DOMAIN="dbind"//' "$PKG_BUILD/meson-private/atspi-2.pc"
kandelo_upstream_install_library --tags devel
