#!/usr/bin/env bash
# Link a package's GL programs against kandelo-gl, the Rust EGL and OpenGL
# ES 2.0 driver (Rust GPU slice 6, ruling H1). Source this file after
# scripts/package-build-roots.sh; do not execute it directly.
#
# WHY a file of its own: scripts/package-build-roots.sh is a global input
# of every package's cache key (GLOBAL_PACKAGE_TOOLCHAIN_INPUTS and
# PACKAGE_PACKAGING_INPUTS in tools/xtask/src/build_deps.rs), so a helper
# there would re-key every package. Only the recipes that depend on
# kandelo-gl source this file, and each declares it as a build input, so
# only they re-key when it changes.
#
# Removal condition: slice 8 puts kandelo-gl in the SDK sysroot (ruling
# F16), and recipes then link it through the sysroot itself.

# kandelo_package_use_kandelo_gl LABEL [DEP...]
#
# Prepare LABEL's private sysroot (with DEP... as
# kandelo_package_prepare_private_sysroot takes them), replace the old-stack
# libEGL.a and libGLESv2.a in it with kandelo-gl's, and export
# WASM_POSIX_SYSROOT. Needs WASM_POSIX_DEP_KANDELO_GL_DIR, so the recipe
# must depend on kandelo-gl. The SDK seed is always this checkout's wasm32
# sysroot (the driver is wasm32 only), never an inherited
# WASM_POSIX_SYSROOT, so the link cannot depend on the caller's
# environment.
#
# egl.pc, glesv2.pc, -lEGL, -lGLESv2 and the Khronos headers stay as the
# SDK has them, so a recipe keeps its ordinary link line; only the two
# archive names now reach the Rust driver. The SDK sysroot is not changed.
kandelo_package_use_kandelo_gl() {
    local label="${1:-}"
    if [ -z "$label" ]; then
        echo "ERROR: kandelo_package_use_kandelo_gl requires a label" >&2
        return 2
    fi
    shift
    if ! declare -F kandelo_package_prepare_private_sysroot >/dev/null; then
        echo "ERROR: source scripts/package-build-roots.sh before scripts/kandelo-gl-sysroot.sh" >&2
        return 2
    fi
    local gl_root="${WASM_POSIX_DEP_KANDELO_GL_DIR:-}"
    if [ -z "$gl_root" ]; then
        echo "ERROR: WASM_POSIX_DEP_KANDELO_GL_DIR is unset; $label must depend on kandelo-gl" >&2
        return 2
    fi
    local name
    for name in libEGL.a libGLESv2.a; do
        if [ ! -f "$gl_root/lib/$name" ] || [ -L "$gl_root/lib/$name" ]; then
            echo "ERROR: kandelo-gl output $gl_root/lib/$name is not a regular file" >&2
            return 2
        fi
    done
    local helper_dir seed sysroot
    helper_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)" || return 2
    seed="$(cd "$helper_dir/../sysroot" && pwd -P)" || {
        echo "ERROR: the SDK sysroot $helper_dir/../sysroot is not a directory; run ./run.sh setup" >&2
        return 2
    }
    sysroot="$(kandelo_package_prepare_private_sysroot "$label" "$seed" "$@")" || return
    # The private sysroot is the recipe's own copy. Replacing the two
    # archives there, rather than adding kandelo-gl's directory to the
    # search path, leaves no old-stack EGL or GLESv2 member that a link
    # could reach.
    for name in libEGL.a libGLESv2.a; do
        rm -f "$sysroot/lib/$name" || return 2
        cp "$gl_root/lib/$name" "$sysroot/lib/$name" || return 2
        chmod 0644 "$sysroot/lib/$name" || return 2
    done
    export WASM_POSIX_SYSROOT="$sysroot"
}
