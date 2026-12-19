# Segmented Wasm stacks: plan

> **Before merging: delete all prep work from this PR.** Remove the entire
> `prep/` directory, including this plan, the prototype (`seg.wat`,
> `core.js`, `run.mjs`) and `results/`. Move any fact that must outlive the PR
> into its authoritative doc first (see "Before merging" below). The PR must
> not merge while `prep/` exists.

## Goal

Guest Wasm calls run on the JavaScript engine's native stack, so a deep
enough recursion dies with the engine's stack overflow (SIGSEGV, status 139)
no matter how large the guest's linear-memory stack is. The limit differs by
engine and tier. WebKit gives far less depth than Chromium, and large
compilers such as Clang, the D compiler and `zig build` hit it in the
browser. See `docs/browser-support.md` "Engine stack depth" and
`docs/fork-instrumentation.md` "Possible future work: spilling activations
off the engine stack".

The goal is the same guest recursion depth on every engine and tier,
limited by memory rather than the engine stack: save suspended activations
to linear memory before the engine stack runs out, continue on a fresh
engine stack, and restore the saved activations in segments as calls return.

## Status

- Phase 0 (prototype): **done**, results below.
- Phase 1 (deep dive): steps 1–2 (fork and exceptions across segments)
  **done 2026-12-15**; steps 3–4 (Firefox overhead, byte-based budget)
  and the unwind-transport measurement **done 2026-12-17**. Results below.
- Phase 2 (design): draft below, under discussion. Not implemented.
- Phase 3: not started.

## Phase 0: prototype (done 2026-12-13)

Base: `develop` @ 75ca408c3b. No product code changed.

### What the prototype does

`seg.wat` is a hand-written module. WHY WAT: the prototype is the
instrumentation itself, so it needs exact control over frames, locals and
call sites.

- Workload: `rec(0) = 0; rec(n) = rec(n-1) * 31 + n` (i32 wrapping). The
  call is not a tail call: the result is used after it returns and `n` must
  survive the call. JS computes the expected value with a loop.
- `plain`: the uninstrumented function, used for the baseline.
- `seg`: the same function with a limit of 256 calls per native segment.
  When a call would exceed the limit, the refused call's argument is
  recorded, and every live call in the segment saves `n` to linear memory
  and returns (unwind). The trampoline `run` then runs the refused call on a
  fresh native stack. When that returns, the trampoline restores the most
  recent saved segment (rewind) and delivers the result to its innermost
  saved call, and the segment's calls finish natively.
- `bench_plain` / `bench_seg`: call loops for the overhead check. `bench_seg`
  traps if the budget ever triggers, so it measures only the path that stays
  inside one segment.

