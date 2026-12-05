#!/usr/bin/env bash
set -euo pipefail
repo_root=${KANDELO_REPO:?set KANDELO_REPO to the repository root}
work=${LDC_FACTS_WORK:-$repo_root/.scratch/ldc-facts}  # holds src/ = patched LDC 1.43.0 source
cd "$repo_root"
source sdk/activate.sh
target_flags=(-mtriple=wasm32-unknown-kandelo-musl -mattr=+atomics,+bulk-memory,+mutable-globals --wasm-enable-eh --wasm-use-legacy-eh=false)
mkdir -p "$work/runtime-build-facts/lib"
cp "$work/runtime-build/lib/libkandelo-continuation.a" "$work/runtime-build-facts/lib/"
if [[ ! -f "$work/runtime-build-facts/build.ninja" ]]; then
cmake -S "$work/src/runtime" -B "$work/runtime-build-facts" -G Ninja \
    -DCMAKE_TOOLCHAIN_FILE="$repo_root/sdk/cmake/kandelo-toolchain.cmake" \
    -DLDC_EXE_FULL="$work/ldc-build-facts/bin/ldc2" \
    -DDMDFE_MINOR_VERSION=113 -DDMDFE_PATCH_VERSION=0 \
    -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DRT_ARCHIVE_WITH_LDC=OFF \
    '-DTARGET_SYSTEM=Kandelo;UNIX;musl' \
    "-DKANDELO_CONTINUATION_LIBRARY:FILEPATH=$work/runtime-build/lib/libkandelo-continuation.a" \
    "-DD_EXTRA_FLAGS=$(IFS=';'; printf '%s' "${target_flags[*]}")"
fi
cmake --build "$work/runtime-build-facts" --target druntime-ldc phobos2-ldc --parallel 12
