#!/usr/bin/env bash
# Build the GL driver as one shared library, libkandelo-gl.so.1.
#
# WHY one library and not libEGL.so.1 and libGLESv2.so.1: EGL and GLES are
# one driver with one state (the current context, the GL error, the locks).
# libEGL.so and libGLESv2.so are therefore only names for the linker. Both
# are this library, soname included, and the linker records a soname once.
#
# WHY shell: it only runs the driver's own recipe and the SDK's tools.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
WORK="$KANDELO_PACKAGE_WORK_DIR"
LIB="$KANDELO_PACKAGE_OUT_DIR/lib"
mkdir -p "$LIB"
# local-build names the xtask it runs. Parallel packages that each ran Cargo
# would replace that file while others start it (scripts/build-gl-driver.sh).
xtask() {
    if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
        (cd "$REPO_ROOT" && "$WASM_POSIX_XTASK_BIN" "$@")
    else
        (cd "$REPO_ROOT" && cargo xtask "$@")
    fi
}

CARGO_TARGET_DIR="$WORK/pic-target" \
    bash "$REPO_ROOT/crates/kandelo-gl/build-archive.sh" --pic --out "$WORK/libkandelo-gl-pic.a"

# Programs follow this link's default when they name no choice. The
# library takes its libc from the program.
wasm32posix-cc -fkandelo-shared-libraries -fkandelo-link-default=shared -shared \
    -Wl,-soname,libkandelo-gl.so.1 \
    -Wl,--whole-archive "$WORK/libkandelo-gl-pic.a" -Wl,--no-whole-archive \
    -o "$WORK/libkandelo-gl.linked.so"
bash "$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" --entry env.fork \
    "$WORK/libkandelo-gl.linked.so" -o "$WORK/libkandelo-gl.so"
xtask stamp-abi-contract "$WORK/libkandelo-gl.so"

for name in libkandelo-gl libEGL libGLESv2; do
    install -m644 "$WORK/libkandelo-gl.so" "$LIB/$name.so"
done
install -m644 "$KANDELO_PACKAGE_SYSROOT/lib/libEGL.a" "$KANDELO_PACKAGE_SYSROOT/lib/libGLESv2.a" "$LIB/"
bash "$REPO_ROOT/scripts/write-graphics-pkgconfig.sh" gles "$LIB/pkgconfig"
xtask side-module-imports "$LIB/libkandelo-gl.so" -o "$LIB/libkandelo-gl-imports.txt"
