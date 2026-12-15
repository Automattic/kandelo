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
  **done 2026-12-15**, results below. Steps 3–4 not started.
- Phases 2–3: not started.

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
3. Find the cause of the Firefox overhead: not started.
4. Prototype a remaining-stack measure in bytes, or justify a per-function
   frame-cost estimate: not started.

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

## Phase 2: design

- One activation chain: make segment spills use the fork continuation frame
  format so fork, signals, exceptions, `setjmp`/`longjmp` and threads see one
  chain (`crates/fork-instrument`). Phase 1 showed this works in a
  prototype by treating fork as a segment switch; decide whether the real
  fork path should do the same.
- Where switching state lives so a fork child inherits it: snapshotted
  globals plus linear memory in the prototype (compare the earlier
  fork-child `__stack_pointer` and `__tls_base` fixes).
- A loud check that the save stack is empty when the root returns, since
  lost segment state fails silently (Phase 1 negative control).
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
