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
- Phase 1 (deep dive): **not started**. Start only when the maintainer asks
  to expand the investigation.
- Phases 2–4: not started.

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
- Switching state lives in Wasm globals (`$state`, `$depth`, `$sp`,
  `$seg_base`) and in the trampoline's locals, in a save format separate
  from the fork continuation format.
- The whole current segment is unwound, not only its oldest calls: the
  native stack is last-in, first-out, so freeing space under the oldest
  frames means popping everything above them.

## Phase 1: deep dive (pending maintainer go-ahead)

The biggest open correctness question: after a segment switch the logical
stack is split. The newest segment is on the native stack, older segments
are in linear memory, and the linkage is in Wasm globals and trampoline
locals. Fork capture and exception propagation both assume the native stack
holds the whole chain.

- **Fork in segment k.** The fork unwind stops at the trampoline. The child
  gets the saved bytes (linear memory is copied) but a fresh instance whose
  globals start at zero, and the trampoline's locals are not captured. The
  likely result is a child that finishes segment k and returns a partial
  value as if the outermost call had completed. Not yet tested.
- **Throw (or `longjmp` through Wasm exceptions) in segment k.** Native
  unwinding stops at the trampoline and skips `catch` handlers held by saved
  calls in older segments. Restoring each saved call inside the `try` it
  occupied, then rethrowing, is needed. Not yet tested.

Planned steps, each with a standalone reproduction on all four hosts:

1. Extend the prototype with a fork-like capture and child replay, and show
   the failure or a correct design.
2. Add a `try`/`catch` held by a saved call and a throw from a later segment.
3. Find the cause of the Firefox overhead.
4. Prototype a remaining-stack measure in bytes, or justify a per-function
   frame-cost estimate.

## Phase 2: design

- One activation chain: make segment spills use the fork continuation frame
  format so fork, signals, exceptions, `setjmp`/`longjmp` and threads see one
  chain (`crates/fork-instrument`).
- Where switching state lives so a fork child inherits it (compare the
  earlier fork-child `__stack_pointer` and `__tls_base` fixes).
- Which functions get the entry check, and its cost on ordinary code.
- ABI impact: this changes the fork continuation contract, so it is ABI
  surface. Expect an `ABI_VERSION` bump and a regenerated
  `abi/snapshot.json` (`docs/abi-versioning.md`).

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