`core.js` runs identically in a Node `worker_threads` worker
(`stackSizeMb: 32`, Kandelo's default in `host/src/worker-adapter.ts`) and in
a browser dedicated Worker built from a Blob URL. Each baseline probe uses a
fresh worker and module after warm-up, because repeated probes in one
WebKit worker understate the limit. The deep check runs cold, to show the
256-call budget also holds in low tiers.

### Reproduce

`seg.wasm` is not committed; it is built from `seg.wat`. The measured build
had sha256 `930832c252c83868a7009469317e4c65447d9c990c90be05613ddc38662f2464`
(wabt 1.0.41 from the dev shell). Google Chrome must be installed; WebKit and
Firefox come from the repository's Playwright (1.65.2).

```bash
mkdir -p .scratch/segmented-stacks
cp prep/segmented-wasm-stacks/{seg.wat,core.js,run.mjs} .scratch/segmented-stacks/
cd .scratch/segmented-stacks
../../scripts/dev-shell.sh wat2wasm seg.wat -o seg.wasm
../../scripts/dev-shell.sh node run.mjs results node chrome webkit firefox   # ~22 s
```

### Results

Apple M3 Max, arm64, macOS 27.2.1. Three full runs agreed; `results/` holds
the last one. Every worker received the same bytes (FNV-1a `a971867d`).

| Host | Engine | Baseline max depth | First failing depth | 1e5 / 1e6 / 1e7 segmented | Plain → instrumented ns/call | Overhead |
|---|---|---|---|---|---|---|
| Node | v24.22.1, V8 13.6.233.17 | 2,080,768 | 2,097,152 | all correct | 1.112 → 1.333 | +19.9% |
| Chrome | Google Chrome 158.0.8127.108, headless | 31,744 | 32,000 | all correct | 1.105 → 1.235 | +11.7% |
| WebKit | Playwright WebKit 27.2 (rev 2388) | 24,960 | 25,088 | all correct | 1.220 → 1.340 | +9.8% |
| Firefox | Playwright Firefox 159.0 (rev 1572) | 80,896 | 81,408 | all correct | 1.450 → 3.840 | +164.9% |

- Deep check: at depth 1e7 every host crossed 39,062 segment boundaries,
  saved up to 40.2 MB, took 70–98 ms, and ended with the save stack empty.
  1e7 is 4.8× Node's baseline (32 MB worker stack) and 123–400× the browser
  baselines.
- Overhead check: depth 100, 500,000 iterations, median of 9 alternating
  trials; plain and instrumented produced identical totals. The figure
  includes the call counter and the state checks on entry and after the
  call, not only the budget compare. It is one tiny function, not a claim
  about Kandelo performance.
- Firefox's overhead was stable (instrumented 3.74–4.00 ns in every trial)
  but its cause was not investigated.
- Another worktree's Chromium tests were running during these runs; the
  overhead ratios still matched across runs.

### Limits of the prototype

- The budget counts calls, not bytes. Frame size varies by function and by
  engine tier, so real code needs a measure of remaining stack.
- One function, one call site, one saved local, no `try`/`catch`, no fork.
  Phase 1 adds fork and exceptions.
- Switching state lives in Wasm globals (`$state`, `$depth`, `$sp`,
  `$seg_base`) and in the trampoline's locals.
- The whole current segment is unwound, not only its oldest calls: the
  native stack is last-in, first-out, so freeing space under the oldest
  frames means popping everything above them.

## Phase 1: deep dive

The open correctness question: after a segment switch the logical stack is
split. The newest segment is on the native stack, older segments are in
linear memory, and the linkage is in Wasm globals and the trampoline. Fork
capture and exception propagation both assume the native stack holds the
whole chain.

Correction to the Phase 0 reading: Kandelo's fork protocol already
snapshots every mutable scalar global at `wpk_fork_unwind_begin` and
restores it at `wpk_fork_rewind_begin` (`docs/fork-instrumentation.md`,
"Exported ABI"), so a fork child does not start with fresh globals. The
real gaps are the trampoline's own state and having two separate
unwind/restore mechanisms.

Steps, each with a standalone reproduction on all four hosts:

1. Fork across segments: **done**, see below.
2. A `try`/`catch` held by a saved activation and a throw from a later
   segment: **done**, see below.
3. Find the cause of the Firefox overhead: **done**, see below.
4. Prototype a remaining-stack measure in bytes, or justify a per-function
   frame-cost estimate: **done** (per-function estimate), see below.

### Steps 1–2: unified fork and exception prototype (done 2026-12-15)

`phase1/forkex.wat` (sha256
`0e4a2bbf9bd2a7b4cc2c6edbba3543a26522deb9aad16da9e18b803e144a0f3d`,
`wat2wasm --enable-exceptions`, wabt 1.0.41) tests one design: **fork is a
segment switch**. Workload, in uninstrumented form (`$w_plain`):

```
w(n):
  r = (n == 0) ? leaf() : w(n-1)       ; inside try_table when n == C
      leaf(): return 0 | throw $E(0x1234) | call a host function that throws a JS object
      catch $E(p) at n == C -> r = p ^ 0x5a5a
  if n == F: r += fork() * 7
  return r * 31 + n
```

Instrumented `$w` uses one 12-byte frame (`n`, call site, `r`) and one save
stack for both segment switches and fork:

- **Fork.** The forking activation saves itself at its fork call site and
  unwinds the live segment exactly like a budget switch. The whole logical
  stack is then in linear memory and the native stack holds only the
  trampoline. The trampoline snapshots every mutable scalar global, as
  `wpk_fork_unwind_begin` does, and calls the host's fork. The host makes a
  fresh instance with a copy of linear memory; parent and child each resume
  by rewinding the top segment with fork's result (child PID or 0).
- **Exceptions.** The trampoline catches anything that escapes a segment
  with `catch_all_ref`, keeps the `exnref`, and rewinds the next saved
  segment in throw mode. The innermost restored activation runs
  `throw_ref` inside its own `try_table` region, so a handler held by a
  saved activation catches it, and anything uncaught continues to the next
  segment and finally to the host. This is the placement rule the fork
  instrumenter already uses for catch-handler resume.
- **Budget accounting.** Frames left by a throw never run their epilogue,
  so the catching activation resets the frame count to its own depth.

`phase1/phase1-core.js` checks, on each host:

- **Model check:** a JS model of the expected result matches `$w_plain` for
  every fork position, catch position and leaf behavior at N=24 (2,028
  cases).
- **Exhaustive small sweep:** instrumented `$w` at N=24 for every fork
  position × catch position × leaf behavior × budget {1, 2, 3, 7, 1000}
  (10,140 cases). Each case checks the parent's and child's result or
  exception, that exactly the right number of children forked, and that
  the save stack is empty afterwards.
- **Large cases** at N=3,000,000 with a 256-call budget, each in a fresh
  worker. `$w_plain(3,000,000)` overflows the native stack on every host.

Reproduce (needs Google Chrome and the repository's Playwright):

```bash
mkdir -p .scratch/segmented-stacks-phase1
cp prep/segmented-wasm-stacks/phase1/{forkex.wat,phase1-core.js,phase1-run.mjs} .scratch/segmented-stacks-phase1/
cd .scratch/segmented-stacks-phase1
../../scripts/dev-shell.sh wat2wasm --enable-exceptions forkex.wat -o forkex.wasm
../../scripts/dev-shell.sh node phase1-run.mjs results node chrome webkit firefox   # ~30 s
```

Results (same machine and engines as Phase 0; `phase1/results/`). Every
host passed the model check (2,028/2,028) and the sweep (10,140/10,140).
Large cases, parent time / child time in ms:

| Case (N=3,000,000) | Node | Chrome | WebKit | Firefox |
|---|---|---|---|---|
| Fork at the deepest call | ✓ 38/26 | ✓ 39/25 | ✓ 39/24 | ✓ 55/24 |
| Fork on the return path, mid-segment | ✓ 40/14 | ✓ 37/15 | ✓ 40/15 | ✓ 54/13 |
| Fork at the innermost call of a saved segment | ✓ 41/0 | ✓ 40/0 | ✓ 40/0 | ✓ 54/0 |
| Fork at the outermost call of a saved segment | ✓ 38/0 | ✓ 40/0 | ✓ 40/0 | ✓ 53/0 |
| Tag caught by a saved activation far away | ✓ 65 | ✓ 48 | ✓ 231 | ✓ 171 |
| Tag caught at the innermost call of a saved segment | ✓ 105 | ✓ 67 | ✓ 503 | ✓ 349 |
| Tag caught at the outermost call of a saved segment | ✓ 107 | ✓ 66 | ✓ 499 | ✓ 411 |
| Tag uncaught: host gets payload 0x1234 | ✓ 108 | ✓ 67 | ✓ 510 | ✓ 372 |
| JS exception uncaught: host gets the identical object | ✓ 106 | ✓ 66 | ✓ 509 | ✓ 374 |
| Tag caught, then fork on the return path | ✓ 63/8 | ✓ 49/8 | ✓ 200/8 | ✓ 150/9 |
| Negative control (below) | wrong value | wrong value | wrong value | wrong value |

Fork cases crossed 11,719 segment boundaries and exception cases 11,718.

**Negative control.** A child that inherits linear memory and every global
but resumes only the segment fork unwound, as if the trampoline's state
were outside the fork capture, returns `-2037541024` instead of
`-1724248224` on all four hosts, with no trap or error. Losing that state
produces silently wrong results, so the real implementation needs a check
that the save stack is empty when the root returns.

**Exception cost.** Carrying an exception across a segment costs about
5.7 µs (Chrome), 9 µs (Node), 30 µs (Firefox) and 43 µs (WebKit) per
boundary, against about 3.4 µs for carrying a value. An uncaught exception
must still restore every saved segment, because any saved activation may
hold a handler or a C++ cleanup; skipping segments would need static
knowledge that none of their activations has one.

**WebKit cold tier.** The probe's original warm-up, `$w_plain(500)` (1,000
native frames, because `$w_plain` calls through a helper), overflowed
WebKit's cold tier in a worker. This matches the cold depths in
`docs/browser-support.md` ("Engine stack depth") and is why step 4 matters:
a call-count budget is only safe when it is far below the cold-tier limit
for the largest frames.

### Steps 3–4 and the unwind transport (done 2026-12-17)

Base: `develop` @ 187ac46a90. Files: `phase1b/` (`gen.mjs` generates
`probes.wat`; `unwind.wat`; harnesses `core.js`/`run.mjs` and
`core2.js`/`run2.mjs`, derived from the Phase 1 driver). Same hosts and
versions as Phase 1, same machine, dedicated Workers, Node workers with
`stackSizeMb` 32.

    cd prep/segmented-wasm-stacks/phase1b
    node gen.mjs > probes.wat
    ../../../scripts/dev-shell.sh wat2wasm --enable-exceptions probes.wat -o probes.wasm
    ../../../scripts/dev-shell.sh wat2wasm --enable-exceptions unwind.wat -o unwind.wasm
    ../../../scripts/dev-shell.sh node run.mjs results node chrome webkit firefox
    ../../../scripts/dev-shell.sh node run2.mjs results-unwind node chrome webkit firefox

wabt 1.0.41; `probes.wasm` sha256 02df230d…0367, `unwind.wasm` sha256
9f1e1804…fe3b. Other worktrees were building during the runs (load average
4–15), so absolute times are noisy; each comparison interleaves its
variants in the same worker and the ratios repeated across three runs.

**A stack overflow cannot be caught by Wasm.** On all four engines a
`try_table (catch_all)` around an overflowing recursion does not catch it;
it reaches JS as `RangeError` (V8, JavaScriptCore) or `InternalError: too
much recursion` (SpiderMonkey), and the instance stays usable. So there is
no zero-cost alternative to a budget check, and guest `catch (...)` cannot
intercept an overflow today.

**Frame cost depends on declared locals, so the budget must be in bytes.**
Maximum depth of a one-parameter recursion with k extra i32 locals, either
declared and unused ("dead") or live across the call:

| Host | cold, k=0 / 8 / 32 / 128 (dead) | warm, k=0 (dead) | warm, k=128 (live) |
|---|---|---|---|
| Node (32 MB) | 520,610 / 260,304 / 104,121 / 30,623 | 1.4–2.1 M | 31,583 |
| Chrome | 7,965 / 3,982 / 1,592 / 467 | 21–32 k | 481 |
| WebKit | 1,239–1,314 / 812–943 / 515–573 / 177–180 | 12–31 k | **140** |
| Firefox | 9,305 / 7,237 / 4,342 / 1,669 | 81,228 | 1,910 |

Cold-tier depths are deterministic and repeat exactly; warm depths vary by
run with how far the function tiered up. The cold tiers size frames from
every declared local whether live or not. V8's Liftoff fits 64 bytes plus
8 bytes per local exactly (Node's 32 MB: 520,610 × 64 B ≈ 32 MB), which
puts Chrome's dedicated-worker stack at about 510 KB. JavaScriptCore and
SpiderMonkey cold frames both fit about 28 local-sized slots plus one slot
per local. WebKit's warm tier is worse than its cold tier for large frames:
a function with 128 locals overflows at about 140 frames, so the Phase 0
budget of 256 calls would overflow there.

**Firefox overhead: function size, not the check.** SpiderMonkey's
per-call time grows with the instrumented function's code size even when
the added code never runs. Overhead against the plain function, median of
15 interleaved trials, depth 100:

| Variant | Node | Chrome | WebKit | Firefox |
|---|---|---|---|---|
| budget check + post-call state check (`post`) | +10% | +11% | +15% | +24% |
| full segment code inline (`full`) | +11% | +13% | +17% | +155% |
| full, save/restore moved to helper functions (`full_out`) | +5% | +4% | +22% | +45% |
| 32 never-executed instructions inline (`pad32`) | +8% | +8% | +26% | +293% |
| the same 32 in a separate function (`pad32_out`) | +8% | +8% | +12% | +25% |

The cause inside SpiderMonkey is not confirmed (a size-based inlining
limit for small recursive functions is the likely candidate). The design
consequence is to keep generated save/restore code out of line.

**Per-frame unwind cost rules out the current capture transport.** Today's
capture saves a frame and rethrows the private unwind tag in every frame.
Segment switching saves every frame beyond the first segment, so the
per-frame cost is what matters:

| Host | throw, catch, save, rethrow per frame | state check, save, return per frame | one uncaught throw, per frame passed |
|---|---|---|---|
| Node | 116 ns | 1.3 ns | 24 ns |
| Chrome | 63 ns | 1.1 ns | 14 ns |
| WebKit | 6,242 ns, growing with depth (9 µs at 10 frames, 1.26 ms at 210) | 1.0 ns | 65 ns |
| Firefox | 2,893 ns | 1.9 ns | 10 ns |

A one-million-frame recursion would spend seconds in tag-based capture on
WebKit and Firefox. Segment unwinding must be return-based. Fork can keep
the tag transport, which costs nothing on the normal path and runs rarely.

### What steps 1–2 establish, and what they do not

Established, in a prototype, on Node, Chrome, WebKit and Firefox: a single
chain in which fork is a segment switch gives correct parent and child
results for a fork at any position relative to segment boundaries, and
exceptions reach handlers held by saved activations with tag payload and
JS object identity intact.

Not established:

- The two-chain alternative, closer to today's code: keep the fork
  continuation chain separate and make the trampoline an instrumented fork
  root. Not built. It would give every instrumented function two restore
  paths and two frame formats, which costs locals and therefore engine
  depth.
- The real Kandelo fork path: a separate Worker, memory copied by the
  kernel and host, `_start` or the pthread entry as the root. The prototype
  forks into a new instance in the same worker.
- A child that recurses deeper after fork (new segments in the child);
  a throw from a restored activation's own code; a rethrow from a handler.
- Signals, `setjmp`/`longjmp` and pthreads (each thread needs its own save
  stack and segment state in shared memory).

## Phase 2: design (draft for discussion, 2026-12-17)

Recommended:

1. **A third capture kind in the combined instrumentation.** Today one pass
   instruments a function once for fork and for guest-local continuations,
   with a capture-kind global choosing where a capture stops and where
   frames go. Add a segment kind to the same emitter, so a function on
   both a fork path and a recursion cycle has one frame format, one resume
   dispatch and one set of added locals. Alternatives considered: a
   separate pre-pass that lowers segments to ordinary Wasm before the fork
   pass (simpler boundary, but functions on both paths would be
   instrumented twice, and every added local costs engine depth); fork as
   a segment switch on a single chain (Phase 1 prototype; it would replace
   the existing fork transport rather than reuse it).
2. **Instrument recursion cycles only.** The segment kind applies to
   functions in non-trivial strongly connected components of the call
   graph (direct edges plus the existing conservative indirect-call
   analysis). Frames between a segment root and a budget check are then
   all members of the same component, so nothing else needs a frame.
   Recursion that crosses a side-module boundary is not covered at first.
3. **Entry check.** Each member compares two globals: the component that
   owns the current segment root, and the remaining stack units. If the
   caller is outside the component, the member runs itself under a new
   segment root; if the units are below its own cost, it refuses the call
   (stores its arguments) and starts a segment unwind. Exits restore the
   units; catch landings restore them from a local saved at entry, because
   frames left by a throw run no exit code.
4. **Return-based segment unwind, guest-owned storage.** After each call
   to a member, a state check branches to the function's existing capture
   landing; for the segment kind the landing saves the frame with inline
   stores into a per-thread save stack in guest memory and returns a
   default value instead of throwing. No per-frame host import and no
   exception. Save/restore code stays out of line where the emitter
   allows (Firefox).
5. **Rewind and delivery.** The segment root runs the refused call on a
   fresh stack, then resumes the newest saved segment through the
   existing switch dispatch. At the innermost saved call site the callee
   delivers the refused call's result, or rethrows a caught exception with
   `throw_ref` inside the caller's own `try_table`, so handlers and C++
   cleanups in saved frames run. `setjmp`/`longjmp` uses Wasm EH and
   follows the same path.
6. **Budget in stack units.** The instrumenter computes each member's cost
   from its parameters and declared locals with the cold-tier model above.
   The host sets the worker's total units at instantiation: Node from
   `stackSizeMb`, browsers from measured per-engine constants recorded in
   `docs/browser-support.md`, with headroom for host JS frames and frames
   outside the instrumented set. A nested segment root gets half of the
   remaining units.
7. **Fork.** A fork inside a segment is an ordinary fork capture: it
   passes through segment roots (as it passes through `enter_v3`), the
   child inherits the segment globals through the existing global
   snapshot, and saved segments are guest memory that fork copies. A
   segment capture stops at its segment root.
8. **Threads.** Each pthread has its own instance, globals and save stack.
9. **Loud failure.** A segment root traps if it returns with the segment
   state not normal or the save stack not at its base.
10. **Opt-in first.** Enable per program at link time (SDK option and
    package field), measure real programs (the D compiler, CPython), then
    decide whether it becomes the default.
11. **ABI.** New instrumented-module contract and a host-set budget
    global: `ABI_VERSION` bump and regenerated `abi/snapshot.json`.

Open questions for the discussion: opt-in versus default; whether the
first PR may leave cross-module recursion uncovered; the host budget
contract (exported global versus import).

## Phase 3: implementation and validation

- Implement in the fork instrumenter and runtime, with Node and browser
  parity.
- Tests: instrumenter unit tests; deep-recursion guest tests on Node,
  Chromium, Firefox and WebKit; fork and exception tests across segments.
- Conformance suites for runtime changes (libc-test, POSIX, Sortix).
- All benchmark suites on Node and browser with before/after comparison
  (`docs/agent-guidance/performance.md`).
- Update `docs/fork-instrumentation.md` ("Engine stack depth" and the
  future-work section), `docs/browser-support.md` ("Engine stack depth"),
  `docs/porting-guide.md` and `docs/posix-status.md` where behavior changes.
- Add a `changelog.d/` fragment.

## Before merging

1. Move any fact that must outlive the PR into its authoritative doc. If the
   measurements should be kept, add a dated record under
   `docs/measurements/`.
2. **Delete the entire `prep/` directory**: `git rm -r prep/`.
3. Confirm `git ls-files prep` prints nothing.
4. Remove the "delete prep work" note from the PR description.
