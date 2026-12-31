#!/usr/bin/env bash
#
# Build libwayland (libwayland-client.a + libwayland-server.a) for
# wasm32-posix-kernel, pinned to wayland 1.26.0.
#
# We bypass upstream's meson build: it runs host-side feature probes that
# misreport against the wasm sysroot (e.g. it would detect macOS-only
# struct xucred / BSD ucred). Instead we mirror alsa-lib's approach —
# compile the handful of core TUs directly with a hand-curated config.h
# (src/config.h) and the generated protocol glue.
#
# The version MUST stay coherent with the host wayland-scanner (flake.nix,
# 1.26.0) so the wire opcodes/interfaces match. See
# docs/plans/2026-07-08-dri-wayland-compositor-plan.md §3.
#
# libwayland's only libffi use is wl_closure_invoke; on wasm32 every
# Wayland argument is one i32 word, so we link the PR1 Wayland-scoped ffi
# shim (its include/ffi.h resolves the <ffi.h> the sources #include).
#
# Honors the dep-resolver build-script contract (docs/package-management.md).
# When invoked via `cargo xtask build-deps resolve libwayland`, the resolver
# builds the deps first and sets:
#
#     WASM_POSIX_DEP_OUT_DIR                     # install prefix (lib/ + include/)
#     WASM_POSIX_DEP_VERSION                     # upstream version (1.26.0)
#     WASM_POSIX_DEP_SOURCE_URL                  # tarball URL
#     WASM_POSIX_DEP_SOURCE_SHA256               # expected sha256
#     WASM_POSIX_DEP_LIBFFI_DIR                  # libffi shim prefix (ffi.h)
#     WASM_POSIX_DEP_WAYLAND_PROTOCOLS_DIR   # wayland-protocols prefix (linux-dmabuf XML)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
# Source, build scratch and patched copies live in the resolver-owned work
# root (or a direct run's private one), never under the reviewed checkout.
# shellcheck source=/dev/null
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
WORK_DIR="$KANDELO_PACKAGE_WORK_DIR"
SRC_DIR="$WORK_DIR/wayland-src"
VERIFIED_SOURCE_DIR="${WASM_POSIX_DEP_SOURCE_DIR:-}"
SOURCE_MARKER="$WORK_DIR/.kandelo-libwayland-source"

WL_VERSION="$WASM_POSIX_DEP_VERSION"
INSTALL_DIR="${WASM_POSIX_DEP_OUT_DIR:-$SCRIPT_DIR/libwayland-install}"
SOURCE_URL="$WASM_POSIX_DEP_SOURCE_URL"
SOURCE_SHA256="$WASM_POSIX_DEP_SOURCE_SHA256"

# --- Toolchain + deps ---------------------------------------------------
for tool in wasm32posix-cc wasm32posix-ar wayland-scanner; do
    if ! command -v "$tool" &>/dev/null; then
        echo "ERROR: $tool not found. Enter scripts/dev-shell.sh (provides the" >&2
        echo "       wasm toolchain + wayland-scanner from flake.nix)." >&2
        exit 1
    fi
done

LIBFFI_PREFIX="${WASM_POSIX_DEP_LIBFFI_DIR:?WASM_POSIX_DEP_LIBFFI_DIR not set (invoke via cargo xtask build-deps resolve libwayland)}"
PROTO_SRC="${WASM_POSIX_DEP_WAYLAND_PROTOCOLS_DIR:?WASM_POSIX_DEP_WAYLAND_PROTOCOLS_DIR not set (invoke via cargo xtask build-deps resolve libwayland)}"
LIBDRM_PREFIX="${WASM_POSIX_DEP_LIBDRM_DIR:?resolver did not provide the direct libdrm dependency}"
test -f "$LIBDRM_PREFIX/include/drm/drm_fourcc.h"

if [ ! -f "$LIBFFI_PREFIX/include/ffi.h" ]; then
    echo "ERROR: libffi shim header not found at $LIBFFI_PREFIX/include/ffi.h" >&2
    exit 1
fi

# --- Stage verified source ---------------------------------------------
# The resolver hands over an already-verified archive (source-only policy);
# a direct run downloads and checks the pinned sha256. A source tree staged
# for a different version, URL or hash is discarded rather than reused, so
# a version bump can never build from the previous release's tree.
expected_source_marker="$(printf '%s\n%s\n%s' "$WL_VERSION" "$SOURCE_URL" "$SOURCE_SHA256")"
if [ -d "$SRC_DIR" ] && [ "$(cat "$SOURCE_MARKER" 2>/dev/null || true)" != "$expected_source_marker" ]; then
    rm -rf "$SRC_DIR"
