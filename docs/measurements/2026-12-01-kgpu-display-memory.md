# A kgpu display machine's memory (Rust GPU slice 6, Task 8)

Slice 6 ruling H12: what a kgpu display machine adds to a computer's
memory, and whether a machine switch retires it. Freeciv is the measured
profile: the browser-memory gate's cycle runs it, and since slice 6 Task 4
it is a kgpu display machine. Measured 2026-12-01 on macOS (aarch64) with
the constrained memory profile, at `d822e5c8f7`, against the canonical
browser products that `./run.sh prepare-browser` built at `c5c5fa09ca`.
Between the two commits only tests, docs and the `kgpu-gl-image` test
program changed, and none of those is in the products. Playwright's
browsers were Chromium 153, Firefox 155 and WebKit 26.6.

## Declared reservations

These are the ceilings the machine declares, from the code. JSC charges a
declared ceiling at construction (`docs/browser-support.md`), so on WebKit
they are spent as soon as the machine starts.

| Item | Slice 5 Freeciv (ordinary machine) | Slice 6 Freeciv (display machine) | Source |
|---|---:|---:|---|
| Kernel memory | 768 MiB (12,288 pages) | 768 MiB | `CONSTRAINED_MEMORY_PROFILE.kernelMaxPages` |
| Freeciv's own memory | 256 MiB (4,096 pages), its own | in the memory group | `processMaxPages` |
| Memory group | none | 512 MiB (8,192 pages), shared by its members | `live-setup.ts` `experimentalMemoryGroup` |
| GPU executor memory | none | 16 MiB (256 pages), once the GPU worker starts | `GPU_EXECUTOR_RESERVATION_BYTES` |

Freeciv's profile requested no memory group in slice 5; it ran on an
ordinary machine with the old GL stack. So the display machine's added
ceilings are the memory group (512 MiB, of which Freeciv's own 256 MiB is
now part) and the executor's 16 MiB.

The machine also gains two allocations that have no declared ceiling:
- a WebGL 2 context in the GPU worker;
- the sink's ImageBitmaps, at most one unacknowledged at a time. At the
  display's size, for example 1,280 x 613 RGBA, one is about 3 MiB.

No production code checks the sum (`declaredMachineReservationBytes` has
no caller; Open decision 7). This slice adds no gate.

## Measured footprint

Each row is a fresh browser, booted on one computer, read 15 s after
Freeciv's first presented frame or the shell's prompt. A shell computer in
the same products is the reference.
- RSS is one `/bin/ps` snapshot of the browser processes beneath the
  Playwright worker.
- "UA memory" is `performance.measureUserAgentSpecificMemory()`, which only
  Chromium provides.
- The harness is in `.context/s6t8/measure/` with its logs.

| Engine | Shell RSS | Freeciv RSS | Difference | Shell UA memory | Freeciv UA memory |
|---|---:|---:|---:|---:|---:|
| Chromium | 2,157 MiB (11 processes) | 3,007 MiB (12) | +850 MiB | 157 MiB | 395 MiB |
| Firefox | 1,956 MiB (8) | 2,660 MiB (8) | +704 MiB | not provided | not provided |
| WebKit | not measured | not measured | | not provided | not provided |

- The differences include all of Freeciv: its process memory, its lazily
  fetched files and its GL work. They do not isolate the kgpu share.
- **WebKit:** the snapshot found only 3 processes (331 and 343 MiB),
  because Playwright's WebKit runs its web-content and GPU processes as XPC
  services. Those are not in the Playwright worker's process tree, so the
  snapshot missed them. Peer worktrees run WebKit at the same time, so the
  processes could not be attributed by name either. WebKit has no
  measurement here.

**Slice 5 baseline: unavailable.** No slice 5 measurement of Freeciv's
footprint was recorded (`docs/measurements/` has none). This branch no
longer builds an old-stack Freeciv, and the plan rules out building a
slice 5 checkout for this. The display machine's numbers stand alone; the
declared-reservation table above is the only slice 5 comparison.

## Retirement at a machine switch

`kandelo-memory-switch.spec.ts`, alone, constrained profile: four cycles
of Doom, Quake, Freeciv, LÖVE, Cage, Sway, Sway with SFWBar, tmux with DOS,
and WordPress.

| Engine | Result | Freeciv presents per cycle | GPU worker at each switch |
|---|---|---|---|
| Chromium | pass, 7.6 min | 1, 1, 86, 81 | listed 1, then 0; realm created 1, terminated 1, then ended |
| Firefox | pass, 11.3 min | 1, 1, 1, 1 | listed 1, then 0; realm created 1, terminated 1, then ended |
| WebKit | pass, 8.7 min | 43, 1, 56, 1 | realm created 1, terminated 1, then ended; worker not listed |

A present count of 1 is a still scene: the presenter redraws only on
change.

The GPU worker probe (`apps/browser-demos/test/support/gpu-worker-probe.ts`)
counts the GPU workers each kernel worker realm creates and terminates, and
reports them on a BroadcastChannel to the page. On all three engines the
host's own retirement ran: each Freeciv realm reported one GPU worker
created and one terminated, and then the realm itself ended.

**WebKit boundary.** Chromium and Firefox list the nested GPU worker, so
its disappearance is observed there. WebKit lists no nested workers, so
there the worker's end is inferred from two facts:
- its `terminate()`;
- its parent realm's termination, which ends a parent's dedicated workers
  (HTML, "terminate a worker").

No engine lets a test count the WebGL 2 context inside the GPU worker. It
goes with the worker, so on WebKit its release is inferred the same way.
WebKit has failed to reclaim shared memory before
(`docs/browser-support.md`). A test cannot rule out the same for an orphaned
nested worker or its context. Native Safari was not tested.

**An earlier WebKit run timed out.** The first WebKit run of this gate
(job `s6t8-switch-1201-155031-a2d6`) hit its 25-minute limit inside cycle
0's Doom step, before any kgpu machine. Every page call ran slowly from the
first boot: audio activation took 44 s, a `getAttribute` 78 s and a key
press 1,543 s. The page answered in milliseconds again as soon as the test
timed out.
- Two peer jobs were running on the machine at the time.
- A diagnostic of the same Doom steps, run with and without the GPU worker
  probe (`.context/s6t8/wk-stall-diag.log`), answered every call within
  25 ms.
- The rerun above passed in 8.7 min at a load average of 4.1 to 10.0.

It was not reproduced, and nothing points at a WebKit defect or at slice 6
code, so it has no runtime-workaround entry. Evidence:
`.context/s6t8/switch-webkit.log` and the trace it names.
