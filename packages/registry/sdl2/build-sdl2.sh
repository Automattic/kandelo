#!/usr/bin/env bash
# Build upstream SDL 2 for Kandelo with its OSS dsp audio
# backend, its KMSDRM and Wayland video backends, and its direct evdev
# input path. The Wayland backend (step 12) runs GL clients against
# wlcompositor through libwayland-client + the wl_egl_window shim
# (libwayland-egl.a) + libxkbcommon.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
source "$REPO_ROOT/sdk/activate.sh"
SDL_VERSION="$WASM_POSIX_DEP_VERSION"
WORK_DIR="$(kandelo_package_make_work_dir sdl2)"
trap 'rm -rf "$WORK_DIR"' EXIT

# shellcheck source=/dev/null

SOURCE_URL="$WASM_POSIX_DEP_SOURCE_URL"
SOURCE_SHA256="$WASM_POSIX_DEP_SOURCE_SHA256"
INSTALL_DIR="${WASM_POSIX_DEP_OUT_DIR:?WASM_POSIX_DEP_OUT_DIR must name the resolver staging directory}"
TARGET_ARCH="${WASM_POSIX_DEP_TARGET_ARCH:-wasm32}"

if [ "$TARGET_ARCH" != "wasm32" ]; then
    echo "ERROR: SDL2 currently supports only wasm32, got $TARGET_ARCH" >&2
    exit 1
fi

export WASM_POSIX_SYSROOT="${WASM_POSIX_SYSROOT:-$REPO_ROOT/sysroot}"
# Wayland backend deps (step 12b): libwayland provides
# libwayland-{client,cursor}.a + wayland-egl/cursor headers + the
# wayland-{client,egl,cursor,scanner}.pc files; libxkbcommon provides
# libxkbcommon.a + xkbcommon.pc. Their pkgconfig dirs feed SDL2's
# configure gate (see the CheckWayland short-circuit below).
LIBWAYLAND_PREFIX="${WASM_POSIX_DEP_LIBWAYLAND_DIR:?WASM_POSIX_DEP_LIBWAYLAND_DIR not set (must be invoked via cargo xtask build-deps resolve sdl2)}"
LIBXKBCOMMON_PREFIX="${WASM_POSIX_DEP_LIBXKBCOMMON_DIR:?WASM_POSIX_DEP_LIBXKBCOMMON_DIR not set (must be invoked via cargo xtask build-deps resolve sdl2)}"

# The KMSDRM backend links libdrm and libgbm. libdrm is a package the
# resolver stages for us; libgbm is a sysroot library scripts/
# build-dri-stubs.sh builds, so it is read from the sysroot directly.
LIBDRM_PREFIX="${WASM_POSIX_DEP_LIBDRM_DIR:?WASM_POSIX_DEP_LIBDRM_DIR must name the staged libdrm prefix (resolve sdl2 through cargo xtask build-deps)}"
# SDL finds its input devices through libudev (src/core/linux/SDL_udev.c):
# it enumerates the kernel's /sys/class/input devices and watches the
# uevent netlink socket for hotplug. SDL has no static udev binding: it
# compiles against libudev.h and opens libudev.so.1 at run time with
# SDL_LoadObject. libudev-zero provides both, the header here and the side
# module an image installs as /usr/lib/libudev.so.1 (sdl2's
# runtime_libraries). Without udev, SDL's evdev input reads only the
# devices SDL_EVDEV_DEVICES lists, and a program whose launcher sets none
# (ffplay) gets no keys.
LIBUDEV_PREFIX="${WASM_POSIX_DEP_LIBUDEV_ZERO_DIR:?WASM_POSIX_DEP_LIBUDEV_ZERO_DIR must name the staged libudev-zero prefix (resolve sdl2 through cargo xtask build-deps)}"
# libudev.so takes its libc from the program that loads it, so every SDL
# program must export the functions it imports. The resolver hands the
# derived list of the libraries in runtime_libraries; sdl2.pc turns it into
# link flags below.
RUNTIME_LIBRARY_IMPORTS="${WASM_POSIX_DEP_RUNTIME_LIBRARY_IMPORTS:?WASM_POSIX_DEP_RUNTIME_LIBRARY_IMPORTS must list what libudev.so imports (resolve sdl2 through cargo xtask build-deps)}"

