#!/usr/bin/env bash
# Build Simon Tatham's Portable Puzzle Collection for Kandelo through the
# package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
patch --fuzz=0 -p1 -d "$PKG_SRC" < "$SCRIPT_DIR/patches/0001-one-program-for-all-puzzles.patch"

# GTK's libraries reach each other only through pkg-config's static lists.
# The prefix is the one Debian uses: names like "net" and "map" are too
# general for /usr/bin.
cmake -S "$PKG_SRC" -B "$PKG_BUILD" \
    -DCMAKE_SYSTEM_NAME=Kandelo -DCMAKE_MODULE_PATH="$REPO_ROOT/sdk/cmake" \
    -DCMAKE_SYSTEM_PROCESSOR=wasm32 \
    -DCMAKE_C_COMPILER=wasm32posix-cc \
    -DCMAKE_AR="$(command -v wasm32posix-ar)" \
    -DCMAKE_RANLIB="$(command -v wasm32posix-ranlib)" \
    -DCMAKE_C_FLAGS="-O2 --kandelo-callback-casts $($PKG_CONFIG --cflags gtk+-3.0)" \
    -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr \
    -DPKG_CONFIG_EXECUTABLE="$(command -v "${PKG_CONFIG%% *}")" \
    -DGTK_LIBRARIES="$($PKG_CONFIG --libs gtk+-3.0)" \
    -DPUZZLES_GTK_VERSION=3 -DNAME_PREFIX=sgt- -DCOMBINED=ON
kandelo_upstream_make
source "$REPO_ROOT/scripts/upstream-program.sh"
kandelo_upstream_stage
# CMake adds the suffix of Kandelo's programs; an installed command has none.
mv "$PKG_STAGE/usr/bin/sgt-puzzles.wasm" "$PKG_STAGE/usr/bin/sgt-puzzles"

# The menu's icons. Upstream makes PNG files by running the games when it
# does not cross compile; its release has the same pictures as XPM images
# inside C files. This takes the 48-pixel one out of each.
ICONS="$PKG_STAGE/usr/share/pixmaps"
mkdir -p "$ICONS"
for file in "$PKG_SRC"/icons/*-icon.c; do
    icon="$ICONS/sgt-$(basename "$file" -icon.c).xpm"
    awk '/^static const char/ { text = $0; next }
         text != "" { text = text "\n" $0 }
         /^"48 48 / { wanted = 1 }
         /^};/ { if (wanted) { print "/* XPM */\n" text; exit } text = "" }' \
        "$file" > "$icon"
    [ -s "$icon" ] || { echo "ERROR: $file has no 48-pixel icon" >&2; exit 1; }
done
kandelo_upstream_programs sgt-puzzles
kandelo_upstream_data sgt-puzzles-data.zip
