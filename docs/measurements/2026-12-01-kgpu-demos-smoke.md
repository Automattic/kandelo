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
So the failure first recorded here as a client that did not quit was the
stale owner slot (fixed) plus this aim; the client itself does quit.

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
| Freeciv (spec) | Chromium | 10 cases at each density (9 in this table before the Task 9 count) that wait for a native panel or for a game to start, e.g. `New Game shows filtered nations …`, `pointer capture beyond display edges …`, `pointer lock pans the map …`, `map navigation and orders …`, `game cursor and unit panel …`, `cursor rendering reuses the scene texture`, `font settings accept typed digits`, `screen resolution choices …`; plus `fresh profile uses CSS resolution …` at 1x | The expected panel's pixels never appear, or `rules the` is never printed, after clicks aimed the same way. Consistent with the aim above, but each case was not checked separately. | Running (not a quit) |
| Freeciv (spec) | Chromium | `cursor pixels and menu targets stay aligned as the viewport fits down and up` (1x, 2x) | It requires the canvas's box to fit the mode's aspect (line 681). On a kgpu display machine the canvas is the display and the mode is letterboxed inside it. | Running (not a quit) |
| Freeciv | all three | rendering, seen in screenshots | The main menu's background shows vertical bands of different shade (Firefox and Chromium screenshots in both runs); not yet compared with the old stack. Slice 7 Task 5: Freeciv's own art, below. | Running |

The first three rows are one spec retarget: aim and sample through the
published geometry, as `kandelo-kgpu-demos.spec.ts` does
(`kmsModePixelToClient`), and drop the canvas-fit expectation. That is a
display-path retarget the Global constraints allow. It touches about 200
coordinate sites in the spec, so this round records it rather than
making it; the remaining Chromium cases can only be triaged after it.

## Slice 6 Task 9: the canonical products (2026-12-02)

Tree `02c328e030` for the first round, then `d778e40c50` (the terminal
ruling below) and its rebuild for the reruns; the full shell image and
browser products (`./run.sh build-browser`), not a partial image.
Playwright headless Firefox 155.0, WebKit 26.6 and Chromium
153.0.8010.12, one run at a time, one worker. Logs: `.context/s6t9/pw/`
(first round), `.context/s6t9/pw2/` and `pw3/` (reruns).

| Check | Firefox | WebKit | Chromium |
|---|---|---|---|
| Smoke (`kandelo-kgpu-demos.spec.ts`), both rounds | 5/5 | 5/5 | 5/5 |
| Every `kgpu-*.spec.ts` (11 files, 21 tests), after the rebuild | 21/21 | 21/21 | 21/21 |
| `activity-launcher.spec.ts` (retargeted, below) | 6/6 | 6/6 | 6/6 |
| ScummVM `Beneath a Steel Sky` (`@slow`), after the ruling | 1/1 | 1/1 | 1/1 |
| `kandelo-scummvm.spec.ts` without `@slow`, after the ruling | 3/3 | – | – |
| Four demo specs, first round (`@slow` included) | 9 pass / 3 fail / 34 skip | 9 / 3 / 34 | 16 pass / 30 fail |
| `kandelo-freeciv.spec.ts`, after the ruling | 1 pass / 2 fail / 33 skip | 1 / 2 / 33 | 7 pass / 29 fail |

