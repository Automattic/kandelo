#!/usr/bin/env bash
# Self-judging reproduction: clang's
# __builtin_wasm_test_function_pointer_signature emits an invalid module for
# wasm64. The backend wraps the 64-bit function pointer to i32 before
# table.get, but the indirect function table of a wasm64 module has 64-bit
# indices, so table.get needs an i64.
#
# Controls: the same source for wasm32, and a wasm64 call through the same
# pointer (call_indirect, which gets this right).
#
# Usage (from any directory): bash run.sh
# CLANG, WASM_LD and NODE select the tools (default: on PATH).
# The last line is REPRO-VERDICT {"verdict": ..., "details": ...}.
set -u
clang="${CLANG:-clang}"
wasm_ld="${WASM_LD:-wasm-ld}"
node="${NODE:-node}"

verdict() {
  local details="$2"
  details="${details//\\/\\\\}"
  details="${details//\"/\\\"}"
  details="${details//$'\n'/\\n}"
  printf 'REPRO-VERDICT {"verdict": "%s", "details": "%s"}\n' "$1" "$details"
  exit 0
}

version="$("$clang" --version 2>/dev/null | head -n 1)"
[ -n "$version" ] || verdict inconclusive "cannot run $clang"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"
cat > test.c <<'C'
typedef int (*fn)(int);
int run(fn f) { return __builtin_wasm_test_function_pointer_signature(f); }
C
printf 'typedef int (*fn)(int);\nint run(fn f) { return f(1); }\n' > call.c

# Prints valid, or the engine's reason.
build() {
  # NIX_HARDENING_ENABLE: a Nix-wrapped clang adds host hardening flags that
  # the wasm targets reject. It has no effect on other clangs.
  NIX_HARDENING_ENABLE= "$clang" --target="$1-unknown-unknown" -mgc -O2 -c "$2.c" -o "$1-$2.o" 2>/dev/null ||
    { echo compile-failed; return; }
  "$wasm_ld" "-m$1" --no-entry --export=run "$1-$2.o" -o "$1-$2.wasm" >/dev/null 2>&1 ||
    { echo link-failed; return; }
  "$node" -e 'try { new WebAssembly.Module(require("fs").readFileSync(process.argv[1])); console.log("valid") } catch (e) { console.log(e.message) }' "$1-$2.wasm"
}

test32="$(build wasm32 test)"
call64="$(build wasm64 call)"
test64="$(build wasm64 test)"
if [ "$test32" != valid ] || [ "$call64" != valid ]; then
  verdict inconclusive "$version: controls failed (wasm32 test: $test32; wasm64 call: $call64)"
fi
case "$test64" in
  valid) verdict not-reproduced "$version: the wasm64 signature test is a valid module" ;;
  *table.get*) verdict reproduced "$version: $test64; controls valid" ;;
  *) verdict inconclusive "$version: unexpected result: $test64" ;;
esac
