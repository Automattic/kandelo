#!/usr/bin/env bash
set -euo pipefail
# WHY: grouped side modules are currently unsupported. Use upstream static
# engines while retaining the ordinary package's complete engine selection.
SCUMMVM_RECIPE_DIR="$(cd "$(dirname "$0")" && pwd)"
SCUMMVM_STATIC_ENGINES=1
REPO_ROOT="$(cd "$SCUMMVM_RECIPE_DIR/../../.." && pwd)"

# The engine's GL is the Rust driver, kandelo-gl (Rust GPU slice 6, rulings
# H1 and H7): its -lEGL -lGLESv2 must reach only the kandelo-gl package's
# archives. build-scummvm.sh is the plugin scummvm package's recipe too, and
# must not change, so the driver comes in here, through the sysroot it
# already honors: WASM_POSIX_SYSROOT names the helper's private sysroot,
# which build-scummvm.sh then takes as the seed of its own (with libcxx
# overlaid). A seed must lie outside the work root that recipe projects
# into, so the work root is split: gl/ holds the driver's sysroot and
# build/ is build-scummvm.sh's work root.
: "${WASM_POSIX_DEP_WORK_DIR:?resolve scummvm-static through the package resolver}"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/package-build-roots.sh"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/kandelo-gl-sysroot.sh"
scummvm_static_work="$WASM_POSIX_DEP_WORK_DIR"
mkdir "$scummvm_static_work/gl" "$scummvm_static_work/build"
WASM_POSIX_DEP_WORK_DIR="$scummvm_static_work/gl" kandelo_package_use_kandelo_gl scummvm-static
export WASM_POSIX_DEP_WORK_DIR="$scummvm_static_work/build"

# shellcheck source=/dev/null
source "$SCUMMVM_RECIPE_DIR/../scummvm/build-scummvm.sh"

# The engine reaches the GPU only through the Rust driver: one
# kandelo.kgpu.v2 import, no GL or EGL import, and no other module but
# registered program extensions (ruling H1). A refusal fails the build, so
# the resolver discards the staged output.
python3 "$REPO_ROOT/scripts/check-kgpu-gl-imports.py" "$WASM_POSIX_DEP_OUT_DIR/scummvm-static.wasm"
