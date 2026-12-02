# kgpu demo computers: slice 6 smoke and demo-spec triage (2026-12-01)

Rust GPU slice 6 Task 4 (plan `docs/plans/2026-12-01-rust-gpu-slice6-plan.md`,
ruling H0). The Freeciv, ScummVM (`scummvm-static`, ruling H7), SDL2 and
modeset computers boot as grouped programs on kgpu display machines. This
note records what the smoke proves on each engine, and what the existing
demo specs found after the first frame, which slice 7 owns.

## Setup

- Tree: branch `t3/finish-gles3-webgpu-compat` at `b34a9c7e12` and the spec
  retargets after it; stream version 22, executor interface 12.
- Image: the partial `shell` image, built with
  `./run.sh partial shell modeset sdl2-demo freeciv-browser-bundle
  scummvm-static curl unzip python-browser-bundle sysklogd` (shell revision
  114), served the way `./run.sh browser --partial` serves it, with the
  partial Library opt-in (`KANDELO_TEST_PARTIAL_LIBRARY_MANIFEST`,
  `KANDELO_TEST_MACHINE_URLS`). It supports claims about these packages on
  the base image only.
- Engines: Playwright's Firefox, WebKit and Chromium on macOS, one run at a
  time, one worker. Logs: `.context/s6t4/`.

## Smoke (`apps/browser-demos/test/kandelo-kgpu-demos.spec.ts`)

For each profile: the surface controls name the kgpu presenter; the present
count rises; the sink canvas, drawn into a 2D canvas, is not one flat color;
the memory group admits the program; one input visibly reaches it; replacing
the computer with a shell from the Library retires the GPU worker; no console
or page errors.

| Engine | modeset | sdl2 | freeciv | scummvm |
|---|---|---|---|---|
| Firefox | pass | pass | pass | pass |
| WebKit | pass | pass | pass | pass |
| Chromium | pass | pass | pass | pass |

- **Inputs.** modeset: a held drag splats dye, checked after the startup
  dye has faded (Task 4 review I2; before that fix the step passed
  without input). sdl2: Escape quits to the terminal. Freeciv: a click on
  the main menu's Options entry, aimed at its mode pixel through the
  pane's published geometry, opens the Options dialog, whose titlebar is
  checked the same way (review m2). ScummVM: the pointer moves its cursor
  and highlights the launcher's buttons. (The plan named a key opening a
  Freeciv dialog; the click is the input used.)
- **Re-run after the Task 4 review fixes (slice 6 Task 5, 2026-12-01):**
  4/4 on Firefox, WebKit and Chromium, on the rebuilt partial image. The
  first re-run failed modeset's tightened step on WebKit (no dye after a
  minute of dragging, with WebKit's pointer-lock denial toast); driving
  the drag as `kandelo-modeset.spec.ts` does (focus, keep moving while
  frames present, read a screenshot) passes. Which difference WebKit
  needed was not isolated.
- **Presents.** The presenter redraws only on change. modeset, sdl2 and
  Freeciv present at least 30 frames within 30 s of the first. ScummVM's
  idle launcher is a still scene and presents once, so it is held to
  presenting again after its input instead.
- **GPU worker retirement.** Chromium and Firefox list the nested GPU worker
  in `page.workers()`, and it is gone after the switch. WebKit lists no
  nested workers, so the smoke does not observe retirement there; Task 8's
  browser-memory probe covers it.
- **Pointer geometry.** Input maps through the mode and the rectangle the
  executor's presenter chose (stats slots 10-15). The status line names the
  program's mode (for example `1280×612 · … · kgpu` for modeset in a
  1280-wide pane).

Other checks run with this tree: `kgpu-egl-float.spec.ts` (an RGBA16F draw
keeps 2, -1, 0.5 and 3; RGBA8 clamps) passes on all three engines.
`kgpu-crossing-bench.spec.ts` on Firefox: the draw-cost and fence-latency
benches pass; the per-call bench lost its context at its setup submit with
`EPROTO` and no executor diagnostic. Slice 6 Task 5 found the cause: the
bench's timed stream held 20,001 records, over the executor's 16,384-record
cap, so planning refused it before the run. The executor now names a
refusal made before the run (`18a8ef0038`), and the bench reads the cap
from the generated `kgpu_stream.h` and stays under it (`a8cba7b05f`); the
bench passes on Firefox.

## Existing demo specs

`kandelo-modeset`, `kandelo-sdl2`, `kandelo-freeciv` and `kandelo-scummvm`,
without `@slow` cases (the freeware downloads were not run). Many Freeciv
cases are Chromium-only, which is why Chromium runs more.

| Engine | Passed | Failed | Skipped |
|---|---|---|---|
| Firefox | 6 | 3 | 34 |
| WebKit | 6 | 3 | 34 |
| Chromium | 12 | 31 | 0 |

### Fixed here (display path or this slice's change)

- `kandelo-scummvm` "the packaged GUI data reaches the guest": the computer
  runs `scummvm-static` (H7), whose GUI data is
  `/usr/share/scummvm-static/*` and whose config is
  `~/scummvm-static.ini`. The probes now name those paths, and the case
  passes on Chromium. The steel-sky process check names
  `/usr/libexec/scummvm-static` (`@slow`, not run).
- `kandelo-sdl2` "SDL's default cursor …" (Chromium only): it probed the
  kernel worker's cursor canvas and the `webgl2-gl` label. On a kgpu
  display machine the executor composites the cursor into the frame (H4).
  It now checks the `kgpu` label, no cursor canvas, and the cursor's pixels
  at the pointer in the sink canvas, and passes on Chromium.

### Slice 7 (after the first frame)

| Program | Engine | Case | Symptom |
|---|---|---|---|
| Freeciv | all three | `quit the main menu returns to the shell` (1x, 2x) | A click on Quit draws one black frame, and the client often does not exit within 20-30 s. A Chromium probe: the first client exited on 1 of 3 tries, a client relaunched from a terminal on 0 of 2. The input records injected for a quit that works and one that stalls are identical, so the click reaches the kernel. |
| Freeciv | Chromium | 11 cases whose shared setup quits the first client (`gotoMachine` in `kandelo-freeciv.spec.ts`, line 103), e.g. `overlapping mouse buttons …`, `two Freeciv clients start a game over a network session` | The setup's Quit stalls as above, so the case never starts. |
| Freeciv | Chromium | `quitting returns focus to the terminal …` (1x, 2x) | The same stall at its own quit. |
| Freeciv | Chromium | 10 cases that wait for a native panel or dialog (`waitForPanel`, line 161/200/223), e.g. `New Game shows filtered nations …`, `pointer capture beyond display edges …`, `screen resolution choices …` | The expected panel's pixels never appear after the clicks that open it. Not separated from the quit stall in their setup. |
| Freeciv | Chromium | 6 cases that start a game (`rules the` never printed), e.g. `pointer lock pans the map …`, `game cursor and unit panel remain readable`, `map navigation and orders …`, `quit an active game …` | The game never starts after the New Game clicks. |
| Freeciv | all three | rendering, seen in screenshots | The main menu's background shows vertical bands of different shade (Firefox and Chromium screenshots); not yet compared with the old stack. |
| SDL2 | WebKit | `KMS primary scanout stays opaque between shader page flips and vblank` | The translucent shader's samples are correct, but Escape after typing does not quit within 30 s. The plain Escape case passes on WebKit. |
| ScummVM | all three | `@slow` freeware cases | Not run (downloads). |

None of these stop a program before its first presented frame, so H0 leaves
them to slice 7's bring-up, which follows the design's engine order.