fi
if [ ! -d "$SRC_DIR" ]; then
    echo "==> Staging verified libwayland $WL_VERSION source..."
    kandelo_package_stage_verified_source libwayland "$SRC_DIR" "$VERIFIED_SOURCE_DIR" \
        "$SOURCE_URL" "$SOURCE_SHA256" "$WORK_DIR"
    printf '%s\n' "$expected_source_marker" > "$SOURCE_MARKER"
fi

# Fresh build + install each run — stale objects would shadow config/glue
# changes and the cache key varies per build.
BUILD_DIR="$WORK_DIR/wayland-build"
rm -rf "$BUILD_DIR"
# Empty the output prefix rather than replacing it: the resolver owns
# WASM_POSIX_DEP_OUT_DIR and records its inode identity, so an rm -rf +
# mkdir of the directory ITSELF makes the publish step reject the build
# ("build stage changed identity and was preserved").
mkdir -p "$INSTALL_DIR"
find "$INSTALL_DIR" -mindepth 1 -delete
mkdir -p "$BUILD_DIR" "$INSTALL_DIR/lib" "$INSTALL_DIR/include"

WLSRC="$SRC_DIR/src"
python3 "$REPO_ROOT/libc/glue/check-wayland-client-layout.py" "$WLSRC"
WAYLAND_XML="$SRC_DIR/protocol/wayland.xml"

# --- Generate config.h + wayland-version.h ------------------------------
# config.h lives at the source root (wayland-os.c does #include "../config.h").
cp "$SCRIPT_DIR/src/config.h" "$SRC_DIR/config.h"

VMAJOR="${WL_VERSION%%.*}"
VREST="${WL_VERSION#*.}"
VMINOR="${VREST%%.*}"
VMICRO="${VREST#*.}"
sed -e "s/@WAYLAND_VERSION_MAJOR@/$VMAJOR/g" \
    -e "s/@WAYLAND_VERSION_MINOR@/$VMINOR/g" \
    -e "s/@WAYLAND_VERSION_MICRO@/$VMICRO/g" \
    -e "s/@WAYLAND_VERSION@/$WL_VERSION/g" \
    "$WLSRC/wayland-version.h.in" > "$WLSRC/wayland-version.h"

# --- Generate protocol glue from the core wayland.xml -------------------
# `public-code` (upstream's choice for the shipped libs) exports the
# wl_*_interface symbols so consumers linking the archive resolve them.
echo "==> Generating protocol glue with $(wayland-scanner --version 2>&1 | head -1)..."
wayland-scanner public-code   "$WAYLAND_XML" "$WLSRC/wayland-protocol.c"
wayland-scanner client-header "$WAYLAND_XML" "$WLSRC/wayland-client-protocol.h"
wayland-scanner client-header -c "$WAYLAND_XML" "$WLSRC/wayland-client-protocol-core.h"
wayland-scanner server-header "$WAYLAND_XML" "$WLSRC/wayland-server-protocol.h"
wayland-scanner server-header -c "$WAYLAND_XML" "$WLSRC/wayland-server-protocol-core.h"

# --- Compile ------------------------------------------------------------
CFLAGS=(
    -O2 -fPIC -fvisibility=hidden -std=gnu11
    -DHAVE_CONFIG_H
    # (sources #define _GNU_SOURCE themselves; don't redefine on the cmdline)
    "-I$SRC_DIR"          # config.h at source root
    "-I$WLSRC"            # sources + generated headers
    "-I$LIBFFI_PREFIX/include"  # ffi.h shim
    -Wno-unused-parameter
    -Wno-unused-function
    -Wno-unused-variable
)

compile() {
    local tu="$1"
    local obj="$BUILD_DIR/$(basename "$tu" .c).o"
    # Progress to stderr so command substitution captures only the obj path.
    echo "    $(basename "$tu")" >&2
    wasm32posix-cc -c "${CFLAGS[@]}" "$WLSRC/$tu" -o "$obj"
    echo "$obj"
}

