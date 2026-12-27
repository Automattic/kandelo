#!/usr/bin/env bash
#
# Build libudev-zero for wasm32-posix-kernel: the static libudev.a and
# the side module libudev.so.
#
# Builds through upstream's meson build with the SDK cross file
# (sdk/meson/wasm32posix.ini), which selects static libraries. The
# library reads /sys and the uevent netlink socket at run time; it has
# no build-time dependencies.
#
# Two builds, two consumers. libinput, wlroots, cage, sway and
# wayland-demo link the static archive. SDL loads libudev at run time
# (SDL_udev.c opens libudev.so.1 with SDL_LoadObject; SDL has no static
# binding), so the package also ships a side module, linked from a
# second, position-independent build of the same sources. The resolver
# derives its grouped variant (lib/libudev-shared.wasm), and an image
# installs both where a program declares libudev-zero as a run-time
# dependency (docs/package-management.md, "Run-time side modules").
#
# Honors the dep-resolver build-script contract (see
# docs/package-management.md). When invoked via
# `cargo xtask build-deps resolve libudev-zero`, env vars are set by the
# resolver:
#
#     WASM_POSIX_DEP_OUT_DIR          # install prefix
#     WASM_POSIX_DEP_VERSION          # upstream version
#     WASM_POSIX_DEP_SOURCE_URL       # tarball URL
#     WASM_POSIX_DEP_SOURCE_SHA256    # expected sha256 of the tarball

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
# shellcheck source=/dev/null
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
SRC_DIR="$KANDELO_PACKAGE_WORK_DIR/libudev-zero-src"

LIBUDEV_ZERO_VERSION="$WASM_POSIX_DEP_VERSION"
INSTALL_DIR="${WASM_POSIX_DEP_OUT_DIR:-$SCRIPT_DIR/libudev-zero-install}"

BUILD_DIR="$KANDELO_PACKAGE_WORK_DIR/libudev-zero-build"
PIC_BUILD_DIR="$KANDELO_PACKAGE_WORK_DIR/libudev-zero-pic-build"
CROSS_FILE="$REPO_ROOT/sdk/meson/wasm32posix.ini"

if ! command -v wasm32posix-cc &>/dev/null; then
    echo "ERROR: wasm32posix-cc not found. Enter scripts/dev-shell.sh." >&2
    exit 1
fi

# --- Stage verified source ---
echo "==> Staging verified libudev-zero $LIBUDEV_ZERO_VERSION source..."
kandelo_package_stage_primary_source libudev-zero "$SRC_DIR" "$KANDELO_PACKAGE_WORK_DIR"

# Fresh build dir each run — meson bakes --prefix into the build tree.
rm -rf "$BUILD_DIR" "$PIC_BUILD_DIR"
# The resolver-created output directory is itself publication authority, so
# a recipe must populate that inode rather than delete and recreate it.
if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    if [ -n "$(find "$INSTALL_DIR" -mindepth 1 -print -quit)" ]; then
        echo "ERROR: libudev-zero resolver output directory must start empty" >&2
        exit 1
    fi
else
    rm -rf "$INSTALL_DIR"
fi

# The usb.ids path is read at run time inside the VFS, so it names the
# guest path, not the install prefix. A static archive carries no symbol
# versions, so the version script is not probed.
echo "==> Configuring libudev-zero $LIBUDEV_ZERO_VERSION for wasm32..."
meson setup "$BUILD_DIR" "$SRC_DIR" \
    --cross-file "$CROSS_FILE" \
    --prefix "$INSTALL_DIR" \
    --libdir lib \
    -Dbuildtype=plain \
    -Doptimization=2 \
    -Ddefault_library=static \
    -Dsymbol-versioning=disabled \
    -Dusb-ids-path=/usr/share/hwdata/usb.ids

echo "==> Building libudev-zero..."
ninja -C "$BUILD_DIR"

echo "==> Installing to $INSTALL_DIR..."
meson install -C "$BUILD_DIR" --no-rebuild

# The side module. Meson's shared_library link passes -soname and a
# version script, which wasm-ld does not take for a side module, so the
# PIC build stays a static archive (b_staticpic makes its objects
# position independent) and the SDK links it -shared, whole, exporting
# every udev_* function as upstream's libudev.sym does.
echo "==> Building libudev-zero's position-independent objects..."
meson setup "$PIC_BUILD_DIR" "$SRC_DIR" \
    --cross-file "$CROSS_FILE" \
    --prefix "$INSTALL_DIR" \
    --libdir lib \
    -Dbuildtype=plain \
    -Doptimization=2 \
    -Ddefault_library=static \
    -Db_staticpic=true \
    -Dsymbol-versioning=disabled \
    -Dusb-ids-path=/usr/share/hwdata/usb.ids
ninja -C "$PIC_BUILD_DIR"

echo "==> Linking the libudev.so side module..."
# Programs that link -ludev take the archive beside it: this file is for SDL's
# dlopen, and images carry it only for SDL.
wasm32posix-cc -shared -fkandelo-link-default=static \
    -Wl,--whole-archive "$PIC_BUILD_DIR/libudev.a" -Wl,--no-whole-archive \
    -o "$PIC_BUILD_DIR/libudev.raw.so"
# A side module is fork-instrumented like an executable, so a process
# that forks while SDL's udev monitor is open forks through it.
bash "$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" \
    "$PIC_BUILD_DIR/libudev.raw.so" -o "$PIC_BUILD_DIR/libudev.so"
(cd "$REPO_ROOT" && cargo xtask stamp-abi-contract "$PIC_BUILD_DIR/libudev.so")
install -m644 "$PIC_BUILD_DIR/libudev.so" "$INSTALL_DIR/lib/libudev.so"
# The side module's libc comes from the program that loads it, so a
# program must export every function it imports. The list is derived from
# the installed module (docs/package-management.md, "Run-time side
# modules"); SDL's pkg-config file turns it into link flags.
(cd "$REPO_ROOT" && cargo xtask side-module-imports \
    "$INSTALL_DIR/lib/libudev.so" -o "$INSTALL_DIR/lib/libudev-imports.txt")

for output in lib/libudev.a lib/libudev.so lib/libudev-imports.txt include/libudev.h lib/pkgconfig/libudev.pc; do
    if [ ! -f "$INSTALL_DIR/$output" ]; then
        echo "ERROR: Build failed — output not found at $INSTALL_DIR/$output" >&2
        exit 1
    fi
done

echo "==> libudev-zero $LIBUDEV_ZERO_VERSION build complete!"
ls -lh "$INSTALL_DIR/lib/libudev.a" "$INSTALL_DIR/lib/libudev.so"