CC=wasm32posix-cc
CXX=wasm32posix-c++
AR=wasm32posix-ar
RANLIB=wasm32posix-ranlib
NM=wasm32posix-nm
STRIP=wasm32posix-strip
for tool in "$CC" "$CXX" "$AR" "$RANLIB" "$NM" "$STRIP" \
    make patch curl shasum; do
    command -v "$tool" >/dev/null || {
        echo "ERROR: required build tool not found: $tool" >&2
        exit 1
    }
done

TARBALL="$WORK_DIR/SDL2.tar.gz"
SRC_DIR="$WORK_DIR/source"
BUILD_DIR="$WORK_DIR/build"
REPRO_FLAGS="-ffile-prefix-map=$WORK_DIR=/usr/src/sdl2 -fdebug-prefix-map=$WORK_DIR=/usr/src/sdl2 -fmacro-prefix-map=$WORK_DIR=/usr/src/sdl2"

kandelo_package_stage_primary_source sdl2 "$SRC_DIR" "$WORK_DIR"

mkdir -p "$BUILD_DIR"

echo "==> Applying the Kandelo platform-classification patch..."
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0001-recognize-kandelo-as-unix.patch"
# The KMSDRM backend has no GetDisplayDPI; without it a fullscreen client that
# scales its UI by DPI (ScummVM) stays at 1x on a HiDPI display. Upstreamable.
echo "==> Applying the KMSDRM display-DPI patch..."
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0002-kmsdrm-display-dpi-from-connector.patch"

# A direct evdev display without Linux VT keymaps still needs SDL_TEXTINPUT.
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0003-evdev-text-without-console.patch"

echo "==> Preserving evdev input chronology across devices..."
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0004-order-evdev-devices-by-timestamp.patch"

patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0005-resynchronize-mouse-after-evdev-overflow.patch"
# Cursor hotspots belong to SDL pointer semantics; DRM x/y are image origins.
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0006-kmsdrm-cursor-hotspots.patch"
# Device maxima must land on the last pixel, preserving mouse focus.
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0007-scale-inclusive-absolute-axes.patch"
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0008-prepare-kms-drawable-before-rendering.patch"
# The selected preferred mode is not the saved state of a disabled display.
# Keep genuine restore errors loud; this generic correction is D-60.
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0009-kmsdrm-restore-disabled-crtc.patch"
# SDL's dynamic API looks for a replacement SDL shared library, which
# Kandelo does not build; its dlopen call linked the dynamic loader into
# every SDL program (patch header).
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0010-kandelo-disable-dynamic-api.patch"
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0011-match-test-timeout-timer-callback.patch"
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0012-keep-direct-kms-absolute-pointer-focused.patch"
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0013-interrupt-oss-playback-at-shutdown.patch"
# Upstream's fix for Wayland_DestroyWindow on a window with no data, which a
# failed GL renderer start reaches (patch header).
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0014-wayland-destroy-window-without-window-data.patch"
# libudev's unref functions return their object; SDL2 calls them through
# void-returning pointers, which a Wasm indirect call refuses (patch header).
patch -d "$SRC_DIR" -p1 < "$SCRIPT_DIR/patches/0015-udev-unref-return-types.patch"

# --- Wayland pkg-config wiring (step 12b) ------------------------------
# SDL2's configure gates the Wayland backend on a hard pkg-config probe
# (configure.ac CheckWayland ~L1742):
#   $PKG_CONFIG --exists 'wayland-client >= 1.18' wayland-scanner \
#               wayland-egl wayland-cursor egl 'xkbcommon >= 0.5.0'
# The wayland-* .pc files ship in libwayland's prefix, xkbcommon.pc in
# libxkbcommon's. egl.pc has no owning resolver package (our libEGL is the
# sysroot's Rust GL driver from scripts/build-musl.sh), so we synthesize a
# minimal one here purely to satisfy the --exists gate — SDL compiles
# against its own bundled khronos EGL headers (src/video/khronos), and
# the wayland backend links libEGL.a explicitly at client-link time
# (step 12c), so egl.pc's Libs/Cflags are never consumed. PKG_CONFIG
# points at the cross wrapper, which reads PKG_CONFIG_PATH (kandelo
# cache + this build dir pass its host-path filter).
export PKG_CONFIG=wasm32posix-pkg-config
PC_LOCAL="$BUILD_DIR/pkgconfig"
mkdir -p "$PC_LOCAL"
cat > "$PC_LOCAL/egl.pc" <<EOF
Name: egl
Description: EGL (kandelo libEGL stub; headers via SDL khronos, lib linked at client-link)
Version: 1.5
Libs: -lEGL
Cflags:
EOF
export PKG_CONFIG_PATH="$LIBWAYLAND_PREFIX/lib/pkgconfig:$LIBXKBCOMMON_PREFIX/lib/pkgconfig:$PC_LOCAL"

