#!/usr/bin/env bash
# Builds the kandelo-gl guest driver (crates/kandelo-gl) as the wasm32 static
# library SDK-built C programs link. scripts/build-gl-driver.sh installs it
# in the SDK sysroot as lib/libEGL.a and lib/libGLESv2.a, so a program's
# ordinary -lEGL -lGLESv2 reach it.
#
# The archive carries its own core, alloc and compiler_builtins, built for
# the Kandelo no_std target (sdk/rust/wasm32-unknown-kandelo.json) so its
# objects agree with the SDK's C objects on the shared-memory features
# (+atomics, +bulk-memory, +mutable-globals).
#
# WHY not build-wasm.sh: that name marks a co-resident side module, a .wasm
# the hosts load beside the kernel; xtask requires each one in
# CORESIDENT_SIDE_MODULES and projects it into local-binaries/source-only-v1/.
# This archive is a link input for guest programs, never loaded by a host.
#
# Usage (inside scripts/dev-shell.sh):
#   CARGO_TARGET_DIR=DIR bash crates/kandelo-gl/build-archive.sh [--pic] --out FILE
#
# --pic builds the driver for a shared library (packages/registry/kandelo-gl):
# position-independent, with the crate's `shared` feature. WHY a second build
# and not one for both: position-independent code reads its table and memory
# bases on each access to a function address or a static, which programs that
# link the driver statically would pay for nothing. The target spec stays
# static, so the archive those programs link does not change. Give each kind
# its own target directory: the flag is part of every crate's identity.
#
# Cargo's target directory must be named, and source and target paths are
# remapped, so the bytes do not depend on where the checkout or the target
# directory is: the sysroot's copy embeds no checkout path, and any --out
# build equals it byte for byte (scripts/test-sysroot-gl.sh). The sysroot
# copy's freshness stamp (.kandelo-gl.input-hash, written by
# scripts/build-gl-driver.sh) folds in `xtask workspace-closure-sha --crates
# kandelo-gl --recipe crates/kandelo-gl/build-archive.sh`, the driver's Cargo
# closure and this recipe. Packages that link the driver declare
# `cargo:kandelo-gl` and this recipe in their build.toml inputs instead of
# every package keying on it.
set -euo pipefail
: "${KANDELO_DEV_SHELL_TOOL_PATH:?run through scripts/dev-shell.sh}"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"
TARGET_SPEC="sdk/rust/wasm32-unknown-kandelo.json"
PIC=0
[ "${1:-}" = --pic ] && { PIC=1; shift; }
[ "$#" = 2 ] && [ "$1" = --out ] || { echo "usage: $0 [--pic] --out FILE" >&2; exit 2; }
ARTIFACT="$2"
: "${CARGO_TARGET_DIR:?--out needs CARGO_TARGET_DIR}"
printf -v CARGO_ENCODED_RUSTFLAGS '%s\037%s' \
    "--remap-path-prefix=$REPO_ROOT=/kandelo/source" \
    "--remap-path-prefix=$CARGO_TARGET_DIR=/kandelo/build"
FEATURES=()
if [ "$PIC" = 1 ]; then
    CARGO_ENCODED_RUSTFLAGS+=$'\037-Crelocation-model=pic'
    FEATURES=(--features shared)
fi
export CARGO_ENCODED_RUSTFLAGS

# The target spec already selects panic = abort; naming it keeps the
# library's panic strategy explicit next to the std crates it rebuilds.
export CARGO_PROFILE_RELEASE_PANIC=abort
# Only the staticlib: rustc skips LTO when an rlib is produced alongside it,
# which would leave every core and alloc codegen unit as its own member.
cargo rustc --release -p kandelo-gl --lib --crate-type staticlib ${FEATURES[@]+"${FEATURES[@]}"} \
    -Z json-target-spec -Z build-std=core,alloc,compiler_builtins \
    --target "$TARGET_SPEC"
SOURCE="${CARGO_TARGET_DIR:-target}/wasm32-unknown-kandelo/release/libkandelo_gl.a"

