# Program sizes on kandelo-gl (Rust GPU slice 6, Task 2)

The design's "Library size" risk: what linking the Rust driver
(`kandelo-gl`) costs each program that moves to it, against the same
program on the old GL stack. Measured 2026-12-01 on macOS (aarch64), with
`stat` and `gzip -9` (gzip size is a proxy for what a browser transfers;
deployments may serve other encodings).

## Method

- **After:** the package outputs that `./run.sh partial shell modeset
  sdl2-demo freeciv-browser-bundle scummvm-static` published into
  `local-binaries/source-only-v1/programs/wasm32/` (modeset rev 3,
  sdl2-demo rev 3, freeciv rev 29, scummvm-static rev 5), with the
  driver at `db9d6013e2` (half-float support included).
- **Before:** old-stack builds still in the package cache
  (`~/.cache/kandelo/programs/`). They are not the immediately previous
  revisions for Freeciv and ScummVM: freeciv rev 24 and scummvm-static rev 2
  (2026-11-21) are the newest old-stack builds the cache held, and later
  revisions changed other inputs too, so those two rows bound the driver's
  cost only roughly. modeset rev 2 and sdl2-demo rev 2 are the revisions
  this task replaced.
- The grouped outputs (`*-shared.zip`) are new in slice 6 for modeset and
  sdl2-demo, so they have no before; they hold the memory-group translation
  of the same program, deflated.

## Results

| Output | Before (B) | Before gzip | After (B) | After gzip | Change (gzip) |
|---|---:|---:|---:|---:|---:|
| `modeset/modeset.wasm` | 175,734 | 70,080 | 707,413 | 284,056 | +213,976 |
| `modeset/modeset-shared.zip` | — | — | 300,939 | 301,034 | new |
| `sdl2-demo/sdl2.wasm` | 2,282,509 | 808,533 | 2,345,552 | 786,183 | −22,350 |
| `sdl2-demo/sdl2-shared.zip` | — | — | 821,562 | 803,934 | new |
| `freeciv/freeciv-sdl2.wasm` | 16,978,424 | 5,219,818 | 17,522,149 | 5,453,994 | +234,176 |
| `freeciv/freeciv-server.wasm` | 9,157,476 | 3,113,224 | 9,152,042 | 3,112,099 | −1,125 (no GL) |
| `freeciv/freeciv-client-shared.zip` | — | — | 5,713,585 | 5,624,355 | — |
| `scummvm-static/scummvm-static.wasm` | 28,704,780 | 8,177,820 | 30,065,044 | 8,581,577 | +403,757 |
| `scummvm-static/scummvm-static-shared.zip` | — | — | 8,971,670 | 8,845,630 | — |

## Reading

- The driver (GLSL front end, GLES state, EGL, the kgpu stream encoder)
  adds roughly 0.2–0.4 MB gzip to a GL program that uses a broad set of
  entry points. modeset, a small C program, grows about fourfold.
- The SDL2 playground shrinks slightly (about 22 KB gzip). Where the old
  stack's share went was not investigated.
- freeciv-server links no GL, so it is unchanged within noise.
- The Freeciv and ScummVM before rows are older revisions (see Method); the
  differences mix the driver's cost with other changes since 2026-11-21.