# Sanity: fail loudly if the gate probe won't pass, rather than letting
# configure silently report "Wayland support: no".
if ! "$PKG_CONFIG" --exists 'wayland-client >= 1.18' wayland-scanner \
        wayland-egl wayland-cursor egl 'xkbcommon >= 0.5.0'; then
    echo "ERROR: wayland pkg-config gate failed. PKG_CONFIG_PATH=$PKG_CONFIG_PATH" >&2
    "$PKG_CONFIG" --exists --print-errors 'wayland-client >= 1.18' \
        wayland-scanner wayland-egl wayland-cursor egl 'xkbcommon >= 0.5.0' >&2 || true
    exit 1
fi

echo "==> Configuring SDL2 with the OSS, KMSDRM, Wayland and evdev backends..."
# Kandelo exposes neither the non-POSIX sysctl header nor its matching API.
# Pin the cross-compile probe so SDL uses its portable sysconf path.
# Executable links intentionally permit unresolved host imports, so link-only
# Autoconf probes cannot prove optional functions. Pin only helpers absent from
# the Kandelo musl headers/library; SDL provides portable fallbacks for them.
#
# libdrm and gbm ship no .pc files in the Kandelo sysroot. SDL consults
# pkg-config only to populate CFLAGS/LIBS, so presetting the four
# variables short-circuits the lookup (acinclude/pkg.m4, _PKG_CONFIG's
# first branch).
#
# --enable-render: ffplay (and any SDL program using SDL_CreateRenderer)
# draws every frame through SDL's render API. It was disabled only because
# this package began audio-only and its first video consumer draws with
# GLES2 directly. On Kandelo the GLES2 renderer presents through the
# browser's WebGL; KMSDRM has no window framebuffer, so SDL's software
# renderer cannot present without GL (the Node host has none).
#
# SDL_VIDEO_STATIC_ANGLE forces src/video/SDL_egl.c's LOAD_FUNC macro
# down its static-link branch, so `_this->egl_data->eglFoo` binds to the
# libEGL.a symbol instead of going through SDL_LoadFunction: there is no
# libEGL.so for the loader to open. The ANGLE in the name means "EGL
# symbols are linked in, not dlopened" — the same path the Vita and WinRT
# builds take.
#
# SDL_LoadObject itself is real (--enable-loadso, backed by dlopen):
# programs such as ScummVM load their own plugins through it. The SDK
# links its dynamic loader into any program that calls dlopen, with or
# without -ldl. The dynamic API is off (patch 0010). SDL's udev support
# (--enable-libudev) opens libudev.so.1 through SDL_LoadObject, so every
# SDL video program links the loader: the measured cost is in the README.
#
# --disable-video-vulkan: Kandelo has no Vulkan driver or loader. With
# Vulkan on, the KMSDRM and Wayland backends each carry a
# SDL_Vulkan_LoadLibrary that opens libvulkan through SDL_LoadObject, which
# linked the dynamic loader into every SDL video program.
# SDL_Vulkan_LoadLibrary now reports that Vulkan is not configured.
#
# --enable-joystick: programs ask SDL_Init for SDL_INIT_GAMECONTROLLER (or
# SDL_INIT_JOYSTICK) as a matter of course, raylib among them, and SDL
# fails the whole SDL_Init when the subsystem is compiled out ("SDL not
# built with joystick support"). Kandelo has no joystick devices, so
# configure selects SDL's dummy joystick driver (the joystick backends
# are chosen per ARCH, and patch 0001's ARCH=kandelo has none) and the
# virtual-joystick API: SDL_NumJoysticks reports the truth, zero. Haptic,
# sensors and HIDAPI stay off: no device would serve them.
(
    cd "$BUILD_DIR"
    LIBDRM_CFLAGS="-I$LIBDRM_PREFIX/include -I$LIBDRM_PREFIX/include/libdrm -I$LIBDRM_PREFIX/include/drm" \
    LIBDRM_LIBS="-L$LIBDRM_PREFIX/lib -ldrm" \
    LIBGBM_CFLAGS="-I$WASM_POSIX_SYSROOT/include" \
    LIBGBM_LIBS="-L$WASM_POSIX_SYSROOT/lib -lgbm" \
    "$SRC_DIR/configure" \
        --host="$(wasm32posix-configure --print-host)" \
        --prefix="$INSTALL_DIR" \
        --enable-static \
        --disable-shared \
        --enable-audio \
        --enable-oss \
        --disable-alsa \
        --disable-pulseaudio \
        --disable-pipewire \
        --disable-jack \
        --disable-sndio \
        --disable-arts \
        --disable-esd \
        --disable-nas \
        --disable-fusionsound \
        --disable-libsamplerate \
        --disable-diskaudio \
        --disable-dummyaudio \
        --enable-video \
        --enable-video-kmsdrm \
        --disable-kmsdrm-shared \
        --disable-video-x11 \
        --enable-video-wayland \
        --disable-wayland-shared \
        --disable-libdecor \
        --disable-video-vivante \
        --disable-video-cocoa \
        --disable-video-directfb \
        --disable-video-offscreen \
        --disable-video-dummy \
        --disable-video-opengl \
        --enable-video-opengl-es2 \
        --disable-video-vulkan \
        --enable-events \
        --enable-input-events \
        --enable-render \
        --enable-joystick \
        --disable-haptic \
        --disable-hidapi \
        --disable-sensor \
        --disable-power \
        --enable-loadso \
        --enable-libudev \
        --disable-dbus \
        --disable-ime \
        --disable-ibus \
        --disable-fcitx \
        --disable-assembly \
        CC="$CC" CXX="$CXX" AR="$AR" RANLIB="$RANLIB" \
        NM="$NM" STRIP="$STRIP" \
        CFLAGS="-O2 $REPRO_FLAGS -DSDL_VIDEO_STATIC_ANGLE=1 -DSDL_DSP_INTERRUPTIBLE_PLAYBACK=1" \
        CPPFLAGS="-I$LIBDRM_PREFIX/include -I$LIBDRM_PREFIX/include/libdrm -I$LIBDRM_PREFIX/include/drm -I$LIBUDEV_PREFIX/include" \
        LDFLAGS="-L$LIBDRM_PREFIX/lib -L$WASM_POSIX_SYSROOT/lib" \
        ac_cv_func_sysctlbyname=no \
        ac_cv_func_elf_aux_info=no \
        ac_cv_func_pthread_set_name_np=no \
        ac_cv_func__wcsdup=no \
        ac_cv_func__wcsicmp=no \
        ac_cv_func__wcsnicmp=no \
        ac_cv_func__strrev=no \
        ac_cv_func__strupr=no \
        ac_cv_func__strlwr=no \
        ac_cv_func_itoa=no \
        ac_cv_func__ltoa=no \
        ac_cv_func__uitoa=no \
        ac_cv_func__ultoa=no \
        ac_cv_func__i64toa=no \
        ac_cv_func__ui64toa=no \
        ac_cv_func__stricmp=no \
        ac_cv_func__strnicmp=no

    make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)"
    make install
)