# The archive must define exactly the entry points of the Khronos headers
# (plan decision D3): every GLES 2.0 and 3.0 function in gl3.h, every EGL 1.0-1.4
# function in egl.h, and EGL 1.5's eglGetPlatformDisplay, which the
# surfaceless platform needs. An entry point that is only declared would
# become an unresolved symbol at the program's link instead; a stray one
# would be an export no header names. The lists are read from the headers
# themselves, so they cannot drift from them. The GL extensions the driver
# exposes add their entry points, read from gl2ext.h's block for each:
# GL_EXT_robustness (slice 5 Task 4, ruling G6), and GL_KHR_robustness
# (slice 7 Task 1) but for glGetnUniformuivKHR, which the extension removes
# without ES 3.0. EGL 1.5's sync functions and the EGL sync extensions'
# follow (slice 5 Task 5).
GL3_H=libc/musl-overlay/include/GLES3/gl3.h
GL2EXT_H=libc/musl-overlay/include/GLES2/gl2ext.h
EGL_H=libc/musl-overlay/include/EGL/egl.h
EXPECTED_GL="$(sed -n 's/^GL_APICALL .*GL_APIENTRY \([A-Za-z0-9_]*\) (.*/\1/p' "$GL3_H")"
EXPECTED_EGL="$(awk '
    /^#ifndef EGL_VERSION_/ { v = $2 }
    v ~ /^EGL_VERSION_1_[0-4]$/ && /^EGLAPI / {
        sub(/ \(.*/, ""); sub(/.*EGLAPIENTRY /, ""); print
    }' "$EGL_H")"
test "$(wc -l <<<"$EXPECTED_GL")" -eq 246 || { echo "error: expected 246 GLES 2.0 and 3.0 functions in $GL3_H" >&2; exit 1; }
EXPECTED_GLEXT="$(for extension in GL_EXT_robustness GL_OES_EGL_image GL_KHR_robustness; do
    awk -v x="$extension" '
        $0 == "#ifndef " x { f = 1 }
        f && /^GL_APICALL / { sub(/ \(.*/, ""); sub(/.*GL_APIENTRY /, ""); print }
        f && $0 == "#endif /* " x " */" { f = 0 }' "$GL2EXT_H"
done | grep -vx glGetnUniformuivKHR)"
test "$(wc -l <<<"$EXPECTED_GLEXT")" -eq 10 || { echo "error: expected 10 GL_EXT_robustness, GL_OES_EGL_image and GL_KHR_robustness functions in $GL2EXT_H" >&2; exit 1; }
test "$(wc -l <<<"$EXPECTED_EGL")" -eq 34 || { echo "error: expected 34 EGL 1.4 functions in $EGL_H" >&2; exit 1; }
# EGL 1.5's sync functions, each checked to be declared in egl.h's 1.5
# block, and the entry points of the sync extensions the display lists,
# read from eglext.h's block for each.
EGLEXT_H=libc/musl-overlay/include/EGL/eglext.h
# eglCreatePlatformWindowSurface makes GBM windows.
EXPECTED_EGL15="eglCreateSync eglDestroySync eglClientWaitSync eglGetSyncAttrib eglWaitSync eglGetPlatformDisplay \
eglCreateImage eglDestroyImage eglCreatePlatformWindowSurface"
DECLARED_EGL15="$(awk '
    /^#ifndef EGL_VERSION_/ { v = $2 }
    v == "EGL_VERSION_1_5" && /^EGLAPI / { sub(/ \(.*/, ""); sub(/.*EGLAPIENTRY /, ""); print }' "$EGL_H")"
for name in $EXPECTED_EGL15; do
    grep -qx "$name" <<<"$DECLARED_EGL15" || { echo "error: $name is not an EGL 1.5 function in $EGL_H" >&2; exit 1; }
done
# Slice 5 Task 7: EGL_KHR_image's two (which EGL_KHR_image_base needs) and
# EGL_EXT_image_dma_buf_import_modifiers' format queries. Slice 7 Task 1:
# EGL_EXT_platform_base's three, which wlroots requires.
EXPECTED_EGLEXT="$(for extension in EGL_KHR_fence_sync EGL_KHR_wait_sync EGL_ANDROID_native_fence_sync EGL_KHR_image \
    EGL_EXT_image_dma_buf_import_modifiers EGL_EXT_platform_base; do
    awk -v x="$extension" '
        $0 == "#ifndef " x { f = 1 }
        f && /^EGLAPI / { sub(/ \(.*/, ""); sub(/.*EGLAPIENTRY /, ""); print }
        f && $0 == "#endif /* " x " */" { f = 0 }' "$EGLEXT_H"
done | sort -u)"
test "$(wc -l <<<"$EXPECTED_EGLEXT")" -eq 13 || { echo "error: expected 13 sync, image and platform extension functions in $EGLEXT_H" >&2; exit 1; }
EXPECTED="$(printf '%s\n%s\n%s\n%s\n' "$EXPECTED_GL" "$EXPECTED_GLEXT" "$EXPECTED_EGL" "$EXPECTED_EGLEXT" \
    | cat - <(tr ' ' '\n' <<<"$EXPECTED_EGL15") | sort)"
DEFINED="$(llvm-nm --defined-only "$SOURCE" 2>/dev/null \
    | sed -nE 's/^[0-9a-f]+ T ((gl|egl)[A-Za-z0-9_]*)$/\1/p' | sort -u)"
if [ "$DEFINED" != "$EXPECTED" ]; then
    echo "error: $SOURCE does not define exactly the GLES 3.0, GL extension, EGL 1.4 and EGL extension entry points:" >&2
    { diff <(echo "$EXPECTED") <(echo "$DEFINED") || true; } | sed -n 's/^</  missing:/p; s/^>/  extra:/p' >&2
    exit 1
fi

mkdir -p "$(dirname "$ARTIFACT")"
cp "$SOURCE" "$ARTIFACT.next"
mv "$ARTIFACT.next" "$ARTIFACT"
echo "$ARTIFACT: $(wc -c < "$ARTIFACT" | tr -d ' ') bytes, $(wc -l <<<"$DEFINED" | tr -d ' ') entry points"
