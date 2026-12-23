#!/usr/bin/env bash
# Build lxde-icon-theme 0.5.2 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# Upstream's install rule copies the icons from the build directory.
PKG_BUILD="$PKG_SRC"
# The release is a source archive without generated files.
(cd "$PKG_SRC" && ./autogen.sh)
kandelo_upstream_configure
kandelo_upstream_make
source "$REPO_ROOT/scripts/upstream-program.sh"
kandelo_upstream_stage

# Without the index, every GTK program reads all of the theme's directories
# when it starts, which took most of the time to its first window. Other
# systems run this when a theme is installed; a lazy archive carries it.
source "$REPO_ROOT/scripts/guest-build.sh"
THEME="$KANDELO_PACKAGE_WORK_DIR/theme"
cp -R "$PKG_STAGE/usr/share/icons/nuoveXT2" "$THEME"
mkdir -p "$KANDELO_PACKAGE_WORK_DIR/tool"
install -m 0755 "${WASM_POSIX_DEP_GTK_UPDATE_ICON_CACHE_DIR:?}/gtk-update-icon-cache.wasm" \
    "$KANDELO_PACKAGE_WORK_DIR/tool/gtk-update-icon-cache"
kandelo_guest_build --workspace "$THEME" --input "/tool=$KANDELO_PACKAGE_WORK_DIR/tool" \
    -- /tool/gtk-update-icon-cache --force /build
install -m 0644 "$THEME/icon-theme.cache" "$PKG_STAGE/usr/share/icons/nuoveXT2/icon-theme.cache"

kandelo_upstream_data lxde-icon-theme.zip