# The resolver atomically moves this staging tree, so generated metadata must
# locate the package relative to itself instead of retaining the temp prefix.
sed -i.bak 's|^prefix=.*|prefix=${pcfiledir}/../..|' \
    "$INSTALL_DIR/lib/pkgconfig/sdl2.pc"
rm -f "$INSTALL_DIR/lib/pkgconfig/sdl2.pc.bak"

# Rewrite `Libs:` so the metadata is both relocatable and complete.
#
# Relocatable: configure copies LIBDRM_LIBS / LIBGBM_LIBS through verbatim,
# so the generated line carries absolute `-L` paths into this build machine's
# resolver cache and *its own worktree's* sysroot. This .pc is a cached
# package output shared by every worktree on the machine, so a consumer would
# link whatever libgbm.a some other checkout happens to hold — the same
# stale-sysroot failure that shipped a broken sdl2.wasm. Drop the absolute
# search paths and let the SDK's `--sysroot` resolve `-ldrm`/`-lgbm` from the
# consumer's own sysroot, where scripts/build-dri-stubs.sh installs them.
# (Dropping them also makes this output byte-identical across machines.)
#
# Complete: CFLAGS below define SDL_VIDEO_STATIC_ANGLE=1, which makes
# src/video/SDL_egl.c bind `eglFoo` as a direct symbol reference instead of
# an SDL_LoadFunction lookup. libSDL2.a therefore has hard undefined
# references to EGL and GLES2, and consumers that link through this file must
# be told so. Without it their links fail on the undefined EGL/GLES2
# symbols (before ABI 47, `--allow-undefined` turned each into an `env.*`
# import that trapped the first time a window was created). The same
# holds for libffi: configure's Libs names the static Wayland archives, but
# libwayland-client marshals every request through ffi_call, and nothing
# else would tell a consumer to link it.
#
# Exported for libudev: SDL opens libudev.so.1 at run time, and a side
# module's libc imports resolve only against the loading program's exports.
# A static program links only the libc members it calls, so each function
# libudev.so imports gets -Wl,-u (link it) and -Wl,--export (export it).
# Without them dlopen fails ("unresolved side module binding: <name>"), and
# SDL starts no evdev input at all: no keys, no mouse.
sdl2_pc="$INSTALL_DIR/lib/pkgconfig/sdl2.pc"
RUNTIME_EXPORT_FLAGS="$(sed 's/.*/-Wl,-u,& -Wl,--export=&/' "$RUNTIME_LIBRARY_IMPORTS" | paste -sd ' ' -)"
if [ -z "$RUNTIME_EXPORT_FLAGS" ]; then
    echo "ERROR: $RUNTIME_LIBRARY_IMPORTS lists no symbol; libudev.so imports libc" >&2
    exit 1
