#!/usr/bin/env bash
# dEQP-GLES2 and dEQP-EGL on the Rust GL driver (kandelo-gl): the
# graphics-cts source, pin check and patches, a surfaceless/pbuffer and a
# GBM platform, and libkandelo_gl.a in place of the old-stack EGL and
# GLESv2, with the SDK's libgbm and the declared libdrm for the GBM
# platform.
set -euo pipefail
package_dir="$(cd "$(dirname "$0")" && pwd)"
repo_root="$(cd "$package_dir/../../.." && pwd)"
shared_dir="$repo_root/packages/registry/graphics-cts"
source "$shared_dir/build-jobs.sh"
build_jobs="$(graphics_cts_build_jobs)"
source "$repo_root/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$package_dir"
arch="${WASM_POSIX_DEP_TARGET_ARCH:-wasm32}"
# The driver is wasm32 only (slice 2 ruling S3).
[[ "$arch" == wasm32 ]] || { echo "graphics-cts-kgpu targets wasm32 only" >&2; exit 2; }
kandelo_package_prepare_build_roots "$package_dir" "$arch"
work="$KANDELO_PACKAGE_WORK_DIR"
src="$work/upstream"
build="$work/build"
for dep in LIBCXX LIBPNG ZLIB JSONCPP; do
    key="WASM_POSIX_DEP_${dep}_DIR"
    [[ -n "${!key:-}" ]] || { echo "graphics-cts-kgpu: resolver must supply $key" >&2; exit 2; }
done

# The driver archive, built from this checkout's crates into the work
# directory. The recipe's declared inputs (build.toml) carry its sources.
gl_archive="$work/kandelo-gl/libkandelo_gl.a"
CARGO_TARGET_DIR="$work/kandelo-gl/target" \
    bash "$repo_root/crates/kandelo-gl/build-archive.sh" --out "$gl_archive"

source "$repo_root/sdk/activate.sh"
kandelo_package_stage_verified_source graphics-cts-kgpu "$src" \
    "${WASM_POSIX_DEP_SOURCE_DIR:-}" "$WASM_POSIX_DEP_SOURCE_URL" "$WASM_POSIX_DEP_SOURCE_SHA256" "$work"
