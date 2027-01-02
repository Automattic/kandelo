#!/usr/bin/env bash
# build.sh OUT LIBCXX: build the C++ shared-library fixture into a new
# directory. WHY shell: it only runs the SDK's compiler and instrumenter.
set -euo pipefail
SRC="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$SRC/../../../.." && pwd)"
OUT="$1" LIBCXX="$2"
mkdir -p "$OUT/link"
CXX="wasm32-kandelo-c++ -O2 -nostdinc++ -isystem $LIBCXX/include/c++/v1 -L$LIBCXX/lib"
instrument() { "$REPO/scripts/run-wasm-fork-instrument.sh" "$@"; }

$CXX -fkandelo-shared-libraries -fkandelo-link-default=shared -shared "$SRC/shape.cpp" -Wl,-soname,libshape.so.1 -o "$OUT/link/libshape.so"
instrument --entry env.fork "$OUT/link/libshape.so" -o "$OUT/libshape.so.1"
$CXX -fPIC "$SRC/main.cpp" -L"$OUT/link" -lshape -o "$OUT/link/main.wasm"
instrument "$OUT/link/main.wasm" -o "$OUT/main.wasm"