fi
awk -v exports="$RUNTIME_EXPORT_FLAGS" '
    /^Libs:/ {
        line = "Libs:"
        has_egl = 0
        has_gles = 0
        has_ffi = 0
        for (i = 2; i <= NF; i++) {
            if ($i ~ /^-L\//) continue
            if ($i == "-lEGL")    has_egl = 1
            if ($i == "-lGLESv2") has_gles = 1
            if ($i == "-lffi")    has_ffi = 1
            line = line " " $i
        }
        if (!has_ffi)  line = line " -lffi"
        if (!has_egl)  line = line " -lEGL"
        if (!has_gles) line = line " -lGLESv2"
        line = line " " exports
        print line
        next
    }
    { print }
' "$sdl2_pc" > "$sdl2_pc.next"
mv "$sdl2_pc.next" "$sdl2_pc"
if grep -q -- '-L/' "$sdl2_pc"; then
    echo "ERROR: sdl2.pc still names an absolute library search path" >&2
    grep -- '-L/' "$sdl2_pc" >&2
    exit 1
fi
for flag in -lSDL2 -ldrm -lgbm -lwayland-client -lxkbcommon -lffi -lEGL -lGLESv2; do
    grep -q -- "$flag" "$sdl2_pc" || {
        echo "ERROR: sdl2.pc does not declare $flag" >&2
        exit 1
    }
done
while IFS= read -r symbol; do
    grep -q -- " -Wl,--export=$symbol\( \|\$\)" "$sdl2_pc" || {
        echo "ERROR: sdl2.pc does not export $symbol, which libudev.so imports" >&2
        exit 1
    }
done < "$RUNTIME_LIBRARY_IMPORTS"
rm -rf "$INSTALL_DIR/bin" "$INSTALL_DIR/share" "$INSTALL_DIR/lib/cmake"
rm -f "$INSTALL_DIR/lib/"*.la

test -f "$INSTALL_DIR/lib/libSDL2.a"
test -f "$INSTALL_DIR/include/SDL2/SDL.h"
test -f "$INSTALL_DIR/lib/pkgconfig/sdl2.pc"

# Autoconf silently drops a backend whose probe fails, which would leave a
# library that links but cannot open a window. Fail the build instead.
for feature in SDL_VIDEO_DRIVER_KMSDRM SDL_VIDEO_DRIVER_WAYLAND \
    SDL_VIDEO_OPENGL_ES2 SDL_VIDEO_OPENGL_EGL SDL_INPUT_LINUXEV \
    SDL_AUDIO_DRIVER_OSS SDL_VIDEO_RENDER_OGL_ES2 HAVE_LIBUDEV_H; do
    grep -q "^#define $feature 1" "$INSTALL_DIR/include/SDL2/SDL_config.h" || {
        echo "ERROR: configure did not enable $feature" >&2
        exit 1
    }
done
# The render subsystem (SDL_CreateRenderer and friends) must be compiled in:
# ffplay and other SDL programs draw every frame through it.
if grep -q "^#define SDL_RENDER_DISABLED 1" "$INSTALL_DIR/include/SDL2/SDL_config.h"; then
    echo "ERROR: SDL's render subsystem is disabled" >&2
    exit 1
fi
echo "==> SDL2 static package complete (KMSDRM + Wayland video, udev + evdev input, OSS audio)"
