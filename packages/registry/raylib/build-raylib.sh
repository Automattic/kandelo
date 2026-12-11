#!/usr/bin/env bash
#
# Build raylib for Kandelo on its SDL platform (PLATFORM_DESKTOP_SDL) and
# the OpenGL ES 3.0 graphics API (GRAPHICS_API_OPENGL_ES3), then link a
# curated set of upstream examples and the raylib-gallery launcher
# against it.
#
# SDL2 is the sdl2 package: KMSDRM on a computer's own display, Wayland
# inside a compositor. Its EGL and the GLES 3.0 calls rlgl makes directly
# (GLES3/gl3.h) are the SDK sysroot's Rust GL driver, libEGL.a and
# libGLESv2.a (crates/kandelo-gl). The examples are not patched; the
# library carries one backported upstream fix (patches/, each file says
# why).
#
# Outputs (each example is its own program, as upstream builds them):
#   $WORK/out/<example>.wasm, raylib-gallery.wasm
#   share/raylib-examples.zip   the examples' resources, by category
#                               (share/raylib/examples/<category>/resources)

set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$HERE"
kandelo_package_prepare_build_roots "$HERE" wasm32
WORK="$KANDELO_PACKAGE_WORK_DIR"
SRC="$WORK/raylib-src"
LIB_BUILD="$WORK/raylib-build"
OUT="$WORK/out"

# The resolver owns the declared work and output roots; keep the checkout
# read-only and suppress the developer-only local mirror. Nothing here
# forks: the gallery starts examples with posix_spawn.
if [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ] && [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
    export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
fi

SDL2_PREFIX="${WASM_POSIX_DEP_SDL2_DIR:?resolve raylib through cargo xtask build-deps (missing sdl2)}"
WAYLAND_PREFIX="${WASM_POSIX_DEP_LIBWAYLAND_DIR:?missing libwayland dependency}"
XKB_PREFIX="${WASM_POSIX_DEP_LIBXKBCOMMON_DIR:?missing libxkbcommon dependency}"
FFI_PREFIX="${WASM_POSIX_DEP_LIBFFI_DIR:?missing libffi dependency}"
# SDL opens libudev.so.1 at run time, and a side module takes its libc
# from the program that loads it, so every program here exports what the
# resolver's list names (docs/package-management.md, "Run-time side
# modules"). The list is checked in this shell: a failure inside the
# process substitution would not stop the build.
RUNTIME_LIBRARY_IMPORTS="${WASM_POSIX_DEP_RUNTIME_LIBRARY_IMPORTS:?resolver did not list what the sdl2 run-time libraries import}"
if [ ! -r "$RUNTIME_LIBRARY_IMPORTS" ]; then
    echo "cannot read the run-time library import list $RUNTIME_LIBRARY_IMPORTS" >&2
    exit 1
fi
mapfile -t RUNTIME_EXPORT_FLAGS < <(awk '{ print "-Wl,-u," $0; print "-Wl,--export=" $0 }' \
    "$RUNTIME_LIBRARY_IMPORTS")

source "$REPO_ROOT/sdk/activate.sh"
# raylib's top-level project() enables C and C++ (CMake's default
# languages), so CMake checks that the C++ compiler links a program,
# although raylib and its examples are C. That needs libc++, which the
# SDK sysroot does not carry: overlay the libcxx package onto this
# build's private copy of the sysroot, as espeak-ng does. The seed is
# this checkout's sysroot, never an inherited WASM_POSIX_SYSROOT, which
# the cache key does not cover. Its libEGL.a and libGLESv2.a are the Rust
# GL driver, so every GL and EGL symbol can only come from it.
WASM_POSIX_SYSROOT="$(kandelo_package_prepare_private_sysroot raylib "$REPO_ROOT/sysroot" libcxx)"
export WASM_POSIX_SYSROOT
for lib in libdrm.a libgbm.a libEGL.a libGLESv2.a; do
    if [ ! -f "$WASM_POSIX_SYSROOT/lib/$lib" ]; then
        echo "ERROR: sysroot library is missing: $WASM_POSIX_SYSROOT/lib/$lib" >&2
        echo "Run: scripts/dev-shell.sh bash scripts/build-musl.sh" >&2
        exit 1
    fi
done
if [ ! -f "$WASM_POSIX_SYSROOT/include/GLES3/gl3.h" ]; then
    echo "ERROR: the sysroot has no GLES3/gl3.h, which rlgl's ES 3.0 path includes" >&2
    exit 1
fi

kandelo_package_stage_primary_source raylib "$SRC" "$WORK"
# The patch's header states its reason and when to drop it.
patch --fuzz=0 -d "$SRC" -p1 < "$HERE/patches/0001-reset-frame-timer-on-window-reinit.patch"

# --- The library ---------------------------------------------------------
# raylib's PLATFORM=SDL finds SDL with find_package(SDL2). The sdl2 package
# installs sdl2.pc but no CMake package file, so describe the resolved
# prefix to CMake as one: the SDL2::SDL2 target raylib links publicly,
# carrying the headers. The static library records no link line; the
# programs below link SDL and what it needs explicitly.
SDL2_CMAKE_DIR="$WORK/sdl2-cmake"
mkdir -p "$SDL2_CMAKE_DIR"
cat > "$SDL2_CMAKE_DIR/SDL2Config.cmake" <<EOF
# The resolved sdl2 package (packages/registry/sdl2), for find_package.
set(SDL2_FOUND TRUE)
set(SDL2_VERSION 2.32.10)
if(NOT TARGET SDL2::SDL2)
  add_library(SDL2::SDL2 STATIC IMPORTED)
  set_target_properties(SDL2::SDL2 PROPERTIES
    IMPORTED_LOCATION "$SDL2_PREFIX/lib/libSDL2.a"
    INTERFACE_INCLUDE_DIRECTORIES "$SDL2_PREFIX/include;$SDL2_PREFIX/include/SDL2")
endif()
EOF

# Configure from scratch: CMake applies a toolchain file's *_INIT flags
# only on a tree's first configure.
rm -rf "$LIB_BUILD"
echo "==> Configuring raylib (PLATFORM=SDL, OPENGL_VERSION=ES 3.0)..."
cmake -S "$SRC" -B "$LIB_BUILD" \
    -DCMAKE_TOOLCHAIN_FILE="$REPO_ROOT/sdk/cmake/kandelo-toolchain.cmake" \
    -DCMAKE_CXX_FLAGS="-isystem $WASM_POSIX_SYSROOT/include/c++/v1" \
    -DCMAKE_CXX_STANDARD_LIBRARIES="-lc++ -lc++abi" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_INSTALL_PREFIX=/usr \
    -DBUILD_SHARED_LIBS=OFF \
    -DBUILD_EXAMPLES=OFF \
    -DPLATFORM=SDL \
    -DOPENGL_VERSION="ES 3.0" \
    -DSDL2_DIR="$SDL2_CMAKE_DIR"
# The configure must have chosen what was asked; CMake only warns when an
# override replaces a platform's suggestion.
grep -q 'GRAPHICS_API_OPENGL_ES3' "$LIB_BUILD/raylib/CMakeFiles/raylib.dir/flags.make" || {
    echo "ERROR: raylib was not configured for GRAPHICS_API_OPENGL_ES3" >&2
    exit 1
}
grep -q 'PLATFORM_DESKTOP_SDL' "$LIB_BUILD/raylib/CMakeFiles/raylib.dir/flags.make" || {
    echo "ERROR: raylib was not configured for PLATFORM_DESKTOP_SDL" >&2
    exit 1
}
cmake --build "$LIB_BUILD" --target raylib -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)"
LIBRAYLIB="$LIB_BUILD/raylib/libraylib.a"
[ -f "$LIBRAYLIB" ] || { echo "ERROR: $LIBRAYLIB was not built" >&2; exit 1; }

