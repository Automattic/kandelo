# Binaryen source maps with inlined call stacks

Frozen Binaryen 134 output, kept to pin the format Kandelo reads and writes
(the ECMA-426 scopes proposal's `scopes` and `ranges`, 2026-11-10 shape).
Regenerate with the dev shell's `wasm-opt` (Binaryen 134); the `.wasm`
files and maps (ignoring the map's `file` member, a temporary path) must
come out byte-identical. A different result means Binaryen's output
changed: review it before updating the fixtures.

```sh
# binaryen-134-inlined.{wasm,map}: callee (util.c) inlined into caller (main.c)
wasm-opt inlined.wast -o in.wasm -osm in.map
wasm-opt in.wasm -ism in.map --inlining -o binaryen-134-inlined.wasm -osm binaryen-134-inlined.map

# binaryen-134-inlined-unnamed.map: the same without function names
wasm-opt inlined-unnamed.wast -o in.wasm -osm in.map
wasm-opt in.wasm -ism in.map --inlining -o unnamed.wasm -osm binaryen-134-inlined-unnamed.map

# binaryen-134-three-levels.{wasm,map}: c inlined into b, b into a
wasm-opt three-levels.wast --inlining -o binaryen-134-three-levels.wasm -osm binaryen-134-three-levels.map
```

Used by `src/debug_info/scopes.rs` and `tests/source_map_scopes.rs` in this
crate, and by `host/test/wasm-debug-breakpoints.test.ts` and
`host/test/wasm-stack-capture.test.ts`.