echo "==> Compiling shared TUs (util + private + generated protocol)..."
# WHY: keep upstream wl_abort/setters canonical while only owned cold teardown
# defers ordinary logs until native locks/progress have sealed. The adapter is
# platform lifetime behavior; upstream utility source remains unchanged.
UTIL_WRAPPER="$BUILD_DIR/wayland-util-owned.c"
cat > "$UTIL_WRAPPER" <<EOF
#define wl_log _kandelo_upstream_wl_log
#include "$WLSRC/wayland-util.c"
#include "$REPO_ROOT/libc/glue/wayland-owned-log.inc"
EOF
UTIL_OBJ="$BUILD_DIR/wayland-util.o"
wasm32posix-cc -c "${CFLAGS[@]}" -I"$REPO_ROOT/libc/glue" "$UTIL_WRAPPER" -o "$UTIL_OBJ"
# The shared TU retains original server callbacks when no client context is
# active; only actual client user-return sites use the owning continuation.
CONNECTION_WRAPPER="$BUILD_DIR/wayland-connection-owned.c"
cat > "$CONNECTION_WRAPPER" <<EOF
#include "$REPO_ROOT/libc/glue/wayland-connection-callback-prelude.inc"
#include "$WLSRC/connection.c"
EOF
CONN_OBJ="$BUILD_DIR/connection.o"
wasm32posix-cc -c "${CFLAGS[@]}" -I"$REPO_ROOT/libc/glue" "$CONNECTION_WRAPPER" -o "$CONN_OBJ"
OS_OBJ="$(compile wayland-os.c)"
PROTO_OBJ="$(compile wayland-protocol.c)"
SHARED_OBJS=("$UTIL_OBJ" "$CONN_OBJ" "$OS_OBJ" "$PROTO_OBJ")

echo "==> Compiling client TU..."
# Keep upstream connection/transport implementation intact. The appended
# private bridge can retain its actual display/proxy records and distinguish
# live native handles without probing arbitrary caller pointers.
CLIENT_WRAPPER="$BUILD_DIR/wayland-client-owned.c"
cat > "$CLIENT_WRAPPER" <<EOF
#define wl_display_connect _kandelo_upstream_display_connect
#define wl_display_connect_to_fd _kandelo_upstream_display_connect_to_fd
#define wl_display_disconnect _kandelo_upstream_display_disconnect
#include "$REPO_ROOT/libc/glue/wayland-client-raw-prelude.inc"
#include "$WLSRC/wayland-client.c"
#include "$REPO_ROOT/libc/glue/wayland-client-raw-undef.inc"
#include "$REPO_ROOT/libc/glue/wayland-client-lifetime.inc"
#include "$REPO_ROOT/libc/glue/wayland-private-queue.inc"
#include "$REPO_ROOT/libc/glue/wayland-client-retirement.inc"
#include "$REPO_ROOT/libc/glue/wayland-client-entry-retirement.inc"
#include "$REPO_ROOT/libc/glue/wayland-client-callback-retirement.inc"
#include "$REPO_ROOT/libc/glue/wayland-client-raw-entry.inc"
EOF
CLIENT_OBJ="$BUILD_DIR/wayland-client.o"
wasm32posix-cc -c "${CFLAGS[@]}" -I"$REPO_ROOT/libc/glue" "$CLIENT_WRAPPER" -o "$CLIENT_OBJ"

echo "==> Compiling server TUs..."
SERVER_MAIN_OBJ="$(compile wayland-server.c)"
SHM_OBJ="$(compile wayland-shm.c)"
LOOP_OBJ="$(compile event-loop.c)"

echo "==> Archiving libwayland-client.a + libwayland-server.a..."
wasm32posix-ar rcs "$INSTALL_DIR/lib/libwayland-client.a" \
    "${SHARED_OBJS[@]}" "$CLIENT_OBJ"
wasm32posix-ar rcs "$INSTALL_DIR/lib/libwayland-server.a" \
    "${SHARED_OBJS[@]}" "$SERVER_MAIN_OBJ" "$SHM_OBJ" "$LOOP_OBJ"

