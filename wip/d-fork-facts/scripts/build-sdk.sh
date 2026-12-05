#!/usr/bin/env bash
# Scratch D SDK build from $LDC_FACTS_WORK/src (develop patches,
# plus local facts work). macOS host: CTFE real-precision probe skipped;
# development/measurement use only (see sdk/d/README.md).
set -euo pipefail
repo_root=${KANDELO_REPO:?set KANDELO_REPO to the repository root}
work=${LDC_FACTS_WORK:-$repo_root/.scratch/ldc-facts}  # holds src/ = patched LDC 1.43.0 source
llvm_prefix=${D_LLVM_PREFIX:?set D_LLVM_PREFIX to the D compiler LLVM install}
bootstrap=${LDC_BOOTSTRAP_LDMD2:?set LDC_BOOTSTRAP_LDMD2 to a host ldmd2 (LDC 1.43.0)}
cd "$repo_root"
source sdk/activate.sh
jobs=12
if [[ ! -f "$work/ldc-build/build.ninja" ]]; then
cmake -S "$work/src" -B "$work/ldc-build" -G Ninja \
    -DCMAKE_BUILD_TYPE=Release -DD_COMPILER="$bootstrap" \
    -DLLVM_CONFIG="$llvm_prefix/bin/llvm-config" \
    -DLDC_BUILD_RUNTIME=OFF -DLDC_ENABLE_PLUGINS=OFF -DLDC_INSTALL_LTOPLUGIN=OFF
fi
cmake --build "$work/ldc-build" --target ldc2 ldmd2 --parallel "$jobs"
[[ "${SKIP_RUNTIME:-}" == 1 ]] && exit 0
target_flags=(-mtriple=wasm32-unknown-kandelo-musl -mattr=+atomics,+bulk-memory,+mutable-globals --wasm-enable-eh --wasm-use-legacy-eh=false)
continuation="$repo_root/sdk/kandelo/continuation"
continuation_library="$work/runtime-build/lib/libkandelo-continuation.a"
mkdir -p "$(dirname "$continuation_library")"
wasm32posix-cc -O2 -pthread -fno-lto -c "$continuation/continuation.c" -o "$work/continuation.o"
wasm32posix-cc -O2 -pthread -fno-lto -c "$continuation/link.c" -o "$work/continuation-link.o"
wasm32posix-ar rcs "$continuation_library" "$work/continuation.o" "$work/continuation-link.o"
if [[ ! -f "$work/runtime-build/build.ninja" ]]; then
cmake -S "$work/src/runtime" -B "$work/runtime-build" -G Ninja \
    -DCMAKE_TOOLCHAIN_FILE="$repo_root/sdk/cmake/kandelo-toolchain.cmake" \
    -DLDC_EXE_FULL="$work/ldc-build/bin/ldc2" \
    -DDMDFE_MINOR_VERSION=113 -DDMDFE_PATCH_VERSION=0 \
    -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DRT_ARCHIVE_WITH_LDC=OFF \
    '-DTARGET_SYSTEM=Kandelo;UNIX;musl' \
    "-DKANDELO_CONTINUATION_LIBRARY:FILEPATH=$continuation_library" \
    "-DD_EXTRA_FLAGS=$(IFS=';'; printf '%s' "${target_flags[*]}")"
fi
cmake --build "$work/runtime-build" --target druntime-ldc phobos2-ldc --parallel "$jobs"
ln -sfn "$work/src" "$work/release-src"
echo "SDK ready: $work"
