#!/usr/bin/env bash
# Build dejavu-fonts 2.37 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
source "$REPO_ROOT/scripts/upstream-program.sh"
FONTS="$PKG_STAGE/usr/share/fonts/truetype/dejavu"
mkdir -p "$FONTS" "$PKG_STAGE/etc/fonts/conf.d" "$PKG_STAGE/usr/share/licenses/dejavu-fonts"
cp "$PKG_SRC"/ttf/DejaVuSans{,-Bold,Mono,Mono-Bold}.ttf "$FONTS/"
cp "$PKG_SRC"/fontconfig/57-dejavu-sans{,-mono}.conf "$PKG_STAGE/etc/fonts/conf.d/"
cp "$PKG_SRC/LICENSE" "$PKG_STAGE/usr/share/licenses/dejavu-fonts/"
kandelo_upstream_data dejavu-fonts.zip