# --- libwayland-cursor.a (step 12b) -------------------------------------
# SDL2's upstream Wayland backend (SDL_waylandmouse.c) links the five
# wl_cursor_* symbols from libwayland-cursor. The cursor lib is
# self-contained: wayland-cursor.c parses XCursor theme files from disk
# via xcursor.c, and falls back to the built-in cursor-data.h theme when
# no on-disk theme is found (so it works on wasm32 with no /usr/share/icons).
# os-compatibility.c provides os_create_anonymous_file (memfd/mkostemp,
# per config.h HAVE_MEMFD_CREATE) for the shm pool the cursor buffers live
# in. It references wl_shm_* from the client protocol, resolved when a
# client links libwayland-client alongside.
echo "==> Compiling + archiving libwayland-cursor.a..."
CURSOR_SRC="$SRC_DIR/cursor"
CURSOR_CFLAGS=(
    -O2 -fPIC -fvisibility=hidden -std=gnu11
    -DHAVE_CONFIG_H
    "-I$SRC_DIR"          # config.h at source root
    "-I$WLSRC"            # wayland-client.h + generated wayland-client-protocol.h
    "-I$CURSOR_SRC"       # xcursor.h, os-compatibility.h, wayland-cursor.h, cursor-data.h
    "-I$LIBFFI_PREFIX/include"
    -Wno-unused-parameter -Wno-unused-function -Wno-unused-variable
)
CURSOR_OBJS=()
for tu in wayland-cursor.c os-compatibility.c xcursor.c; do
    echo "    cursor/$tu" >&2
    obj="$BUILD_DIR/cursor-$(basename "$tu" .c).o"
    wasm32posix-cc -c "${CURSOR_CFLAGS[@]}" "$CURSOR_SRC/$tu" -o "$obj"
    CURSOR_OBJS+=("$obj")
done
wasm32posix-ar rcs "$INSTALL_DIR/lib/libwayland-cursor.a" "${CURSOR_OBJS[@]}"

# --- libwayland-egl.a ----------------------------------------------------
# The wl_egl_window shim wayland-egl.pc advertises (libc/glue/
# libwayland-egl.c, dmabuf client glue bundled). scripts/build-programs.sh
# builds the same shim into the sysroot for program links; this copy makes
# package builds that link executables (gtk3) self-sufficient on runners
# where build-programs.sh has not run.
echo "==> Compiling + archiving libwayland-egl.a..."
GLUE_DIR="$(cd "$SCRIPT_DIR/../../.." && pwd)/libc/glue"
EGL_GEN="$BUILD_DIR/egl-gen"
mkdir -p "$EGL_GEN"
DMABUF_XML="$PROTO_SRC/share/wayland-protocols/stable/linux-dmabuf/linux-dmabuf-v1.xml"
wayland-scanner private-code  "$DMABUF_XML" "$EGL_GEN/linux-dmabuf-v1-protocol.c"
wayland-scanner client-header "$DMABUF_XML" "$EGL_GEN/linux-dmabuf-v1-client-protocol.h"
EGL_CFLAGS=(
    -O2 -fvisibility=hidden -std=gnu11
    "-I$WLSRC"
    "-I$EGL_GEN"
    "-I$GLUE_DIR"
    "-I$GLUE_DIR/wayland-egl-include"
    "-I$LIBDRM_PREFIX/include"
)
wasm32posix-cc -c "${EGL_CFLAGS[@]}" "$GLUE_DIR/libwayland-egl.c" -o "$BUILD_DIR/libwayland-egl.o"
wasm32posix-cc -c "${EGL_CFLAGS[@]}" "$EGL_GEN/linux-dmabuf-v1-protocol.c" -o "$BUILD_DIR/linux-dmabuf-v1-protocol.o"
wasm32posix-ar rcs "$INSTALL_DIR/lib/libwayland-egl.a" \
    "$BUILD_DIR/libwayland-egl.o" "$BUILD_DIR/linux-dmabuf-v1-protocol.o"

# --- Install public headers --------------------------------------------
echo "==> Installing headers..."
for h in \
    wayland-util.h \
    wayland-version.h \
    wayland-client.h wayland-client-core.h wayland-client-protocol.h \
    wayland-server.h wayland-server-core.h wayland-server-protocol.h
do
    cp "$WLSRC/$h" "$INSTALL_DIR/include/$h"
done

