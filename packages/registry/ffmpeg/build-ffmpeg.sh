#!/usr/bin/env bash
# Build upstream FFmpeg n9.0 as Kandelo programs: ffmpeg, ffprobe, ffplay.
#
# Resolver builds write only below the resolver's work and output roots.
# A direct build (bash build-ffmpeg.sh) resolves its dependencies through
# the resolver and keeps its tree at packages/registry/ffmpeg/ffmpeg-src,
# which the hand-run aperture rungs reuse (design §7).
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$HERE"
# shellcheck source=/dev/null
kandelo_package_prepare_build_roots "$HERE" wasm32
WORK_DIR="$KANDELO_PACKAGE_WORK_DIR"
SRC="$WORK_DIR/ffmpeg-src"

# Fork instrumentation follows each output's declared policy (`auto`):
# install_local_binary instruments exactly the programs that import
# kernel_fork. ffplay does, through SDL2; ffmpeg and ffprobe do not.
if [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ] && [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
    export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
fi

# shellcheck source=/dev/null
source "$REPO_ROOT/sdk/activate.sh"
# The private sysroot is this build's own copy of the SDK sysroot, with
# kandelo-gl's libEGL.a and libGLESv2.a in place of the old-stack ones
# (scripts/kandelo-gl-sysroot.sh, Rust GPU slice 7 ruling J6), so
# sdl2.pc's -lEGL -lGLESv2 reach only the Rust driver. It needs the
# resolver's kandelo-gl output, so builds go through the resolver.
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/kandelo-gl-sysroot.sh"
kandelo_package_use_kandelo_gl ffmpeg

SOURCE_URL="$WASM_POSIX_DEP_SOURCE_URL"
SOURCE_SHA256="$WASM_POSIX_DEP_SOURCE_SHA256"

# Direct builds ask the resolver for each declared dependency.
dep_dir() {
    local var="WASM_POSIX_DEP_$1_DIR"
    if [ -n "${!var:-}" ]; then
        printf '%s\n' "${!var}"
    else
        local host_target
        host_target="$(rustc -vV | awk '/^host/ {print $2}')"
        (cd "$REPO_ROOT" && cargo run -p xtask --target "$host_target" --quiet -- \
            build-deps resolve "$2" | tail -1)
    fi
}
ZLIB_PREFIX="$(dep_dir ZLIB zlib)"
LIBICONV_PREFIX="$(dep_dir LIBICONV libiconv)"
LIBXML2_PREFIX="$(dep_dir LIBXML2 libxml2)"
SDL2_PREFIX="$(dep_dir SDL2 sdl2)"
LIBWAYLAND_PREFIX="$(dep_dir LIBWAYLAND libwayland)"
LIBXKBCOMMON_PREFIX="$(dep_dir LIBXKBCOMMON libxkbcommon)"
LIBFFI_PREFIX="$(dep_dir LIBFFI libffi)"
export ZLIB_PREFIX LIBICONV_PREFIX LIBXML2_PREFIX SDL2_PREFIX
export LIBWAYLAND_PREFIX LIBXKBCOMMON_PREFIX LIBFFI_PREFIX

rm -rf "$SRC"
echo "==> Staging verified FFmpeg source"
kandelo_package_stage_verified_source ffmpeg "$SRC" "${WASM_POSIX_DEP_SOURCE_DIR:-}" \
    "$SOURCE_URL" "$SOURCE_SHA256" "$WORK_DIR"

# shellcheck source=/dev/null
source "$HERE/configure-flags.sh"
ffmpeg_configure_env
ffmpeg_configure_flags target

cd "$SRC"
echo "==> Configuring FFmpeg (target configure, design §5)"
if ! ./configure "${FFMPEG_CONFIGURE_FLAGS[@]}"; then
    tail -40 ffbuild/config.log >&2
    exit 1
fi
bash "$HERE/audit-configure.sh" config "$SRC" "$WASM_POSIX_SYSROOT"
ffmpeg_normalize_configuration "$SRC/config.h" "$HOME" "$REPO_ROOT" "$WORK_DIR"

echo "==> Building ffmpeg, ffprobe, ffplay"
make -j"$(getconf _NPROCESSORS_ONLN)" ffmpeg ffprobe ffplay

OUT_STAGE="$WORK_DIR/ffmpeg-dist"
rm -rf "$OUT_STAGE"; mkdir -p "$OUT_STAGE"
for p in ffmpeg ffprobe ffplay; do
    cp "$p" "$OUT_STAGE/$p.wasm"
    bash "$HERE/audit-configure.sh" link "$OUT_STAGE/$p.wasm"
done
ls -l "$OUT_STAGE"
# ffplay reaches the GPU only through the Rust driver: one kandelo.kgpu.v2
# import, no GL or EGL import (ruling H1); the check is positive, so a
# relink to the old stack fails here. ffmpeg and ffprobe link no SDL
# video and must have no GPU import at all.
python3 "$REPO_ROOT/scripts/check-kgpu-gl-imports.py" "$OUT_STAGE/ffplay.wasm"
for p in ffmpeg ffprobe; do
    python3 "$REPO_ROOT/scripts/check-kgpu-gl-imports.py" --no-gpu "$OUT_STAGE/$p.wasm"
done

cd "$REPO_ROOT"
# ffplay is fork-instrumented. Its instrumented set must come from the
# compiler's call-type facts: the instrumenter falls back to the analysis
# without facts, with only a warning, when it cannot use them (for example
# when a strip removed the name section they bind through), and the result
# still runs but is much larger. Fail the build instead of shipping that.
echo "==> Checking that ffplay's fork instrumentation uses compiler facts"
ffplay_plan="$("$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" --sink-report "$OUT_STAGE/ffplay.wasm")"
ffplay_plan_source="$(printf '%s\n' "$ffplay_plan" | awk -F'\t' '$1 == "source" {print $2}')"
if [ "$ffplay_plan_source" != "facts" ]; then
    printf '%s\n' "$ffplay_plan" | grep -v '^[AB]	' >&2 || true
    echo "ERROR: ffplay's fork plan came from '$ffplay_plan_source', not compiler facts" >&2
    exit 1
fi
printf '%s\n' "$ffplay_plan" | grep '^facts	' || true

# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/install-local-binary.sh"
for p in ffmpeg ffprobe ffplay; do
    install_local_binary ffmpeg "$OUT_STAGE/$p.wasm" "$p.wasm"
done
