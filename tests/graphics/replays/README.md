# kgpu regression replays

Recorded kgpu command streams that guard the shipped GL programs on kgpu
display machines (Rust GPU slice 7, ruling J8). Each replay runs, with no
kernel and no guest, through a fresh executor in a real GPU worker, and the
presenter's last frame is compared with an image a person reviewed for that
browser engine. A replay takes seconds where its program's spec takes
minutes.

## What a replay is

`<name>.kgr.zst` is a `kgpu-replay` v1 file, compressed with zstd. The format
is defined once, in `crates/gpu-executor/src/replay.rs`:

- a header naming `KGPU_STREAM_VERSION`, `KGPU_PROTOCOL_VERSION`, the GPU
  worker shell interface (`GE_INTERFACE_VERSION`), the SHA-256 of the
  program the machine ran, and the named present (the frame the replay ends
  on);
- the executor's input in the order it consumed it, from the GPU worker's
  start to that present: every record it handled, with its command stream
  and the completions it answered at once, every flush, poll and vblank, and
  the bytes of guest memory each one read, held in a compact backing that
  the records' extents were rewritten to.

`manifest.json` lists every replay: the program and its digest, the
versions, the named present, the spec and engine it was captured from, and
the file's size and SHA-256. The replays are frozen fixtures: the replay
spec checks each file against the manifest, and refuses a file over 4 MiB or
a set over 32 MiB (Open decision 6).

`<name>.<engine>.png` is the expected image for one engine (`firefox`,
`webkit`, `chromium`).

## Checks

- `scripts/dev-shell.sh cargo test -p kandelo-gpu-executor --target
  aarch64-apple-darwin replay_` runs the format's own tests and plans every
  committed replay against the recording backend, with no fault.
- `apps/browser-demos/test/kgpu-replay.spec.ts` replays each one on an
  engine and compares the frame with that engine's reviewed image: each
  channel within 2/255, with at most 0.1% of the pixels beyond that. A replay
  with no reviewed image for the engine is skipped, naming the review it
  waits for.

A replay fails loudly when:

- it was recorded at a stream version the executor does not run, or before
  the oldest kernel-executor protocol whose records mean the same
  (`REPLAY_MIN_PROTOCOL`) or the oldest shell interface whose calls mean
  the same (`REPLAY_MIN_INTERFACE`)
  ("replay recorded at stream version N; this executor is M; re-record with
  `scripts/record-kgpu-replays.sh`"); there is no compatibility path;
- it ends before its named present, or a recorded frame is not drawn;
- a record answers other completions than it did when recorded (a context
  lost where it was ready, say);
- its expected image is one flat colour, which would prove nothing.

## Re-recording

A change that raises `KGPU_STREAM_MIN_VERSION`, `REPLAY_MIN_PROTOCOL` or
`REPLAY_MIN_INTERFACE` past what a replay was recorded at requires
re-recording in the same change:

```sh
./run.sh partial shell bibata-cursor-theme cage curl desktop-data fbdoom ffmpeg \
  foot freeciv-browser-bundle game-import love modeset node-browser-bundle \
  python-browser-bundle scummvm sdl2-demo sfwbar sway swaybg sysklogd unzip
scripts/dev-shell.sh scripts/record-kgpu-replays.sh [name...]
```

The script runs each program's own spec with capture on
(`KANDELO_KGPU_CAPTURE_DIR`; the specs call `armReplayCapture` before the
machine boots and `markReplayCapture` at the screen the replay ends on),
packs each capture (`kgpu-replay pack`), compresses it and rewrites the
manifest. A capture over 4 MiB compressed is not kept; the script says so.
Freeciv's early-game map is captured on Chromium, because every Freeciv case
that reaches a game is Chromium-only in its spec; the replay itself runs on
every engine.

## Reviewing expected images

1. Write each engine's frames for review:
   `KANDELO_KGPU_REPLAY_REVIEW_DIR=<dir> npx playwright test
   test/kgpu-replay.spec.ts --project=<engine>`, with the source-only
   environment `./run.sh browser --partial` sets.
2. A person looks at every image and confirms it shows the program's screen
   with no defect. Record who reviewed it, and what it shows, in the change
   that adds it.
3. Only then copy it to `<name>.<engine>.png`. An image that shows a defect
   is not committed: the defect is fixed first.

Re-recording a replay invalidates its images on every engine; review them
again.

A browser upgrade can change an engine's frames without any change to the
replay. Playwright 1.66's Firefox 162 draws WebGL on macOS through ANGLE's
Metal backend, where Firefox 159 used the system OpenGL driver ("Apple M1"
as its renderer); modeset's fluid simulation amplifies the difference far
past the comparison's bounds. When a replay fails after an upgrade, write
the new engine's frame for review as above and replace the image; do not
widen the bounds.