**Every demo-spec failure against the slice 7 table.** The Firefox and
WebKit Freeciv failures are the two `quit the main menu` cases (row 1).
In both Chromium rounds the Freeciv failures include the same 28 cases,
by name, as the fix round's rerun: 5 quit cases (row 1), 20 panel and game-start cases, 10 at
each density, and `fresh profile uses CSS resolution` at 1x (row 2; the
fix round's table said 9 at each density, and both runs count 10), and
the canvas-fit case at 1x and 2x (row 3). Three other failures were new:

- **`Beneath a Steel Sky from the freeware menu …` (all three engines,
  first round).** The game downloaded and `scummvm-static` took the
  display; the spec's probe then ran `find` in a new terminal tab, which
  failed with `Exec format error`. H6 had made every terminal of a
  display machine grouped, and a grouped terminal can exec only programs
  with a grouped output (`findutils` has none). The maintainer ruled
  (2026-12-02) that every terminal is ordinary, including the one a user
  lands in after the machine's command exits, and that the command and
  the dock actions start grouped in their own right. A first version
  (`d778e40c50`, only the machine terminal grouped) made the case pass on
  all three engines; the final one (`startMachineProgram`) is checked by
  the reruns under "After the ordinary-terminal change".
  `kandelo-freeciv.spec.ts`'s setup relaunched the client by typing
  `/usr/bin/freeciv` in such a second terminal; it now asks for a grouped
  display terminal with `kandelo-page-terminal --display=kms`, as the
  driver's diagnostic tells a user to.
- **`Freeciv at 1x display density › quitting returns focus …`
  (Chromium, rerun after the ruling).** It passed in the first round. In
  the rerun the client quit, the shell took the keyboard, and
  `/usr/bin/freeciv` typed in the machine's own (grouped) terminal
  started a new client that presented; the second Quit click then missed
  and the client kept running (its status line named a 960x594 mode).
  This is row 1's aim, now met at 1x as well; it was not rerun.
- **`local Freeciv peer routing › two Freeciv clients start a game over a
  network session` (Chromium, first round).** The game session worked
  (the host printed "Bob has connected from 10.89.0.2"); the spec's check
  that the browser's selected ICE pair is loopback failed within 15 s.
  The recorded stats show a mixed pair (host 192.168.1.242 to joiner
  127.0.0.1); this machine has Wi-Fi, Tailscale and two IPv6 interfaces.
  No kgpu code is on that path. In the Chromium rerun after the ruling it
  passed, so it did not repeat.

**The shared desktop on WebKit.** `shell-shared-desktop.check.ts` ›
`normal shell image boots grouped Sway, accepts input and reloads
ordinary files` failed once in the first round: after `page.reload()` the
temporary computer failed to boot 90 ms in with `NotFoundError: The object
can not be found here.` (WebKit's error for a missing OPFS entry). That
run kept no trace. Four reruns on WebKit (one with `--trace on`, three
with `--repeat-each 3`) passed, so which lookup failed is not known. Sway
is not a display machine and no slice 6 code is on that boot path. The
desktop checks marked `test.fail()` (Open decision 1) failed as expected
on every engine where they run, each because the program never drew.

**Step 6: a Playwright-driven pass, no person at the page.** The plan's
manual check was run as a Playwright script
(`.scratch/s6t9/zz-s6t9-manual.spec.ts`, not committed) through the shared
silent fixture: open the modeset computer, then switch to the SDL2,
Freeciv and ScummVM computers through the Library in the same page; on
each, a minute of input on Firefox and 20 s on WebKit and Chromium
(drags on modeset, typing in SDL2's editor, pointer movement over
Freeciv's and ScummVM's menus, no clicks), a screenshot after the input
and one two seconds into each switch. It first ran against the server
`./run.sh browser --port 5491` started, after its prepare step, but the
page's dependency modules failed to load
(`NS_ERROR_CORRUPTED_CONTENT` on `node_modules/.vite/deps/*.js`), and
that server logged "Re-optimizing dependencies because vite config has
changed": most likely the Vite server Playwright starts in the same app
directory rewrote those modules for its own configuration (not
confirmed). The pass that counts therefore
used the Vite dev server Playwright starts, which runs the same `npx vite`
over the same source-only products `./run.sh browser` serves.

| Engine | modeset presents | SDL2 | Freeciv | ScummVM | Device-state banner | Page errors |
|---|---|---|---|---|---|---|
| Firefox | 12 to 3,585 | 1 to 3,496 | 1 to 3,522 | 2 to 1,047 | none | none |
| WebKit | 4 to 1,191 | 1 to 1,115 | 1 to 1,221 | 2 to 302 | none (WebKit's pointer-lock denial toast on each) | none |
| Chromium | 16 to 1,223 | 1 to 1,133 | 1 to 1,199 | 2 to 346 | none | none |

The screenshots (`.context/s6t9/manual/`) show the fluid with dye, the
playground's editor and shader, Freeciv's main menu with the shade bands
of the slice 7 table, and ScummVM's launcher with its cursor; each switch
shot shows the next computer's boot log. Every computer's status line
named the kgpu presenter. SDL2 exited at the Escape the script sends to
release pointer lock before switching, which is the program's own Escape
handling.

### After the ordinary-terminal change (`4ecd9d59b6`)

Every terminal of a display machine is ordinary, and the machine's
command and dock actions start grouped in their own right
(`KernelHost.startMachineProgram`). Rerun on the canonical products
through Playwright's dev server, one run at a time. Logs:
`.context/s6t9/pw6/` and `pw7/`.

| Check | Firefox | WebKit | Chromium |
|---|---|---|---|
| Smoke with the new case, below | 6/6 | 6/6 | 6/6 |
| `kandelo-sdl2.spec.ts` and `kandelo-modeset.spec.ts` without `@slow` | 3/3 (1 Chromium-only skip) | – | – |
| ScummVM `Beneath a Steel Sky` (`@slow`) | 1/1 | – | – |
| `kandelo-scummvm.spec.ts` without `@slow` | 3/3 | – | – |
| `kandelo-freeciv.spec.ts` | 1 pass / 2 fail / 33 skip (the two `quit the main menu` cases, row 1) | – | – |
| `activity-launcher.spec.ts` | 6/6 | – | – |
| `image-families.spec.ts`, modeset on the nginx computer (expects the diagnostic) | 1/1 | – | – |
| `Freeciv at 1x … quitting returns focus …` | – | – | 1/1 |

The new smoke case quits the Freeciv client with an aimed click. It
lands in the machine terminal's new, ordinary shell, where `find
/usr/share -maxdepth 1` succeeds, and `freeciv` typed there prints the
driver's one `EOPNOTSUPP` line naming the dock and `kandelo-page-terminal
--display=kms COMMAND`, with no display owner. The terminal showed the
sequence: `exec /usr/bin/freeciv-play`, the client's output, then the
automatic login of the shell after it.

The first rerun of `kandelo-sdl2.spec.ts` failed its check that the boot
log says `/usr/bin/sdl2 exited`: the boot path logged the command when it
was written. `startMachineProgram`'s `untilExit` now waits for the shell
after the program, and the case passes. One Firefox smoke run's Freeciv
case timed out switching to a shell computer from the Library (the
computer never changed in 240 s); the next two runs passed, and the
cause was not found.

## Slice 7 Task 3: the desktops on kgpu display machines (2026-12-03)

Tree `820f014196` plus docs, partial `shell` image `4780e160…` (packages:
modeset sdl2-demo freeciv-browser-bundle scummvm-static scummvm
game-import fbdoom curl unzip python-browser-bundle sysklogd cage sway
swaybg foot sfwbar desktop-data bibata-cursor-theme), not the canonical
products. One run at a time, one worker. Logs: `.context/s7t3d/`.

| Check | Firefox | WebKit | Chromium |
|---|---|---|---|
| `kgpu-desktop.spec.ts` reset case | 3/3 | 1/1 | 1/1 |
| `freeciv_in_sway`, `tiled_sdl_client_resizes` | 3/3 each | 1/1 each | 1/1 each |
| `kgpu-desktop`, `kandelo-cage`, `kandelo-sway`, `kandelo-sfwbar` specs | (earlier rounds) | 16 pass, 1 skip | 16 pass, 1 skip |
| `playwright.canonical-shared-desktop.config.ts` | 5 pass / 3 fail | 5 / 3 | 5 / 3 |
| `playwright.shell-shared-desktop.config.ts` | 1 pass / 1 fail | – | – |

The skip is labwc, retired from the gallery. The canonical config's
three failures are the same on every engine:
`shared-desktop-startup.spec.ts` needs the canonical `shell.vfs.zst`
(not built here); both `shared-desktop-lifecycle.check.ts` cases expect
two images in the desktop's memory group after the compositor exits and
find one (one process); on Firefox the 120-cycle case first lost a typed
command at cycle 4. The shell config's failure is the app's documented
boundary: the Sway activity's Start is disabled on an ordinary shell
computer, which is not a kgpu display machine, until slice 8.

## Slice 7 Tasks 4 and 5: the Freeciv spec on the published geometry (2026-12-03)

Tree `0a620f2a41` plus the commits named here; the partial `shell`
image of the Task 3 section, rebuilt with the same package list. One
run at a time, one worker. Logs: `.scratch/s7t45/`; retained evidence:
`.context/s7t45/`.

**The darker band is Freeciv's art (Task 5).** The gui-sdl2 "human"
theme's `intro.png` (640 x 480) is darker by a factor of 0.80 in its
middle third (x 212 to 429) from row 220 down, and in a strip at rows
60 to 100. `draw_intro_gfx` (`client/gui-sdl2/gui_tilespec.c`) scales
it to the mode, which puts the band at the mode's middle third. The
slice 6 screenshots on all three engines match the asset's red channel
within 4 at every sampled point, so neither SDL's renderer, kandelo-gl,
the executor nor the presenter's scaling adds it. The main-menu case
now samples the sink canvas at the band's edges and in an undarkened
row and requires the asset's values within 6 (`b3ea8994ae`): 1/1 on
each engine, every sample exact.

**Aims (Task 4).** Every aim, clip and offset is measured from the
mode's client rectangle (`modeBox` over `data-kms-geometry`), clicks go
through `canvasPosition`, and `nativePosition` aims at a mode pixel's
centre (`f83a6e0921`). The canvas-fit case no longer requires the canvas
to have the mode's 16:9 aspect (J12). Two spec defects that the old aim
hid were fixed: the relaunch passed `freeciv-play MODE` to
`kandelo-page-terminal` as two arguments, which prints its usage
(`961f52e1db`), and the relaunched launcher runs in its own tab, not
TTY1 (`b6ebe3c56a`).

| Run | Before (`0a620f2a41`) | After |
|---|---|---|
| Firefox, whole spec | 1 pass / 2 fail / 33 skip | 3 pass / 33 skip |
| WebKit, whole spec | (slice 6 Task 9: 1 / 2 / 33) | 3 pass / 33 skip |
| Chromium, whole spec | (slice 6 Task 9: 7 pass / 29 fail) | 12 / 24 after the aim; 14 / 22 after the relaunch fix; the tab fix then passed 3 of 6 relaunching cases rerun (below) |

The Chromium failures left, by cause:

- **Freeciv ignores a click in its first second (open).** "fresh
  profile uses CSS resolution" and "quitting returns focus" (the second
  client) click right after the first frame. With
  `SDL_EVENT_LOGGING=2`, SDL delivers `SDL_MOUSEBUTTONDOWN`/`UP` on
  Options with the right window and coordinates about 0.5 s after
  `SDL_WINDOWEVENT_SHOWN`; Freeciv neither opens Options nor redraws.
  The same click 6 s later opens it, and the kernel input records of a
  lost and a working click are identical. Which Freeciv state drops it
  is not yet known, nor whether the old stack did the same.
- **Cursor-plane probes (open, J12 retargets).** "cursor pixels and
  menu targets stay aligned" isolates the cursor by hiding the sink
  canvas, which on kgpu also hides the composited cursor; "pointer
  capture beyond display edges", "cursor rendering reuses the scene
  texture" and "game cursor and unit panel" read the kernel worker's
  cursor canvas and WebGL, which a kgpu display machine does not use.
- **"quit an active game" at 1x** failed once after the tab fix ("rules
  the" never printed after the Start click); it passed at 2x. Not
  separated from the first-second click family.
- **The network session's ICE pair** (first Chromium run): the browser
  chose a non-loopback pair, as in slice 6 Task 9; it passed in the
  second run. No kgpu code is on that path.

## Slice 7 Task 4b: the open Freeciv families on Chromium (2026-12-03)

The same partial `shell` image throughout. The first three runs in the
table below were made on uncommitted intermediate trees between
`71b9957098` and `3784264888`: the changed cases' bodies match the
commit, but helpers were still being inserted above them. Only the
eight in-game cases' run matches `3784264888`'s line numbers. The review
round at the end of this section reran every changed case on its final
tree. Retained evidence: `.context/s7t4b/` and `.context/s7t6b/`.

**The early click is Freeciv's startup.** Freeciv builds each page in an
idle callback (`set_client_page` → `update_queue_add` →
`add_idle_callback`), which `gui_event_loop` runs only after it has
drained SDL's queue. A press read in that drain finds no widget and is
taken as a map click. With `SDL_EVENT_LOGGING=2` and user events kept, a
click sent as soon as the relaunched client owned the display was read
at SDL tick 1025, before the page's first flush at 1185, while the
screen still showed SDL's black modeset frame; Options stayed closed. A
click sent after the menu was drawn was read at 1673, after the flush at
1223, and opened Options. The game page has a second stage: its controls
are drawn but stay hidden to hit testing until `real_menus_update` runs
in the running state (`client/gui-sdl2/menu.c`), so the
screen-resolution case's click on the in-game Options button was a map
click at 1x and at 2x (`cr-whole-1`, and the 2x case again in two later
runs). The server's "has connected" and "rules the" lines
also come before the client's lobby and game page. The cases now wait
for each page's own pixels: the main menu, the lobby's light panels, and
the game page's unit panel and the order buttons that the same menu
update draws. No platform change.

**Cursor checks (J12).** The cursor is composited into the sink canvas by
the GPU worker, so the alignment, edge-capture and game-cursor cases read
the arrow's tip (and the goto cursor's centred ring) from the sink's
pixels through the published geometry. Freeciv's cursor is a CPU plane,
which the presenter redraws at every vblank, so a presented frame is not
a cursor update. The render probe therefore reads the cursor plane's
rectangle that the presenter draws in each frame (its last `ivec4`
uniform, `uCursorRect`, before the frame is taken), and requires the
cursor at 80% of the sweep's 120 motion points, with a median
motion-to-cursor time of at most 67 ms (four 60 Hz vblanks). It also
counts `texSubImage2D` scene uploads and `createTexture`. Its frame-gap
metrics are vblank cadence, not cursor latency, and are named so.

**The mode did not span the pane at 800 x 700; fixed in the review
round.** The display is the pane's CSS size at the image's 150% scale.
`connectorModeSize` clamped each axis to the connector's 640 x 480
minimum separately, so an 800 x 567 pane (533 x 378 at 150%) became a
4:3 640 x 480 display, and the 960 x 540 mode was 756 CSS pixels wide
with bars on both sides. On the old stack the canvas was the mode. See
the review round below.

| Run | Result |
|---|---|
| Chromium, whole spec, before the alignment and game-page waits | 31 pass / 5 fail: alignment 1x and 2x, screen resolution 1x and 2x, network session |
| Chromium, alignment and screen resolution, 1x and 2x | 3 pass; 2x screen resolution failed (in-game Options) |
| Chromium, the eight in-game cases (map navigation, quit an active game, game cursor, screen resolution; 1x and 2x) | 8 pass |

The network session case fails because Chromium selected a candidate
pair on a non-loopback interface (the host has Wi-Fi, Tailscale and two
IPv6 interfaces); the game itself connects. No kgpu code is on that path.

### Review round: the Task 4b and Task 6 checks made discriminating

- **The connector mode keeps the pane's aspect.** `connectorModeSize`
  (`host/src/dri/kms-registry.ts`) now scales a display under the
  640 x 480 minimum, or over the 3840 x 2160 maximum, uniformly, so the
  mode keeps the pane's aspect and fills it: the 800 x 567 pane is a
  676 x 480 display. Only an aspect the range cannot hold at all is still
  clamped per axis. The same function sizes the old stack's drawing
  buffer and the Node kernel's preferred mode, which get the same rule.
  The alignment case again expects the frame at the pane's aspect and the
  mode spanning the pane along its limiting axis.
- **The render probe** measures cursor updates (above). A perturbation
  that holds the drawn cursor still for 500 ms after each move
  (`KANDELO_FREECIV_PROBE_THROTTLE_MS=500`) fails it: 9 of 120 motions
  reached (`cr-probe-throttle-1.log`).
- **The goto ring** is counted only on its circle, 8 to 17 mode pixels
  from the target, and the four diagonal counts must agree within a
  factor of 2.5, so Freeciv's goto path and turn label cannot satisfy it.
  1x: 32, 28, 31, 35; 2x: 32, 28, 33, 35.
- **The game page** waits for at least three separate gold runs of
  button size along the order-button row, which plains and desert do not
  draw.
- **The SDL2 presets case** paces each Ctrl+L by the editor pane showing
  the loaded preset, requires each image preset's frame to differ from the
  previous one's, keeps one audio check (the PCM never stops, so a peak
  cannot tell presets apart), and, after Escape, reads the terminal
  history for every load in order after its recompile line. The sound
  cycle continues from the image cycle's index, so it runs sine,
  tunnelwisp, chord, fm_bell, noise_sweep.
- **The modeset resize case** waits for the published frame to equal the
  pane's device pixels, leaves the pointer lock that the previous drag's
  click requested, drags at mode pixel (320, 184) through the geometry,
  and requires dye there and more than at the mirrored point.

| Run (final review tree) | Engine | Result |
|---|---|---|
| Changed Freeciv cases (quitting, alignment, fresh profile, edge capture, pointer lock, map navigation, render probe, game cursor, screen resolution, quit an active game), 1x and 2x | Chromium | 18 pass, 2 fail (alignment: a fit check too tight for even alignment), then alignment 1x and 2x pass after the fix |
| Render probe with the cursor throttled 500 ms | Chromium | fails as required: 9 of 120 motions reached |
| SDL2 presets | Firefox | pass (3.8 min) |
| modeset resize | Firefox | pass; dye at the aim 9,463 and 9,580 pixels, at the mirror 0 |

## Slice 7 Task 6: ScummVM's menu, save, load and launcher (2026-12-03)

F5 and Ctrl+F5 opened nothing on Firefox. With `SDL_EVENT_LOGGING=2`,
Ctrl+F5 reaches SDL as left Ctrl down, F5 down with `mod=64`
(`KMOD_LCTRL`), F5 up and Ctrl up, so the page, the kernel's evdev
device and SDL deliver the chord intact. The rest is ScummVM:

- plain F5 is the engine keymap's game menu, and the ADL engine (Mystery
  House) replaces that keymap with Ctrl+Q alone
  (`engines/adl/metaengine.cpp`), so F5 does nothing there;
- Ctrl+F5 is the global main menu (`backends/events/default/default-events.cpp`),
  but ScummVM takes a key's modifiers from `SDL_GetModState()` when it
  translates the key (`backends/events/sdl/sdl2-events.cpp`), not from
  the key event. Playwright's chord sends all four events within about
  6 ms, so the Ctrl release is already read when F5 is translated, and
  F5 arrives without Ctrl. Held as a person holds it, Ctrl+F5 opens the
  menu at once.

The new case "Mystery House saves, loads and returns to the launcher from
the global main menu" holds Ctrl across F5, saves into a new slot (the
save file appears in the guest), changes the game's text, loads the save
(the saved text returns), and returns to the launcher. Firefox: 1 pass
(`.context/s7t6b/ff-mh-play-9.log`). ADL refuses a save before the game
starts ("This game cannot be saved at this time"), so the case first
leaves the intro and starts the game.

## Slice 7 Tasks 7 and 8: LÖVE and ffplay on kgpu (2026-12-03)

Partial `shell` image with `love` and `ffmpeg` on kandelo-gl. Retained
evidence: `.context/s7t6b/`.

| Run | Engine | Result |
|---|---|---|
| `kandelo-love.spec.ts` (six games, pointer, audio, SNKRX) | Firefox | 4 of 4, after `GL_OES_texture_npot` (BYTEPATH) and the dock follow-state fix |
| `host/test/kgpu-demos.test.ts` (incl. LÖVE and ffplay first swaps) | Node | 11 of 11 |
| `kandelo-ffmpeg.spec.ts` (incl. Big Buck Bunny 60 s) | Firefox | 4 pass, 1 skipped (Omarchy) |
| `kandelo-ffmpeg.spec.ts` (incl. Big Buck Bunny 60 s) | WebKit | 4 pass, 1 skipped (Omarchy) |

Big Buck Bunny on the `ffmpeg-video` computer presented 34 to 50 frames
in every 2 s window for 60 s (the clip is 24 fps), changed the picture in
every 6 s window and carried sound in every 10 s window, on both engines.
ffplay's `SDL_CreateRenderer` takes SDL's GLES2 renderer ("Initialized
opengles2 renderer."), which recreates its window as an OpenGL window.
Its grouped image does not bind in a 64 MiB kernel heap (ENOMEM, slice 6
D6-1); the Node case runs with the host's default heap.
