#!/usr/bin/env bash
# Build the loaded-library fixture into a new directory. WHY shell: it only
# runs the SDK's compiler and instrumenter, as a package's build system does.
set -euo pipefail
SRC="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$SRC/../../../.." && pwd)"
OUT="$1"
mkdir -p "$OUT/link"
instrument() { "$REPO/scripts/run-wasm-fork-instrument.sh" "$@"; }

# Table-bound libraries offer their functions through table slots, not exports.
library() { # name, extra link inputs...
    local name=$1; shift
    wasm32-kandelo-cc -shared -fPIC -O2 "$SRC/$name.c" "$@" -Wl,--kandelo-table-bound-dynsym \
        -o "$OUT/link/lib$name.so"
    instrument --entry env.fork "$OUT/link/lib$name.so" -o "$OUT/lib$name.so"
}
library counter
library user "$OUT/link/libcounter.so"
for program in opener blocks; do
    wasm32-kandelo-cc -O2 -ldl "$SRC/$program.c" -o "$OUT/link/$program.wasm"
    instrument "$OUT/link/$program.wasm" -o "$OUT/$program.wasm"
done