# graphics-cts's pin check and root-composition step, then this package's
# composition and platform over its copies (prepare-source.py installs
# graphics-cts's own platform, which this build does not compile).
python3 "$shared_dir/prepare-source.py" "$src"
cp "$package_dir/cmake/CMakeLists.txt" "$src/CMakeLists.txt"
cp "$package_dir/src/tcuKandeloSurfacelessPlatform.cpp" "$src/framework/platform/tcuKandeloSurfacelessPlatform.cpp"
for source_patch in "$shared_dir"/patches/*.patch; do
    patch --directory "$src" -p1 --fuzz=0 --batch < "$source_patch"
done
WASM_POSIX_SYSROOT="$(kandelo_package_prepare_private_sysroot graphics-cts-kgpu "$repo_root/sysroot" libcxx libdrm)"
export WASM_POSIX_SYSROOT
# The private sysroot is this build's own copy. Removing the old-stack EGL
# and GLESv2 archives from it makes linking either one impossible, so every
# GL and EGL symbol can only come from libkandelo_gl.a.
rm -f "$WASM_POSIX_SYSROOT/lib/libEGL.a" "$WASM_POSIX_SYSROOT/lib/libGLESv2.a"
# The GBM platform's libraries, which every GBM program links
# (scripts/build-programs.sh); they are not GL libraries. libgbm is the
# SDK sysroot's. libdrm is the declared dependency's output, as in
# graphics-cts and graphics-cts-egl, so a libdrm revision re-keys this
# package (slice 5 Task 11 review M4).
gbm_archive="$WASM_POSIX_SYSROOT/lib/libgbm.a" drm_archive="$WASM_POSIX_DEP_LIBDRM_DIR/lib/libdrm.a"
for archive in "$gbm_archive" "$drm_archive"; do
    [[ -f "$archive" ]] || { echo "graphics-cts-kgpu: missing $archive" >&2; exit 2; }
done
export SOURCE_DATE_EPOCH=0 TZ=UTC LC_ALL=C
export CFLAGS="-ffile-prefix-map=$work=/usr/src/graphics-cts-kgpu"
export CXXFLAGS="-fwasm-exceptions -isystem $WASM_POSIX_SYSROOT/include/c++/v1 -ffile-prefix-map=$work=/usr/src/graphics-cts-kgpu"
cmake -S "$src" -B "$build" \
    -DCMAKE_TOOLCHAIN_FILE="$repo_root/sdk/cmake/kandelo-toolchain.cmake" \
    -DCMAKE_BUILD_TYPE=RelWithAsserts -DCMAKE_EXPORT_COMPILE_COMMANDS=ON \
    -DKANDELO_GL_ARCHIVE="$gl_archive" -DKANDELO_GBM_ARCHIVE="$gbm_archive" -DKANDELO_DRM_ARCHIVE="$drm_archive" \
    -DZLIB_LIBRARY="$WASM_POSIX_DEP_ZLIB_DIR/lib/libz.a" \
    -DZLIB_INCLUDE_DIR="$WASM_POSIX_DEP_ZLIB_DIR/include" \
    -DPNG_LIBRARY_RELEASE="$WASM_POSIX_DEP_LIBPNG_DIR/lib/libpng16.a" \
    -DPNG_PNG_INCLUDE_DIR="$WASM_POSIX_DEP_LIBPNG_DIR/include/libpng16" \
    -DJSONCPP_LIBRARY="$WASM_POSIX_DEP_JSONCPP_DIR/lib/libjsoncpp.a" \
    -DJSONCPP_INCLUDE_DIR="$WASM_POSIX_DEP_JSONCPP_DIR/include"
cmake --build "$build" --target deqp-gles2 deqp-egl --parallel "$build_jobs"
# Each linked program reaches the GPU only through the Rust driver: its
# imports are the kernel's, the C runtime's env imports, and the one
# kandelo.kgpu.v2 entry point (the driver's interface since Rust GPU slice
# 5), and no import names GL or EGL. kandelo.kgpu.v1 is refused too, as
# is any module the program-extension registry does not list.
for program in "$build/modules/gles2/deqp-gles2.wasm" "$build/modules/egl/deqp-egl.wasm"; do
python3 - "$program" "$repo_root/abi/program-extensions.json" <<'PY'
import os
import re
import sys
data = open(sys.argv[1], "rb").read()
assert data[:8] == b"\0asm\1\0\0\0", "not a wasm module"
def leb(at):
    value = shift = 0
    while True:
        byte = data[at]
        at += 1
        value |= (byte & 0x7F) << shift
        shift += 7
        if byte < 0x80:
            return value, at
def name(at):
    n, at = leb(at)
    return data[at:at + n].decode(), at + n
at, imports = 8, []
while at < len(data):
    section, at = data[at], at + 1
    size, at = leb(at)
    if section == 2:
        count, p = leb(at)
        for _ in range(count):
            module, p = name(p)
            field, p = name(p)
            kind, p = data[p], p + 1
            if kind == 0:
                _, p = leb(p)
            elif kind == 1:
                p += 1
                flags, p = leb(p)
                _, p = leb(p)
                if flags & 1:
                    _, p = leb(p)
            elif kind == 2:
                flags, p = leb(p)
                _, p = leb(p)
                if flags & 1:
                    _, p = leb(p)
            elif kind == 3:
                p += 2
            elif kind == 4:
                p += 1
                _, p = leb(p)
            else:
                raise SystemExit(f"unknown import kind {kind}")
            imports.append((module, field))
    at += size
modules = {module for module, _ in imports}
# Other registered program extensions (stat cache, stack, klog, memory
# groups) are not GPU paths and may appear as the platform adds them;
# every other kgpu version, and any unregistered module, is refused.
import json
registered = {e["module"] for e in json.load(open(sys.argv[2]))["extensions"]}
allowed = {"env", "kernel", "kandelo.kgpu.v2"} | {m for m in registered if not m.startswith("kandelo.kgpu.")}
bad = sorted(modules - allowed)
gl = sorted(f"{m}.{f}" for m, f in imports if re.search(r"(^|[._])e?gl", f, re.I) and m != "kandelo.kgpu.v2")
kgpu = sorted(f for m, f in imports if m == "kandelo.kgpu.v2")
program = os.path.basename(sys.argv[1])
if bad or gl or kgpu != ["__kandelo_kgpu_v2"]:
    raise SystemExit(f"{program} GPU imports are not the Rust driver's: modules {bad}, GL names {gl}, kgpu {kgpu}")
print(f"{program}: {len(imports)} imports; GPU only through kandelo.kgpu.v2")
PY
done
export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
source "$repo_root/scripts/install-local-binary.sh"
# As in graphics-cts: GLES2 exhausts the optional sink analysis work
# budget, so use the full fork-reachable closure.
"$repo_root/scripts/run-wasm-fork-instrument.sh" \
    "$build/modules/gles2/deqp-gles2.wasm" --no-sinks -o "$work/deqp-gles2.wasm"
WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto \
    install_local_binary graphics-cts-kgpu "$work/deqp-gles2.wasm" deqp-gles2.wasm
# EGL takes the installer's ordinary fork preparation, as graphics-cts's
# deqp-egl does.
WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto \
    install_local_binary graphics-cts-kgpu "$build/modules/egl/deqp-egl.wasm" deqp-egl.wasm

# Every upstream GLES2 asset, rooted at gles2/ for --deqp-archive-dir, in
# the same layout graphics-cts ships.
python3 - "$src/data/gles2" "$work/deqp-data.zip" <<'PY'
from pathlib import Path
import sys
import zipfile
root = Path(sys.argv[1])
with zipfile.ZipFile(sys.argv[2], "x", compression=zipfile.ZIP_DEFLATED) as archive:
    for path in sorted(root.rglob("*")):
        if path.is_symlink():
            raise SystemExit(f"unexpected upstream data symlink: {path}")
        if path.is_file():
            info = zipfile.ZipInfo("gles2/" + path.relative_to(root).as_posix(), (1980, 1, 1, 0, 0, 0))
            info.external_attr = 0o100644 << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(info, path.read_bytes())
PY
# The data output is not a program; its manifest disables fork preparation.
WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled \
    install_local_binary graphics-cts-kgpu "$work/deqp-data.zip" deqp-data.zip
