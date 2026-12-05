#!/usr/bin/env bash
# Build the Rust EGL and OpenGL ES 2.0 driver (crates/kandelo-gl) once and
# publish it as lib/libEGL.a and lib/libGLESv2.a (Rust GPU slice 6, ruling
# H1).
#
# WHY one archive under two names: a program's ordinary link line names
# both libraries (`-lEGL -lGLESv2`, from egl.pc and glesv2.pc). wasm-ld
# adds each archive's symbols as lazy symbols and the first archive that
# names a symbol keeps it, so a program that links both names takes every
# member from one copy and links no duplicate.
#
# Honors the resolver contract (docs/package-management.md): Cargo's target
# directory and the archive are under WASM_POSIX_DEP_WORK_DIR, and only the
# two declared outputs go to WASM_POSIX_DEP_OUT_DIR.
set -euo pipefail
package_dir="$(cd "$(dirname "$0")" && pwd)"
repo_root="$(cd "$package_dir/../../.." && pwd)"
source "$repo_root/scripts/package-build-roots.sh"
arch="${WASM_POSIX_DEP_TARGET_ARCH:-wasm32}"
# The driver is wasm32 only (slice 2 ruling S3).
[[ "$arch" == wasm32 ]] || { echo "kandelo-gl targets wasm32 only" >&2; exit 2; }
kandelo_package_prepare_build_roots "$package_dir" "$arch"
work="$KANDELO_PACKAGE_WORK_DIR"
out="${WASM_POSIX_DEP_OUT_DIR:?resolve kandelo-gl through the package resolver}"
if [ -n "$(find "$out" -mindepth 1 -print -quit)" ]; then
    echo "kandelo-gl: resolver output directory must start empty" >&2
    exit 1
fi

# build-archive.sh --out builds into CARGO_TARGET_DIR, remaps source and
# target paths so the bytes do not depend on where the work directory is,
# and checks that the archive defines exactly the Khronos headers' entry
# points.
archive="$work/libkandelo_gl.a"
CARGO_TARGET_DIR="$work/target" \
    bash "$repo_root/crates/kandelo-gl/build-archive.sh" --out "$archive"

mkdir -p "$out/lib"
for name in libEGL.a libGLESv2.a; do
    cp "$archive" "$out/lib/$name"
    chmod 0644 "$out/lib/$name"
done
