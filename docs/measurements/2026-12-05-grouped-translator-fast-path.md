# Grouped translator fast path

The memory-group translator (`crates/shared-memory-instrument`) rewrote every
load and store into a call to an outlined wrapper that called the checked
helper (`vm_read_address`/`vm_write_address`, then `vm_write_commit` for
stores). LÖVE has run grouped on kgpu display machines since slice 7, so that
cost reached games: SNKRX's arena ran at 0.4-10 frames/s and its start took
about 40 s (`.context/s7t9j`, round 10). The fast path resolves a single-page
access inline in the wrapper with the helper's own checks; see the
[translator README](../../crates/shared-memory-instrument/README.md) for what
it checks and why the contract is unchanged.

Machine: Apple M-series, macOS 27.2, 18 CPUs; Node 24.22.1; Playwright
Chromium 1.65.2. Other worktrees' jobs ran throughout: one-minute load 3-7
during these runs. Ratios are grouped time / ordinary time of the same work,
both builds timed alternately in the same process or page, so both saw the
same load; absolute times are load-affected.

## Translator micro-benchmark (Node)

`cargo test -p shared-memory-instrument --target <host> --test translation --
--ignored --nocapture translator_microbenchmark`: C kernels
(`tests/fixtures/bench.c`), one translated and one ordinary build, medians of
seven runs after a warm-up. Results in `.context/s7t9k/bench/<label>/`.

| Kernel | Before | After |
|---|---:|---:|
| loads and stores (2 loads, 1 store per step) | 17.6-18.5x | 7.3x |
| word copy, 64 B blocks | 28.9-29.6x | 11.1x |
| word copy, 4 KiB blocks | 26.1-27.0x | 10.7x |
| bulk `memory.copy`, 64 B | 2.6x | 2.2x |
| bulk `memory.copy`, 4 KiB | 1.0x | 1.0x |
| pointer chase (1 MiB, random cycle) | 1.7x | 1.7x |

Where the time went before the change, by ablation (measurement-only
translator builds, not shipped): with the checked call removed from every
access (wrappers kept, a fixed address shift instead), loads and stores fell
to 2.1x; with safe-point polls also removed, to 1.1x; with only the polls
removed, 15.4x. The outlined checked helper was about 87% of the translated
time; polls most of the rest. After the change, removing the page-count and
entry checks from the inline path (ablation) gave 3.9x, an unlimited V8
inlining budget changed nothing material, and an unchecked page-count load
instead of the acquire load gained under 10%: the remaining cost is the
checks themselves, spread over the global read, the page-count and entry
loads and their compares, not one dominant step.

## LÖVE, grouped vs ordinary

The same windowless game (`benchmarks/grouped-cpu-bench-game.ts`): a 2 M-step
Lua table/math loop, a 200-body Box2D world stepped 600 times, and a static
decode of SNKRX's 260 s Ogg track.

Node (`benchmarks/grouped-love-cpu.ts --pairs=2 --rounds=2`; medians of 4
rounds per build):

| Workload | Before | After (screen) |
|---|---:|---:|
| Lua loop | 4.27x (0.637 / 2.719 s) | 2.55x (0.590 / 1.507 s) |
| Box2D | 5.77x (0.066 / 0.381 s) | 2.87x (0.063 / 0.181 s) |
| Vorbis decode | 10.5x (0.603 / 6.333 s) | 4.22x (0.579 / 2.445 s) |

"Before" is the round 9 partial image's `love-shared.zip`. The "after"
screen translates that image's own `love.wasm` with the candidate translator
(`--grouped=`); the rebuilt package is measured below.

Chromium (`apps/browser-demos/test/grouped-cpu-bench.spec.ts`), before:
Lua 4.18x (0.566 / 2.366 s), Box2D 6.15x (0.053 / 0.326 s), decode 8.42x
(0.518 / 4.359 s). These agree with round 10's 4.2x / 6.3x / 8.5x.

Rebuilt-artifact measurements (Node and Chromium after the partial rebuild,
SNKRX frame rates and start time, controls) follow in the next revision of
this record.
