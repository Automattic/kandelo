# kgpu error checks: one drain per context run

## Result

Slice 5 Task 3 (ruling F14, G4) replaced the WebGL 2 backend's `getError`
after every uniform upload and draw with one drain per context run. The
executor drains GL's error flags when the next record belongs to another
context, before `ge_flush` returns, around device work, and after the calls
it branches on (reads, the blit probe, program creation).

A uniform-plus-draw pair now costs about what it cost with `getError`
stubbed out entirely:

| Engine | Before (per-call checks) | After (per-run check) | No `getError` at all, after |
|---|---|---|---|
| Firefox 155 | 53,964 ns (53,024–54,312) | 1,402 ns (904–3,492) | 1,326 ns (804–2,476) |
| WebKit 26.6 | 11,802 ns (10,492–13,124) | 1,114 ns (952–1,280) | 1,068 ns (1,044–1,288) |
| Chromium 153 | 65,091 ns (57,855–66,140) | 550 ns (543–642) | 502 ns (495–567) |

Median per pair of 20 repetitions, with the minimum and maximum in
brackets. Each win is far beyond run-to-run spread on every engine: the
worst "after" maximum is 3.5 µs, against best "before" minima of 10.5 to
58 µs. The remaining difference to the stubbed variant is within spread.

The drained figures (submit plus a 4x4 readback) agree: Firefox 54,198 to
1,490 ns, WebKit 12,332 to 1,574 ns, Chromium 65,663 to 825 ns.

### The null-bind at a context switch (review C1)

At the end of every context run the backend now binds nothing at every
binding point it caches (`releaseBindings`), so a refused bind in the next
run can leave only that run's own object, or nothing, bound. The
`switching` variant splits the 5,000 pairs into 50 submits that alternate
between two contexts, so each repetition ends 50 context runs, each with
one check and one release. `switchingNoRelease` makes the release do
nothing.

| Engine | `switching` | `switchingNoRelease` |
|---|---|---|
| Firefox 155 | 2,438 ns (1,780–12,588) | 2,372 ns (1,844–8,892) |
| WebKit 26.6 | 1,106 ns (1,080–1,264) | 1,092 ns (1,068–1,248) |
| Chromium 153 | 1,140 ns (1,119–1,720) | 1,190 ns (1,170–1,390) |

The release costs nothing measurable: the two variants differ by less than
their spread on every engine, in both directions. A context switch as a
whole (one check, one release, and the rebinding the next run does) costs
about 100 µs on Firefox and 60 µs on Chromium (the `switching` cost per
pair less the `pairs` cost, times the 100 pairs of each run); on WebKit the
two variants are within spread. That is the check's synchronous
round trip, paid once per run instead of twice per pair.

Not measured: the "draw into a listed BO" variant the plan names (a check
before each draw into an EGLImage sibling). The BO-write rule is held back
until the window model is settled (Task 7), so there is nothing to time yet.

## Environment

- Source: branch `t3/finish-gles3-webgpu-compat`. Before: `364847f629`
  (slice 5 Task 2) with its executor rebuilt from that tree. After: the
  slice 5 Task 3 commit that adds this note.
- Apple M5 Max, 48 GiB RAM, macOS 27.2.1. Playwright 1.63.0 engine builds:
  Firefox 155.0, WebKit 26.6, Chromium 153 (headless), all cross-origin
  isolated.
- Machine load (1-minute average): 2.2 to 2.8 during the "before" runs,
  3.4 to 5.0 during the "after" runs. The machine was shared with other
  sessions; Firefox's wider "after" spread shows it.
- Executor: `local-binaries/kandelo_gpu_executor32.wasm` from
  `crates/gpu-executor/build-wasm.sh`, re-projected into
  `local-binaries/source-only-v1/` (`cargo xtask bootstrap kernel`), which is
  the copy the bench loads (`resolveBinary`). Each run checked the two copies
  were identical.

## Method

The draw test of `apps/browser-demos/test/kgpu-crossing-bench.spec.ts`
(tagged `@slow`), as in the
[draw crossing note](2026-11-29-kgpu-draw-crossing.md): one stream of 5,000
`UniformData` (a vec4) and `Draw` (one triangle on a 4x4 surface) pairs
through the GPU worker's import table, 3 warm-up repetitions and 20 timed
ones per variant, variants interleaved repetition by repetition. One engine
at a time:

```bash
cd apps/browser-demos
npx playwright test test/kgpu-crossing-bench.spec.ts --project=<engine>
```

The "before" numbers ran the test as it stood at `364847f629` (`-g
'uniform changes'`). Task 3 changed the timed window: it now covers the
submit and the `ge_flush` that ends the pump, because the run's check
happens there. The flush also inserts the batch's fence, one `fenceSync`
and `flush` per repetition, about 1 ns a pair. The "before" window covered
only the submit, so it slightly favours "before".

Logs: `.context/s5t3-bench-before-{firefox,webkit,chromium}.log` and
`.context/s5t3-bench-after-{firefox,webkit,chromium}.log`.