# --- The programs --------------------------------------------------------
PKG_LIBS="$(wasm32posix-pkg-config --libs gbm libdrm egl glesv2)"
LINK_LIBS=(
    "$LIBRAYLIB"
    -L"$SDL2_PREFIX/lib" -lSDL2
    "${RUNTIME_EXPORT_FLAGS[@]}"
    # libSDL2.a carries the Wayland backend, which calls libwayland and
    # libxkbcommon; libwayland-client marshals through libffi.
    -L"$WAYLAND_PREFIX/lib" -L"$XKB_PREFIX/lib" -L"$FFI_PREFIX/lib"
    -lwayland-client -lwayland-egl -lwayland-cursor -lxkbcommon -lffi
    $PKG_LIBS
    -lm
)

# The curated examples. Each line: name, then the files under its
# category's resources/ directory that it opens. Examples open shaders as
# resources/shaders/glsl100/...: upstream picks GLSL 330 only for
# PLATFORM_DESKTOP (desktop OpenGL), and an OpenGL ES 3.0 context runs
# GLSL ES 1.00 shaders (ES 3.0.6 §2.11.1). rlgl's own shaders are
# GLSL ES 3.00.
#
# Examples that load only a fragment shader (LoadShader(0, fs)) are left
# out: rlgl pairs it with its default vertex shader, which is GLSL ES
# 3.00 in an OpenGL ES 3.0 build, and upstream ships those fragment
# shaders as GLSL ES 1.00 only. An ES 3.0 program's shaders must share
# one language version, so the link fails and the example draws with the
# default shader instead of its effect.
EXAMPLES=(
    "core_2d_camera_platformer"
    "core_3d_camera_first_person"
    "core_3d_picking"
    "shapes_basic_shapes"
    "shapes_bouncing_ball"
    "shapes_logo_raylib_anim"
    "textures_bunnymark raybunny.png"
    "textures_particles_blending spark_flame.png"
    "text_rectangle_bounds"
    "models_animation_gpu_skinning models/gltf/greenman.glb shaders/glsl100/skinning.vs shaders/glsl100/skinning.fs"
    "models_first_person_maze cubicmap.png cubicmap_atlas.png"
    "models_heightmap_rendering heightmap.png"
    "models_loading models/obj/castle.obj models/obj/castle_diffuse.png"
    "models_loading_gltf models/gltf/robot.glb"
    "models_mesh_generation"
    "models_skybox_rendering skybox.png shaders/glsl100/skybox.vs shaders/glsl100/skybox.fs shaders/glsl100/cubemap.vs shaders/glsl100/cubemap.fs"
    "models_waving_cubes"
    "shaders_basic_lighting shaders/glsl100/lighting.vs shaders/glsl100/lighting.fs"
    "shaders_fog_rendering texel_checker.png shaders/glsl100/lighting.vs shaders/glsl100/fog.fs"
    "shaders_mesh_instancing shaders/glsl100/lighting_instancing.vs shaders/glsl100/lighting.fs"
    "shaders_rounded_rectangle shaders/glsl100/base.vs shaders/glsl100/rounded_rectangle.fs"
    "shaders_shadowmap_rendering models/robot.glb shaders/glsl100/shadowmap.vs shaders/glsl100/shadowmap.fs"
    "shaders_vertex_displacement shaders/glsl100/vertex_displacement.vs shaders/glsl100/vertex_displacement.fs"
)

