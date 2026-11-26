#!/bin/bash
# Runs inside Kandelo (build.sh, step 2). The guest ldc2 evaluates
# compile-time `real` arithmetic in the target's binary128, so it checks
# that first, then builds the DRuntime and Phobos the toolchain ships.
set -euo pipefail
cd /build
flags=(-mtriple=wasm32-unknown-kandelo-musl -mattr=+atomics,+bulk-memory,+mutable-globals
    --wasm-enable-eh --wasm-use-legacy-eh=false)
/build/bin/ldc2 -conf= -o- "${flags[@]}" -I=/build/runtime/druntime/src -I=/build/import \
    /build/quad_precision.d
echo "binary128 compile-time evaluation verified"
cmake -S /build/runtime -B /build/runtime-build -G Ninja \
    -DCMAKE_TOOLCHAIN_FILE=/build/cmake/kandelo-toolchain.cmake \
    -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DRT_ARCHIVE_WITH_LDC=OFF \
    -DLDC_EXE_FULL=/build/bin/ldc2 -DDMDFE_MINOR_VERSION=113 -DDMDFE_PATCH_VERSION=0 \
    '-DTARGET_SYSTEM=Kandelo;UNIX;musl' \
    -DKANDELO_CONTINUATION_LIBRARY:FILEPATH=/build/libkandelo-continuation.a \
    "-DD_EXTRA_FLAGS=$(IFS=';'; printf '%s' "${flags[*]}")"
cmake --build /build/runtime-build --target druntime-ldc phobos2-ldc --parallel "${KANDELO_D_BUILD_JOBS:-4}"