# Client-side EGL + cursor headers (step 12b): SDL2's Wayland backend
# includes <wayland-egl.h> and "wayland-cursor.h". The wayland-egl headers
# are the platform-neutral EGLNativeWindowType contract (our shim
# libwayland-egl.a — built in scripts/build-programs.sh — implements the
# wl_egl_window_* symbols); wayland-cursor.h matches libwayland-cursor.a
# above. All vendored verbatim from this same wayland 1.26.0 source tree.
for h in wayland-egl.h wayland-egl-core.h wayland-egl-backend.h; do
    cp "$SRC_DIR/egl/$h" "$INSTALL_DIR/include/$h"
done
cp "$CURSOR_SRC/wayland-cursor.h" "$INSTALL_DIR/include/wayland-cursor.h"

# --- Core protocol XML ---------------------------------------------------
# Upstream installs wayland.xml in the wayland-scanner.pc pkgdatadir;
# compositors generate their server glue from it.
mkdir -p "$INSTALL_DIR/share/wayland"
cp "$WAYLAND_XML" "$INSTALL_DIR/share/wayland/wayland.xml"

# --- pkg-config .pc files (step 12b) -----------------------------------
# SDL2's configure gates the Wayland backend on
#   $PKG_CONFIG --exists 'wayland-client >= 1.18' wayland-scanner \
#               wayland-egl wayland-cursor egl 'xkbcommon >= 0.5.0'
# (configure.ac CheckWayland ~line 1742). We ship the wayland-* modules
# here; xkbcommon.pc comes from libxkbcommon and egl.pc from the sdl2
# build (our libEGL stub). The wasm32posix-pkg-config wrapper reads these
# via PKG_CONFIG_PATH (kandelo cache paths are kept; host .pc filtered).
# wayland_scanner is a bare name so SDL's generated Makefile resolves it
# off PATH in the dev shell (matching the host wayland-scanner we used).
echo "==> Writing pkg-config .pc files..."
PC_DIR="$INSTALL_DIR/lib/pkgconfig"
mkdir -p "$PC_DIR"

# Both archives call ffi_call in connection.o, so a static link needs
# libffi, as upstream's Requires.private says.
cat > "$PC_DIR/wayland-client.pc" <<EOF
prefix=$INSTALL_DIR
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: Wayland Client
Description: Wayland client side library
Version: $WL_VERSION
Libs: -L\${libdir} -lwayland-client
Requires.private: libffi
Cflags: -I\${includedir}
EOF

cat > "$PC_DIR/wayland-server.pc" <<EOF
prefix=$INSTALL_DIR
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: Wayland Server
Description: Server side implementation of the Wayland protocol
Version: $WL_VERSION
Libs: -L\${libdir} -lwayland-server
Requires.private: libffi
Cflags: -I\${includedir}
EOF

# This shim calls GBM and the client archive's retained-surface helpers.
# Export those strong dependencies for every static consumer; its optional
# weak EGL retarget hook does not itself require linking libEGL.
cat > "$PC_DIR/wayland-egl.pc" <<EOF
prefix=$INSTALL_DIR
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: wayland-egl
Description: Wayland EGL backend (wl_egl_window) — kandelo shim
Version: 18.1.0
Libs: -L\${libdir} -lwayland-egl
Requires.private: wayland-client gbm
Cflags: -I\${includedir}
EOF

cat > "$PC_DIR/wayland-cursor.pc" <<EOF
prefix=$INSTALL_DIR
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: Wayland Cursor
Description: Wayland cursor helper library
Version: $WL_VERSION
Libs: -L\${libdir} -lwayland-cursor
Cflags: -I\${includedir}
EOF

cat > "$PC_DIR/wayland-scanner.pc" <<EOF
prefix=$INSTALL_DIR
datarootdir=\${prefix}/share
pkgdatadir=\${prefix}/share/wayland
bindir=\${prefix}/bin
wayland_scanner=wayland-scanner

Name: Wayland Scanner
Description: Wayland scanner
Version: $WL_VERSION
EOF

echo "==> libwayland $WL_VERSION installed at $INSTALL_DIR"
echo "    lib/libwayland-client.a ($(wc -c < "$INSTALL_DIR/lib/libwayland-client.a") bytes)"
echo "    lib/libwayland-server.a ($(wc -c < "$INSTALL_DIR/lib/libwayland-server.a") bytes)"
echo "    lib/libwayland-cursor.a ($(wc -c < "$INSTALL_DIR/lib/libwayland-cursor.a") bytes)"
echo "    lib/libwayland-egl.a ($(wc -c < "$INSTALL_DIR/lib/libwayland-egl.a") bytes)"
