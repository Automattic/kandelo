#!/usr/bin/env bash
# dEQP-GLES2, dEQP-GLES3 and dEQP-EGL on the Rust GL driver: the pinned VK-GL-CTS
# source, its pin check and patches, a surfaceless/pbuffer and a GBM
# platform, linked
# against the SDK sysroot's libEGL.a and libGLESv2.a (the Rust driver), with
# the SDK's libgbm and the declared libdrm for the GBM platform.
set -euo pipefail
package_dir="$(cd "$(dirname "$0")" && pwd)"
repo_root="$(cd "$package_dir/../../.." && pwd)"
source "$package_dir/build-jobs.sh"
build_jobs="$(graphics_cts_build_jobs)"
source "$repo_root/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$package_dir"
arch="${WASM_POSIX_DEP_TARGET_ARCH:-wasm32}"
# The driver is wasm32 only (slice 2 ruling S3).
[[ "$arch" == wasm32 ]] || { echo "graphics-cts targets wasm32 only" >&2; exit 2; }
kandelo_package_prepare_build_roots "$package_dir" "$arch"
work="$KANDELO_PACKAGE_WORK_DIR"
src="$work/upstream"
build="$work/build"
for dep in LIBCXX LIBPNG ZLIB JSONCPP; do
    key="WASM_POSIX_DEP_${dep}_DIR"
    [[ -n "${!key:-}" ]] || { echo "graphics-cts: resolver must supply $key" >&2; exit 2; }
done

source "$repo_root/sdk/activate.sh"
kandelo_package_stage_verified_source graphics-cts "$src" \
    "${WASM_POSIX_DEP_SOURCE_DIR:-}" "$WASM_POSIX_DEP_SOURCE_URL" "$WASM_POSIX_DEP_SOURCE_SHA256" "$work"
