#!/usr/bin/env bash
# build.sh OUT FUNCTIONS EXPORTED ADDRESSES DATA_BYTES
# Generate one library size in the new directory OUT and build it shared and
# static, with two programs.
# WHY shell: it only runs the generator and the SDK's tools.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
OUT="$1"; shift
mkdir "$OUT"
OUT="$(cd "$OUT" && pwd)"
SHARED="wasm32posix-cc -O2 -fkandelo-shared-libraries -fkandelo-link-default=shared"
STATIC="wasm32posix-cc -O2"
mkdir -p "$OUT/pic" "$OUT/static" "$OUT/link"
rustc -O -o "$OUT/generate" "$HERE/generate.rs"
"$OUT/generate" "$OUT/src" "$@"
compile() { # directory, compiler
    export DIR="$OUT/$1" COMPILER="$2"
    ls "$OUT"/src/*.c | xargs -P 12 -I{} sh -c '$COMPILER -c "$1" -o "$DIR/$(basename "$1" .c).o"' _ {}
}
instrument() { "$REPO/scripts/run-wasm-fork-instrument.sh" "$@"; }
compile pic "$SHARED"
printf '%s\n' "$OUT"/pic/*.o > "$OUT/pic.rsp"
$SHARED -shared "@$OUT/pic.rsp" -o "$OUT/link/libscale.so"
instrument --entry env.fork "$OUT/link/libscale.so" -o "$OUT/libscale.so"
# KANDELO_SHLIB_ONLY=1 leaves out the static programs, which take the fork
# instrumenter minutes at the largest size.
if [ -z "${KANDELO_SHLIB_ONLY:-}" ]; then
    compile static "$STATIC"
    "$LLVM_BIN/llvm-ar" rcs "$OUT/static/lib.a" "$OUT"/static/*.o
fi
for program in 1 2; do
    $SHARED -DPROGRAM=$program "$HERE/program.c" -L"$OUT/link" -lscale -o "$OUT/shared-$program.linked"
    instrument "$OUT/shared-$program.linked" -o "$OUT/shared-$program.wasm"
    [ -z "${KANDELO_SHLIB_ONLY:-}" ] || continue
    $STATIC -DPROGRAM=$program "$HERE/program.c" -Wl,--whole-archive "$OUT/static/lib.a" -Wl,--no-whole-archive -o "$OUT/static-$program.linked"
    instrument "$OUT/static-$program.linked" -o "$OUT/static-$program.wasm"
done
