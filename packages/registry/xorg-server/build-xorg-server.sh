#!/usr/bin/env bash
# Build xorg-server 26.1.0 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
for patch_file in "$SCRIPT_DIR"/patches/*.patch; do
    patch --fuzz=0 -p1 -d "$PKG_SRC" < "$patch_file"
done

# See link-server.sh.
cat > "$KANDELO_PACKAGE_WORK_DIR/cross.ini" <<INI
[binaries]
c = ['bash', '$SCRIPT_DIR/link-server.sh']
INI
export XORG_MODULE_SYMBOLS="$KANDELO_PACKAGE_WORK_DIR/module-symbols.rsp"
: > "$XORG_MODULE_SYMBOLS"

# WHY: xf86_OSlib.h includes the terminal header only for the systems it names,
# and the POSIX serial code every system compiles needs it.
PKG_CPPFLAGS="-include termios.h"
# The server fills callback tables with NoopDDA, which takes no arguments,
# through casts to types that take some. docs/sdk-workarounds.md#callback-casts.
PKG_CFLAGS="-O2 --kandelo-callback-casts"

# WHY each feature is off:
# - glx, dri1, dri2, dri3: they give X11 programs a GPU through a Mesa driver
#   or shared fences Kandelo does not have. glamor does not need them.
# - pciaccess, int10, vgahw, agp: PC hardware buses and BIOS calls.
# - udev_kms: finds display devices by bus and follows display hotplug, which
#   Kandelo does not report. The server opens /dev/dri/card0 instead.
# - systemd, hal: no such services.
# - xf86-input-inputtest: a test driver.
kandelo_upstream_meson \
    --cross-file "$KANDELO_PACKAGE_WORK_DIR/cross.ini" \
    -Dxorg=true -Dglamor=true -Dxvfb=false -Dxnest=false \
    -Dglx=false -Dglx_dri=false -Ddri1=false -Ddri2=false -Ddri3=false \
    -Dpciaccess=false -Dint10=false -Dvgahw=false -Dagp=false \
    -Dudev=true -Dudev_kms=false -Dhal=false \
    -Dsystemd_logind=false -Dsystemd_notify=false -Dsuid_wrapper=false \
    -Dxselinux=false -Dxf86-input-inputtest=false \
    -Dsha1=libcrypto \
    -Dxkb_dir=/usr/share/X11/xkb -Dxkb_bin_dir=/usr/bin -Dxkb_output_dir=/var/lib/xkb \
    -Ddocs=false -Ddevel-docs=false

BUILD_MODULES="$PKG_BUILD/hw/xfree86"
kandelo_upstream_ninja \
    hw/xfree86/drivers/modesetting/modesetting_drv.so \
    hw/xfree86/glamor_egl/libglamoregl.so \
    hw/xfree86/dixmods/libshadow.so

# The input driver builds against the server's installed headers. They include
# pixman.h, which xorg-server.pc names only as a private requirement.
kandelo_upstream_stage --tags devel
SDK_PC_DIR="$KANDELO_PACKAGE_WORK_DIR/sdk-pkgconfig"
mkdir -p "$SDK_PC_DIR"
sed "s|^prefix=.*|prefix=$PKG_STAGE/usr|" \
    "$PKG_STAGE/usr/lib/pkgconfig/xorg-server.pc" > "$SDK_PC_DIR/xorg-server.pc"
INPUT_SRC="$KANDELO_PACKAGE_WORK_DIR/input-src"
INPUT_BUILD="$KANDELO_PACKAGE_WORK_DIR/input-build"
kandelo_package_stage_source_dependency xf86-input-libinput-source "$INPUT_SRC" \
    "$KANDELO_PACKAGE_WORK_DIR"
(
    PKG_SRC="$INPUT_SRC" PKG_BUILD="$INPUT_BUILD"
    PKG_CPPFLAGS="$($PKG_CONFIG --cflags pixman-1)"
    export PKG_CONFIG_PATH="$SDK_PC_DIR:$PKG_CONFIG_PATH"
    rm -rf "$PKG_BUILD"
    mkdir -p "$PKG_BUILD"
    kandelo_upstream_configure --with-pic
    make -C "$PKG_BUILD/src" -j"$PKG_JOBS"
)
# The release's Libtool predates Kandelo's loadable modules and makes only an
# archive, so link the module from its objects.
wasm32posix-cc -shared -fPIC -o "$INPUT_BUILD/libinput_drv.so" "$INPUT_BUILD"/src/*.o

MODULES=(
    "$BUILD_MODULES/drivers/modesetting/modesetting_drv.so"
    "$BUILD_MODULES/glamor_egl/libglamoregl.so"
    "$BUILD_MODULES/dixmods/libshadow.so"
    "$INPUT_BUILD/libinput_drv.so"
)
missing_module_symbols() {
    "${WASM_POSIX_XTASK_BIN:?the resolver did not provide its xtask}" \
        side-module-imports --missing "$BUILD_MODULES/Xorg" "${MODULES[@]}"
}

# Link the server again with what the modules need from libraries. epoxy finds
# the GL driver through eglGetProcAddress. One round is not enough: a library
# the first round adds can hide a symbol the server exported before (the GL
# driver's private memcmp takes the place of libc's), and then it needs an
# explicit export too.
export_symbols() {
    awk '{ printf "-Wl,-u,%s -Wl,--export=%s\n", $0, $0 }' >> "$XORG_MODULE_SYMBOLS"
}
kandelo_upstream_ninja hw/xfree86/Xorg
$PKG_CONFIG --libs epoxy gbm egl libinput libudev >> "$XORG_MODULE_SYMBOLS"
echo eglGetProcAddress | export_symbols
for round in 1 2 3; do
    MISSING="$(missing_module_symbols)"
    [ -n "$MISSING" ] || break
    export_symbols <<<"$MISSING"
    rm "$BUILD_MODULES/Xorg"
    kandelo_upstream_ninja hw/xfree86/Xorg
done
MISSING="$(missing_module_symbols)"
if [ -n "$MISSING" ]; then
    echo "ERROR: modules use symbols the server does not provide: $MISSING" >&2
    exit 1
fi

source "$REPO_ROOT/scripts/install-local-binary.sh"
cp "$BUILD_MODULES/Xorg" "$BUILD_MODULES/Xorg.wasm"
install_local_binary xorg-server "$BUILD_MODULES/Xorg.wasm" Xorg.wasm
# The server forks to run xkbcomp while its modules are loaded, so they are
# instrumented like the server.
install_module() {
    local staged="$KANDELO_PACKAGE_WORK_DIR/$(basename "$2")"
    "$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" "$1" -o "$staged"
    install_local_runtime_file xorg-server "$staged" "lib/xorg/modules/$2"
}
install_module "${MODULES[0]}" drivers/modesetting_drv.so
install_module "${MODULES[1]}" libglamoregl.so
install_module "${MODULES[2]}" libshadow.so
install_module "${MODULES[3]}" input/libinput_drv.so
install_local_runtime_file xorg-server "$INPUT_SRC/conf/40-libinput.conf" \
    share/X11/xorg.conf.d/40-libinput.conf
install_local_runtime_file xorg-server "$SCRIPT_DIR/20-evdev-kbd.conf" \
    share/X11/xorg.conf.d/20-evdev-kbd.conf