# The pin check, then this package's root composition and platform
# (prepare-source.py), then the patches.
python3 "$package_dir/prepare-source.py" "$src"
for source_patch in "$package_dir"/patches/*.patch; do
    patch --directory "$src" -p1 --fuzz=0 --batch < "$source_patch"
done
# The private sysroot is this build's own copy of the SDK sysroot with
# libcxx and libdrm overlaid. Its libEGL.a and libGLESv2.a are the Rust GL driver
# (crates/kandelo-gl; Rust GPU slice 8, ruling F16), so every GL and EGL
# symbol can only come from it. The seed is this checkout's sysroot, never
# an inherited WASM_POSIX_SYSROOT, which the cache key does not cover.
WASM_POSIX_SYSROOT="$(kandelo_package_prepare_private_sysroot graphics-cts "$repo_root/sysroot" libcxx libdrm)"
export WASM_POSIX_SYSROOT
# The GBM platform's libraries, which every GBM program links
# (scripts/build-programs.sh); they are not GL libraries. libgbm is the
# SDK sysroot's. libdrm is the declared dependency's output, so a libdrm
# revision re-keys this package (slice 5 Task 11 review M4).
gbm_archive="$WASM_POSIX_SYSROOT/lib/libgbm.a" drm_archive="$WASM_POSIX_DEP_LIBDRM_DIR/lib/libdrm.a"
for archive in "$gbm_archive" "$drm_archive"; do
    [[ -f "$archive" ]] || { echo "graphics-cts: missing $archive" >&2; exit 2; }
done
export SOURCE_DATE_EPOCH=0 TZ=UTC LC_ALL=C
export CFLAGS="-ffile-prefix-map=$work=/usr/src/graphics-cts"
export CXXFLAGS="-fwasm-exceptions -isystem $WASM_POSIX_SYSROOT/include/c++/v1 -ffile-prefix-map=$work=/usr/src/graphics-cts"
cmake -S "$src" -B "$build" \
    -DCMAKE_TOOLCHAIN_FILE="$repo_root/sdk/cmake/kandelo-toolchain.cmake" \
    -DCMAKE_BUILD_TYPE=RelWithAsserts -DCMAKE_EXPORT_COMPILE_COMMANDS=ON \
    -DKANDELO_GBM_ARCHIVE="$gbm_archive" -DKANDELO_DRM_ARCHIVE="$drm_archive" \
    -DZLIB_LIBRARY="$WASM_POSIX_DEP_ZLIB_DIR/lib/libz.a" \
    -DZLIB_INCLUDE_DIR="$WASM_POSIX_DEP_ZLIB_DIR/include" \
    -DPNG_LIBRARY_RELEASE="$WASM_POSIX_DEP_LIBPNG_DIR/lib/libpng16.a" \
    -DPNG_PNG_INCLUDE_DIR="$WASM_POSIX_DEP_LIBPNG_DIR/include/libpng16" \
    -DJSONCPP_LIBRARY="$WASM_POSIX_DEP_JSONCPP_DIR/lib/libjsoncpp.a" \
    -DJSONCPP_INCLUDE_DIR="$WASM_POSIX_DEP_JSONCPP_DIR/include"
cmake --build "$build" --target deqp-gles2 deqp-gles3 deqp-egl --parallel "$build_jobs"
# Each linked program reaches the GPU only through the Rust driver: its one
# kgpu import is kandelo.kgpu.v2's entry point, no import names GL or EGL,
# and any other module is a registered program extension that is not a
# kgpu version (scripts/check-kgpu-gl-imports.py, ruling H1).
for program in "$build/modules/gles2/deqp-gles2.wasm" "$build/modules/gles3/deqp-gles3.wasm" \
    "$build/modules/egl/deqp-egl.wasm"; do
    python3 "$repo_root/scripts/check-kgpu-gl-imports.py" "$program"
done
export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
source "$repo_root/scripts/install-local-binary.sh"
# GLES2 exhausts the optional sink analysis work budget, and GLES3 is the
# same framework with more cases, so both use the full fork-reachable
# closure.
for module in gles2 gles3; do
    "$repo_root/scripts/run-wasm-fork-instrument.sh" \
        "$build/modules/$module/deqp-$module.wasm" --no-sinks -o "$work/deqp-$module.wasm"
    WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto \
        install_local_binary graphics-cts "$work/deqp-$module.wasm" "deqp-$module.wasm"
done
# EGL takes the installer's ordinary fork preparation.
WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto \
    install_local_binary graphics-cts "$build/modules/egl/deqp-egl.wasm" deqp-egl.wasm

# Every upstream GLES2 and GLES3 asset, at the archive paths each module's
# add_data_dir gives it, for --deqp-archive-dir. GLES3 also reads the
# GraphicsFuzz shaders upstream keeps outside data/.
python3 - "$work/deqp-data.zip" \
    "$src/data/gles2" gles2 \
    "$src/data/gles3/data" gles3/data \
    "$src/data/gles3/shaders" gles3/shaders \
    "$src/external/graphicsfuzz/data/gles3/graphicsfuzz" gles3/graphicsfuzz <<'PY'
from pathlib import Path
import sys
import zipfile
trees = list(zip(sys.argv[2::2], sys.argv[3::2]))
with zipfile.ZipFile(sys.argv[1], "x", compression=zipfile.ZIP_DEFLATED) as archive:
    for tree, prefix in trees:
        root = Path(tree)
        for path in sorted(root.rglob("*")):
            if path.is_symlink():
                raise SystemExit(f"unexpected upstream data symlink: {path}")
            if not path.is_file():
                continue
            info = zipfile.ZipInfo(prefix + "/" + path.relative_to(root).as_posix(), (1980, 1, 1, 0, 0, 0))
            info.external_attr = 0o100644 << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(info, path.read_bytes())
PY
# The data output is not a program; its manifest disables fork preparation.
WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled \
    install_local_binary graphics-cts "$work/deqp-data.zip" deqp-data.zip