mkdir -p "$OUT"
ARCHIVE_ROOT="$WORK/archive"
rm -rf "$ARCHIVE_ROOT"
EXAMPLE_NAMES=()
for entry in "${EXAMPLES[@]}"; do
    read -r -a fields <<<"$entry"
    name="${fields[0]}"
    category="${name%%_*}"
    source_dir="$SRC/examples/$category"
    echo "  CC  examples/$category/$name.c"
    wasm32posix-cc -std=gnu99 -O2 -D_DEFAULT_SOURCE \
        -I"$SRC/src" -I"$source_dir" \
        "$source_dir/$name.c" \
        "${LINK_LIBS[@]}" \
        -o "$OUT/$name.wasm"
    for resource in "${fields[@]:1}"; do
        destination="$ARCHIVE_ROOT/share/raylib/examples/$category/resources/$resource"
        mkdir -p "$(dirname "$destination")"
        cp "$source_dir/resources/$resource" "$destination"
    done
    EXAMPLE_NAMES+=("$name")
done
# Upstream's examples are zlib-licensed like the library; their
# resources carry the licenses upstream lists beside them.
for category in $(printf '%s\n' "${EXAMPLE_NAMES[@]}" | sed 's/_.*//' | sort -u); do
    for notice in "$SRC/examples/$category/resources/LICENSE.md" "$SRC/examples/$category/resources/README.md"; do
        if [ -f "$notice" ] && [ -d "$ARCHIVE_ROOT/share/raylib/examples/$category" ]; then
            cp "$notice" "$ARCHIVE_ROOT/share/raylib/examples/$category/resources/"
        fi
    done
done
mkdir -p "$ARCHIVE_ROOT/share/raylib"
cp "$SRC/LICENSE" "$ARCHIVE_ROOT/share/raylib/LICENSE"

echo "  CC  raylib-gallery.c"
wasm32posix-cc -std=gnu99 -O2 -D_DEFAULT_SOURCE -Wall -Wextra \
    -I"$SRC/src" \
    "$HERE/raylib-gallery.c" \
    "${LINK_LIBS[@]}" \
    -o "$OUT/raylib-gallery.wasm"

mkdir -p "$WORK/share"
bash "$REPO_ROOT/images/vfs/scripts/create-deterministic-zip.sh" \
    "$ARCHIVE_ROOT" "$WORK/share/raylib-examples.zip"

source "$REPO_ROOT/scripts/install-local-binary.sh"
# Every program reaches the GPU only through the Rust driver: one
# kandelo.kgpu.v2 import, no GL or EGL import, and no other module but
# registered program extensions. The check is positive, so a link that
# missed the driver fails here.
for program in raylib-gallery "${EXAMPLE_NAMES[@]}"; do
    python3 "$REPO_ROOT/scripts/check-kgpu-gl-imports.py" "$OUT/$program.wasm"
    install_local_binary raylib "$OUT/$program.wasm" "$program.wasm"
done
install_local_runtime_file raylib "$WORK/share/raylib-examples.zip" "share/raylib-examples.zip"
