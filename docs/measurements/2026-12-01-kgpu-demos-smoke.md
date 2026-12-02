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
- **Rerun at stream version 23, executor interface 13** (slice 6 fix
  round): tree `ce27fa3d0c`, the partial image of shell revision 115
  described under "Existing demo specs". Logs: `.context/s6fix/smoke/`.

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

The rerun at stream version 23 passed the same 4 on each engine, and the
case added in the fix round, a framebuffer Activity (Doom) started on the
modeset computer, passed on each engine too (5/5 per engine).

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

### Rerun after the master-slot fix (slice 6 fix round, 2026-12-01)

`kandelo-freeciv` and `kandelo-sdl2` without `@slow` cases, rerun after
`0173143926` (a display machine publishes its DRM master's release at
once, so the pane's owner slot no longer keeps a dead client's pid).

- Tree: `ce27fa3d0c`; stream version 23, executor interface 13.
- Image: the partial `shell` image (shell revision 115), built with
  `./run.sh partial shell modeset sdl2-demo freeciv-browser-bundle
  scummvm-static scummvm game-import curl unzip python-browser-bundle
  sysklogd fbdoom`, served and opted in as above.
- Engines as above, one at a time. Logs: `.context/s6fix/i1/`.

Many Freeciv cases are Chromium-only, which is why Chromium runs more.

| Engine | Passed | Failed | Skipped |
|---|---|---|---|
| Firefox | 3 | 2 | 34 |
| WebKit | 3 | 2 | 34 |
| Chromium | 11 | 28 | 0 |

Since the first triage (Task 4, before the fix) the shared setup's Quit
works on every engine, so the 11 Chromium cases that never started now
run: the network-session game, the local server child, overlapping mouse
buttons, menu music and the 1x "quitting returns focus" case pass. SDL2's
WebKit "Escape after typing" case passes too (3/3 SDL2 cases on every
engine where they run).

**What the remaining failures are.** The spec aims its clicks and pixel
samples at Freeciv's mode pixels scaled across the whole canvas
(`nativePosition`, `waitForPanel` and the positions built from the
canvas's bounding box). On the old stack the canvas was the mode. On a
kgpu display machine the canvas shows the GPU worker's display-sized frame
with the mode letterboxed inside, at the rectangle Rust publishes
(`data-kms-geometry`, stats slots 10-15). The density blocks use a
1440 x 1000 viewport, where the frame is 960 x 594 with the 960 x 540
mode 27 rows down, so every aim lands up to 35 CSS pixels off. A
diagnostic (`.context/s6fix/zz-s6fix-quit-diag.spec.ts`, not committed)
ran the main-menu Quit both ways on all three engines:

| Engine | The spec's Quit click (y 838) | Client after it (`/proc` scan) | Quit aimed through the geometry (y 803) | Client after it |
|---|---|---|---|---|
| Firefox | misses Quit; Terminal not shown | running | quits; Terminal shown | exited |
| WebKit | misses Quit; Terminal not shown | running | quits; Terminal shown | exited |
| Chromium | misses Quit; Terminal not shown | running | quits; Terminal shown | exited |

At the default viewport the pane is close to 16:9, nothing is
letterboxed, and the same Quit exits the client 5 of 5 times on Firefox.
So the "quit stall" recorded before was the stale owner slot (fixed) plus
this aim; no stall of the client itself remains in these runs.

### Fixed here (display path or this slice's change)

- `kandelo-scummvm` "the packaged GUI data reaches the guest": the computer
  runs `scummvm-static` (H7), whose GUI data is
  `/usr/share/scummvm-static/*` and whose config is
  `~/scummvm-static.ini`. The probes now name those paths, and the case
  passes on Chromium. The steel-sky process check names
  `/usr/libexec/scummvm-static`.
- `kandelo-sdl2` "SDL's default cursor …" (Chromium only): it probed the
  kernel worker's cursor canvas and the `webgl2-gl` label. On a kgpu
  display machine the executor composites the cursor into the frame (H4).
  It now checks the `kgpu` label, no cursor canvas, and the cursor's pixels
  at the pointer in the sink canvas, and passes on Chromium.
- The stale DRM-master slot (`0173143926`, Task 8): the shared setup's
  Quit and the WebKit SDL2 Escape case, above.

### ScummVM's freeware dock path (slice 6 review I4)

`kandelo-scummvm` "a freeware menu entry fetches its game and starts it"
(`@slow`, Mystery House, 59 KB): the dock's grouped-terminal guard, the
grouped after-exit shell, `scummvm-static-play`'s download, digest check
and unzip, and the restart of `scummvm-static` on the game, which then
presents more than 20 new frames. Firefox 1/1 (37 s), Chromium 1/1
(27 s), WebKit 1/1 (38 s), on the partial image above
(`.context/s6fix/i4-mystery-*.log`). The other freeware games were not
run.

### Slice 7 (after the first frame)

Every row below is after the first presented frame. None stops a program
before it, so H0 leaves them to slice 7. "Client" says whether the
Freeciv client process was running after the step (`/proc` scan).

| Program | Engine | Case | Symptom | Client |
|---|---|---|---|---|
| Freeciv (spec) | all three | `quit the main menu returns to the shell` (1x, 2x); Chromium also `quit an active game …` (1x, 2x) and `quitting returns focus …` (2x) | The spec's Quit click lands below Quit on the letterboxed frame (above); the Terminal is never shown. Aimed through `data-kms-geometry`, Quit exits the client on every engine. | Running after the spec's click; exited after an aimed click |
| Freeciv (spec) | Chromium | 9 cases at each density that wait for a native panel or for a game to start, e.g. `New Game shows filtered nations …`, `pointer capture beyond display edges …`, `pointer lock pans the map …`, `map navigation and orders …`, `game cursor and unit panel …`, `cursor rendering reuses the scene texture`, `font settings accept typed digits`, `screen resolution choices …`; plus `fresh profile uses CSS resolution …` at 1x | The expected panel's pixels never appear, or `rules the` is never printed, after clicks aimed the same way. Consistent with the aim above, but each case was not checked separately. | Running (not a quit) |
| Freeciv (spec) | Chromium | `cursor pixels and menu targets stay aligned as the viewport fits down and up` (1x, 2x) | It requires the canvas's box to fit the mode's aspect (line 681). On a kgpu display machine the canvas is the display and the mode is letterboxed inside it. | Running (not a quit) |
| Freeciv | all three | rendering, seen in screenshots | The main menu's background shows vertical bands of different shade (Firefox and Chromium screenshots in both runs); not yet compared with the old stack. | Running |

The first three rows are one spec retarget: aim and sample through the
published geometry, as `kandelo-kgpu-demos.spec.ts` does
(`kmsModePixelToClient`), and drop the canvas-fit expectation. That is a
display-path retarget the Global constraints allow. It touches about 200
coordinate sites in the spec, so this round records it rather than
making it; the remaining Chromium cases can only be triaged after it.
