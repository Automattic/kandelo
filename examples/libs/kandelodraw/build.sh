#!/usr/bin/env bash
#
# Build libkandelodraw.a (CPU rasterizer + font engine) and install it into a
# wasm32 sysroot. kandelodraw is pure in-tree source with no upstream tarball
# and no CI-published binary, so it is NOT a `cargo xtask build-deps`
# package (the resolver only walks packages/registry/). Instead this
# standalone script is invoked directly by scripts/build-programs.sh, and
# can also be run by hand:
#
#     CC=/path/to/clang AR=/path/to/llvm-ar ./build.sh <sysroot>
#
# Scratch output (objects, the generated font header) goes to BUILD_DIR,
# default <this dir>/build (git-ignored). A package build passes its own
# resolver-owned work dir, so it writes nothing into the checkout.
#
# It installs:
#     <sysroot>/lib/libkandelodraw.a
#     <sysroot>/include/kandelodraw/{kandelodraw.h,kandelofont.h}
#
set -euo pipefail

SRC_ROOT="$(cd "$(dirname "$0")" && pwd)"
# stb_truetype.h and the Inconsolata .ttf are vendored once, in the
# repository-root third_party/ (see third_party/NOTICE.md), and shared
# with the SDL2 playground rather than copied here.
VENDOR="$(cd "$SRC_ROOT/../../../third_party" && pwd)"
SYSROOT="${1:?usage: build.sh <sysroot>}"
CC="${CC:-clang}"
AR="${AR:-llvm-ar}"

WORK="${BUILD_DIR:-$SRC_ROOT/build}"
mkdir -p "$WORK/gen"

# --- Embed the font: generate kandelo_font_ttf.h from the vendored ttf. The
# .h is git-ignored; the .ttf is the source of truth (see NOTICE.md). Only
# regenerate when the ttf is newer, so repeat builds are cheap.
TTF="$VENDOR/Inconsolata-Regular.ttf"
# Generated into the build dir, never next to the tracked sources.
TTF_H="$WORK/gen/kandelo_font_ttf.h"
if [ ! -f "$TTF_H" ] || [ "$TTF" -nt "$TTF_H" ]; then
    echo "  Regenerating kandelo_font_ttf.h from $(basename "$TTF")..."
    python3 - "$TTF" "$TTF_H" <<'PY'
import sys, pathlib
src = pathlib.Path(sys.argv[1]).read_bytes()
lines = [",".join(f"0x{b:02x}" for b in src[i:i+16]) for i in range(0, len(src), 16)]
pathlib.Path(sys.argv[2]).write_text(
    "/* Auto-generated from Inconsolata-Regular.ttf — see NOTICE.md. */\n"
    "#pragma once\n"
    "static const unsigned char kandelo_font_ttf[] = {\n"
    + ",\n".join(lines) + "\n};\n"
)
PY
fi

# Compile flags for a wasm32 static archive. No link flags — these .o files
# archive into libkandelodraw.a and get linked into the consumer executable by
# build-programs.sh. -matomics/-mbulk-memory keep them ABI-compatible with
# the threaded final link.
CFLAGS=(
    --target=wasm32-unknown-unknown
    --sysroot="$SYSROOT"
    -nostdlib
    -O2
    -matomics -mbulk-memory
    -fno-trapping-math
    -I"$SRC_ROOT/include"
    -I"$WORK/gen"
    -I"$VENDOR"
)

# stb_truetype implementation TU — exactly one place defines the impl.
cat > "$WORK/kandelo_stb_impl.c" <<'EOF'
#define STB_TRUETYPE_IMPLEMENTATION
#include "stb_truetype.h"
EOF

echo "  Compiling libkandelodraw (kandelodraw.c, kandelofont.c, stb_truetype)..."
"$CC" "${CFLAGS[@]}" -c "$WORK/kandelo_stb_impl.c"      -o "$WORK/kandelo_stb_impl.o"
"$CC" "${CFLAGS[@]}" -c "$SRC_ROOT/src/kandelodraw.c"   -o "$WORK/kandelodraw.o"
"$CC" "${CFLAGS[@]}" -c "$SRC_ROOT/src/kandelofont.c"   -o "$WORK/kandelofont.o"

mkdir -p "$SYSROOT/lib" "$SYSROOT/include/kandelodraw"
"$AR" rcs "$SYSROOT/lib/libkandelodraw.a" \
    "$WORK/kandelodraw.o" "$WORK/kandelofont.o" "$WORK/kandelo_stb_impl.o"
cp "$SRC_ROOT/include/kandelodraw/"*.h "$SYSROOT/include/kandelodraw/"

echo "  libkandelodraw installed: $SYSROOT/lib/libkandelodraw.a ($(wc -c < "$SYSROOT/lib/libkandelodraw.a") bytes)"
