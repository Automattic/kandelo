#!/usr/bin/env bash
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$HERE" wasm32
kandelo_package_select_source_root "$REPO_ROOT"
SOURCE_ROOT="$KANDELO_PACKAGE_SOURCE_ROOT"
SDL2_DEMO_DIR="$SOURCE_ROOT/programs/sdl2"
WORK_DIR="$KANDELO_PACKAGE_WORK_DIR"
OUT_BIN="$WORK_DIR/sdl2.wasm"

for f in main.c audio.c editor.c renderer.c sound_shader.c; do
    if [ ! -f "$SDL2_DEMO_DIR/$f" ] || [ -L "$SDL2_DEMO_DIR/$f" ]; then
        echo "ERROR: sdl2 source must be a regular file: $SDL2_DEMO_DIR/$f" >&2
        exit 1
    fi
done

# A resolver/Formula caller owns the declared work and output roots. Keep the
# reviewed checkout read-only and suppress the developer-only local mirror.
if [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ] && [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
    export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
fi

# The resolver builds the sdl2 library first (depends_on) and hands its
# staged prefix over; libgbm and libdrm are sysroot libraries
# scripts/build-musl.sh installs. libEGL and libGLESv2 are the kandelo-gl
# dependency's.
SDL2_PREFIX="${WASM_POSIX_DEP_SDL2_DIR:?WASM_POSIX_DEP_SDL2_DIR must name the staged sdl2 prefix (resolve sdl2-demo through cargo xtask build-deps)}"
# SDL opens libudev.so.1 at run time, and a side module takes its libc
# from the program that loads it, so this program exports every function
# the resolver's list names (docs/package-management.md, "Run-time side
# modules"). It links SDL without sdl2.pc, which carries the same flags.
# The list is checked here, in this shell: a failure inside the process
# substitution below would not stop the build, and mapfile would succeed
# with no flags.
RUNTIME_LIBRARY_IMPORTS="${WASM_POSIX_DEP_RUNTIME_LIBRARY_IMPORTS:?resolver did not list what the sdl2 run-time libraries import}"
if [ ! -r "$RUNTIME_LIBRARY_IMPORTS" ]; then
    echo "cannot read the run-time library import list $RUNTIME_LIBRARY_IMPORTS" >&2
    exit 1
fi
mapfile -t RUNTIME_EXPORT_FLAGS < <(awk '{ print "-Wl,-u," $0; print "-Wl,--export=" $0 }' \
    "$RUNTIME_LIBRARY_IMPORTS")

source "$REPO_ROOT/sdk/activate.sh"
# The private sysroot is this build's own copy of the SDK sysroot, with
# kandelo-gl's libEGL.a and libGLESv2.a in place of the old-stack ones
# (scripts/kandelo-gl-sysroot.sh, Rust GPU slice 6 ruling H1), so every
# GL and EGL symbol, the program's and libSDL2's, can only come from the
# Rust driver.
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/kandelo-gl-sysroot.sh"
kandelo_package_use_kandelo_gl sdl2-demo

if [ ! -f "$WASM_POSIX_SYSROOT/lib/libdrm.a" ] ||
   [ ! -f "$WASM_POSIX_SYSROOT/lib/libgbm.a" ]; then
    echo "ERROR: DRI sysroot libraries are missing." >&2
    echo "Run: scripts/dev-shell.sh bash scripts/build-musl.sh" >&2
    exit 1
fi

# renderer.c includes "third_party/inconsolata_ttf.h", generated from the
# checked-in .ttf. The checkout stays read-only, so the header lands in
# the work dir and -I"$WORK_DIR" resolves the quote-include.
echo "==> Generating inconsolata_ttf.h..."
mkdir -p "$WORK_DIR/third_party"
python3 - "$SOURCE_ROOT/third_party/Inconsolata-Regular.ttf" \
    "$WORK_DIR/third_party/inconsolata_ttf.h" <<'PY'
import sys, pathlib
src = pathlib.Path(sys.argv[1]).read_bytes()
dst = pathlib.Path(sys.argv[2])
PER_LINE = 16
lines = [
    ",".join(f"0x{b:02x}" for b in src[i:i + PER_LINE])
    for i in range(0, len(src), PER_LINE)
]
dst.write_text(
    "/* Auto-generated from Inconsolata-Regular.ttf by "
    "build-sdl2-demo.sh. */\n"
    "/* See third_party/NOTICE.md for license. */\n"
    "#pragma once\n"
    f"static const unsigned char inconsolata_ttf[] = {{\n"
    + ",\n".join(lines) + "\n};\n"
    f"static const unsigned int inconsolata_ttf_len = {len(src)};\n"
)
PY

PKG_CFLAGS="$(wasm32posix-pkg-config --cflags gbm libdrm egl glesv2)"
PKG_LIBS="$(wasm32posix-pkg-config --libs gbm libdrm egl glesv2)"
# libSDL2.a includes the Wayland video backend, which calls into
# libwayland-{client,egl,cursor} and libxkbcommon, and libwayland-client
# marshals through libffi. They are static archives
# from those packages, so link them here: `-Wl,--allow-undefined` would
# otherwise turn every wl_*/xkb_* call into an `env.*` import the host
# resolves to a throwing stub, and SDL tries the Wayland driver before KMSDRM.
SDL2_WAYLAND_LIBS="-L${WASM_POSIX_DEP_LIBWAYLAND_DIR:?resolver did not provide the direct libwayland dependency}/lib -L${WASM_POSIX_DEP_LIBXKBCOMMON_DIR:?resolver did not provide the direct libxkbcommon dependency}/lib -L${WASM_POSIX_DEP_LIBFFI_DIR:?resolver did not provide the direct libffi dependency}/lib -lwayland-client -lwayland-egl -lwayland-cursor -lxkbcommon -lffi"

echo "==> Building the SDL2 GLSL playground..."
wasm32posix-cc \
    -std=c11 \
    -O2 \
    -Wall \
    -Wextra \
    -Wno-unused-parameter \
    -D_DEFAULT_SOURCE \
    -I"$SDL2_PREFIX/include" \
    -I"$WORK_DIR" \
    -I"$SOURCE_ROOT/third_party" \
    $PKG_CFLAGS \
    "$SDL2_DEMO_DIR/main.c" \
    "$SDL2_DEMO_DIR/audio.c" \
    "$SDL2_DEMO_DIR/editor.c" \
    "$SDL2_DEMO_DIR/renderer.c" \
    "$SDL2_DEMO_DIR/sound_shader.c" \
    -L"$SDL2_PREFIX/lib" \
    -lSDL2 \
    "${RUNTIME_EXPORT_FLAGS[@]}" \
    $SDL2_WAYLAND_LIBS \
    $PKG_LIBS \
    -lm \
    -o "$OUT_BIN"

# The program reaches the GPU only through the Rust driver: one
# kandelo.kgpu.v2 import, no GL or EGL import, and no other module but
# registered program extensions (ruling H1).
python3 "$REPO_ROOT/scripts/check-kgpu-gl-imports.py" "$OUT_BIN"

cd "$REPO_ROOT"
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary sdl2-demo "$OUT_BIN" sdl2.wasm
