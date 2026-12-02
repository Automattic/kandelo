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

## Cage and Sway (Rust GPU slice 7, Task 2)

Measured 2026-12-02 the same way. **After:** cage rev 5 and sway rev 5,
published by `./run.sh partial shell … cage sway swaybg foot …` with the
driver after slice 7 Task 1 (`099b9ce2a4`). **Before:** the newest cage
rev 4 and sway rev 4 builds in the package cache
(`~/.cache/kandelo/source-only/source-only-v1/compiled/programs/`), the
old-stack links this task replaced. wlroots is the same build in both (its
cache key did not change), so the difference is the driver against the old
stack's EGL and GLESv2 archives.

| Output | Before (B) | Before gzip | After (B) | After gzip | Change (gzip) |
|---|---:|---:|---:|---:|---:|
| `cage/cage.wasm` | 2,305,083 | 749,767 | 2,927,846 | 991,769 | +242,002 |
| `cage/cage-shared.zip` | 787,080 | 770,398 | 1,038,224 | 1,021,195 | +250,797 |
| `sway/sway.wasm` | 12,310,461 | 4,244,307 | 13,230,668 | 4,572,982 | +328,675 |
| `sway/sway-shared.zip` | 4,441,306 | 4,395,151 | 4,785,580 | 4,738,659 | +343,508 |

swaymsg, swaybar and swaynag link no GL and were not measured.
