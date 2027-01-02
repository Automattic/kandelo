#!/usr/bin/env bash
# Build Clang's profiling runtime for programs built inside Kandelo.
#
# WHY shell: it runs the C and C++ compilers on LLVM's sources, as the other
# libraries' recipes do.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/sdk/activate.sh"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
WORK="$KANDELO_PACKAGE_WORK_DIR"
OUT="$KANDELO_PACKAGE_OUT_DIR"

SRC="$WORK/llvm-project"
kandelo_package_stage_primary_source clang-profile-runtime "$SRC" "$WORK"
RT="$SRC/compiler-rt"
mkdir -p "$WORK/objects" "$OUT/lib"

# The COMPILER_RT_HAS_* settings are what LLVM's CMake checks find on Kandelo.
# -fPIC lets one archive serve programs and shared libraries. Each module gets
# a hidden copy of its own, so each writes its own counts.
flags=(
  -O2 -fPIC -fno-builtin -fomit-frame-pointer -fvisibility=hidden
  -DCOMPILER_RT_HAS_UNAME=1 -DCOMPILER_RT_HAS_FCNTL_LCK=1 -DCOMPILER_RT_HAS_ATOMICS=1
  -I"$RT/lib/profile" -I"$RT/include" -I"$RT/lib"
  "-ffile-prefix-map=$WORK=/kandelo-build/clang-profile-runtime"
)
# Files for other systems hold no code here: their own #ifdefs empty them.
for file in "$RT"/lib/profile/*.c "$RT"/lib/profile/*.cpp; do
  name="$(basename "$file")"
  case "$name" in
    *ROCm*) continue ;; # for GPUs
    WindowsMMap.c) continue ;;
    *.cpp) wasm32-kandelo-c++ "${flags[@]}" -fno-exceptions -fno-rtti -c "$file" -o "$WORK/objects/$name.o" ;;
    *) wasm32-kandelo-cc "${flags[@]}" -c "$file" -o "$WORK/objects/$name.o" ;;
  esac
done
wasm32-kandelo-ar crs "$OUT/lib/libclang_rt.profile.a" "$WORK"/objects/*.o
