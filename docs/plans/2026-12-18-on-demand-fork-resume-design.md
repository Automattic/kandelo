# On-demand fork resume: design

Status: design for a campaign that starts 2026-12-18. The authoritative
reference stays [`fork-instrumentation.md`](../fork-instrumentation.md); this
note is the record of why and how the replay half is replaced, and is updated
as phases land. The idea comes from issue #1931 and Mukundan314's proof of
concept (https://github.com/Mukundan314/poc-wasm-fork).

## Purpose

Today every fork-capable function carries two halves: capture (an exception
unwinds the stack and each function saves its frame) and replay (each
function can re-enter itself from a saved frame, through gates in front of
every call site). Replay is about two thirds of the code that instrumentation
adds, and it runs on every call in normal execution: CPython without any fork
is 1.2–5× slower than its capture-only build, and its interpreter loop
compiles to a much larger function. V8 has no Wasm on-stack replacement, so a
long-running loop cannot leave the slow code later.

This design keeps capture and deletes replay from programs. When a stack must
be resumed, Kandelo generates a small Wasm module that continues each saved
frame from its call site, and calls it. Programs run at capture-only speed;
the cost moves to the moment of resume, where it is small and cached.

## Evidence (spike, 2026-12-18)

Measured on Node, Chromium, Firefox and WebKit with a prototype generator
(spike branch `spike/on-demand-resume`; numbers in the campaign log):

- Code: CPython code section 9.23 MB today, 6.26 MB capture-only.
- Runtime, capture-only ÷ today: calls 0.43–0.54, loop 0.25–0.37, objects
  0.29–0.40, startup 0.85–0.91 on all four engines.
- Resume module for CPython's fork stack: 85 KB; bash's 25 distinct frames:
  53 KB. Generation 1–5 ms plus a cacheable 4–20 ms program parse.
- Compile: V8 lazy 0.12–0.34 ms, Firefox 1.3–2.8 ms, WebKit 0.4–0.6 ms;
  link and instantiate under 0.15 ms everywhere. Today's fork round trip is
  35–40 ms.
- Code running in generated continuations: equal to the original for pure
  loops. Calls back into the program cross an instance boundary; on real
  CPython with its interpreter loop in a second instance that cost 0–3% on
  V8 and stayed within ±10% noise on Firefox and WebKit.
- Not covered by the spike: an end-to-end fork that resumes through
  generated code. That is the first gate below.

## Architecture

```
capture (unchanged idea)          resume (new)
--------------------------        -------------------------------------------
fork import returns, state=1      host reads the committed frame chain
transport throws unwind tag       generator: (program, resume map, frames)
each frame's landing saves          -> continuations, cached per (fn, site)
  locals and rethrows             host fills the resume table, calls T[0]
host owns frame storage           continuations restore locals, run peeled
                                    copies of the shipped bodies, and call
                                    T[depth+1] where the in-flight call was
                                  T[n] is the leaf: the fork result (0 / pid
                                    / -errno), frame release, child gate
```

### Capture in the program

Capture keeps today's frame format, frame storage imports
(`__wpk_fork_frame_reserve`/`commit`), unwind tag, module-state and
reference-vector recording. Three changes make it resumable from outside:

1. **One landing per call site.** Each fork-path call is wrapped in its own
   `try_table` whose catch lands right after the call:

   ```wasm
   block $after (result R)
     block $caught
       try_table (param A) (result R) (catch $wpk_fork_unwind $caught)
         call $f
       end
       br $after
     end
     ;; landing for call k: still at the call's position
     i32.const k
     call $frame_reserve_k            ;; reserve; 0 means storage failed
     br_if $save                      ;; save locals, commit, rethrow
     call $resume_in_place_R          ;; capture abort or fork sink
   end
   ```

   The call selector local and its store before every call go away. A
   landing that cannot save (storage exhausted) or that is a fork sink
   resumes the frames already saved below it and continues at `$after` with
   the call's results. Today both cases re-enter the function through replay.
2. **No post-instrumentation optimizer.** `wasm-opt` runs before
   instrumentation (recipes that want it already do this) and never after,
   so the instrumenter's record of the shipped bodies stays exact. The
   post-pass bought 3–6% of code size, mostly by simplifying replay code
   that no longer exists.
3. **A resume map.** A custom section `kandelo.wpk_fork.resume_map` records,
   per activation ordinal: the output function index, payload size, the slot
   layout (local index, type, payload offset for every saved scalar; the
   scratch base and spill region), the reference slots, and per call index
   the path of landings from the function's top level to the call
   (instruction ordinals of each enclosing construct opener and of the
   carryover re-push that precedes it) and the call's result types.

The program also exports, under private names, every defined global, tag and
table that function bodies on the fork path use, and a
`wpk_fork_resume_begin(buf)` control that restores the scalar-global snapshot
with the state left at normal. Function bodies that use passive segment
instructions (`memory.init`, `data.drop`, `table.init`, `elem.drop`) cannot be
copied into another module; the instrumenter refuses such a function on the
fork path.

Replay-only output disappears: preamble restore, gates, landing dispatch,
argument re-materialization, split loops, transports' rewind branches,
resume thunks, the resume catalog, the resume table and its peek imports,
`frame_next`/`frame_peek`, the rewind and abort controls, and
`wpk_fork_resume_start`/`thread`/`sink`.

### The generator

`crates/fork-resume` is a `no_std` + `alloc` Rust library. Input: the
program bytes (or a body provider), its resume map, and the frames to resume
as `(activation, ordinal, call index)` from outermost to innermost. Output: a
module of continuations plus an import manifest.

For frame `(F, k)` it emits one function `(param $frames i32 $depth i32)
(result R_F)`:

- load the payload pointer `frames[depth]` and restore every saved local
  (scalar loads, scratch region `memory.copy`, reference decodes through the
  program's existing reference imports);
- run a peeled copy of `F`'s shipped body that enters each construct on the
  path to call `k` (block, if arm, loop, try_table, keeping catch clauses
  and results), re-pushes the carryovers from their locals, and in place of
  the call does `frames, depth+1, call_indirect $T (type (i32 i32) -> R)`;
- continue with the rest of `F`'s body unchanged, so loops run at full
  speed and the copied capture code can save the frame again with `F`'s
  original identity.

Loops on the path become `block X { block R { tail of the iteration; br X }
loop copy }`; only the outermost restarted loop is copied, and deeper loop
heads are reached through a selector (the spike's shared copy). Remainders
that cannot be reached are pruned. Calls the continuation does not resume go
to the program's own functions through imports resolved from
`__wpk_fork_function_catalog`.

Continuations depend only on `(F, k)`, never on the stack shape, so the
generator caches them per program and site. A resume needing new sites
generates one module for the missing ones. Recursion shares one function.

### The resume table and the leaf

The resume table `T` is a funcref table the host creates per program
instance (each pthread has its own instance) and the program imports. For a
stack of `n` frames the host sets `T[d]` to the continuation for frame `d`
and `T[n]` to a leaf thunk of the innermost call's type, then calls `T[0]`.
Continuations call through `T` only at the moment of resume; afterwards the
code runs as ordinary calls.

The leaf calls one typed host import. For fork it releases the frame chain,
and returns the result: the pid in the parent, `-errno` on failure, and 0 in
the child after it has posted its readiness and passed the commit gate
(today's `fork_replay_ready` / commit protocol, moved from the replayed
`kernel_fork` call to the leaf).

### Per consumer

| Case | Today | On demand |
|---|---|---|
| Child start | replay from `wpk_fork_resume_start` into `kernel_fork` | instantiate, restore module state and globals, generate, call `T[0]`; leaf returns 0 |
| Parent after fork | unwinds fully and replays | same path; leaf returns the pid |
| `fork()` fails | abort replay (state 3) | same path; leaf returns `-errno` |
| Frame storage fails mid-unwind | the live frame restarts its loop and replays committed frames | the landing resumes the frames below it in place and continues at `$after`; leaf returns `-ENOMEM` |
| Fork sink | the sink commits its frame, calls the boundary, replays itself | the sink's landing calls the boundary, which forks and resumes the frames below in place |
| Fork inside a catch | frame records the catch arm; replay rethrows into the handler | the call site is ordinary code inside the handler; the `exnref` local is restored like any reference. Legacy `try`/`catch` on the fork path is translated to `try_table` first |
| Fork from a pthread | child entered through `wpk_fork_resume_thread` | the thread start function is frame 0; the host treats its return as today |
| Borrowed vfork | child replays the parent's nodes without consuming them | continuations only read payloads, so the child resumes from the parent's frames and the parent resumes later from the same frames |
| dlopened side module | each module is an activation; the journal orders frames; resume tables are mirrored in every module | each module ships its own resume map; one generated module spans modules, importing each instance's functions and the exact globals, GOT entries, memory and table that instance was given. The child still recreates side modules at their original bases first. Cached continuations are keyed by module and dropped at `dlclose` |
| Local continuations (Ruby and D fibers) | in-body replay inside the instance, no host | the enter transport calls a host import that prepares `T` from the record's frames (cache hit after the first switch), then `call_indirect T[0]` from Wasm, so no JavaScript frame sits on the fiber's stack |

### Host surface

On the JavaScript hosts each process worker loads the generator as a Wasm
module (built from the same crate) on its first resume. The worker keeps its
program bytes, calls the generator, compiles the result, instantiates it
with imports taken from the program instance (function catalog, exported
globals, tags, memory, tables, the frame and reference imports it was given)
and fills `T`. Wasmtime links the crate natively. This replaces the
TypeScript rewind driver, the replay event journal, the resume catalog and
the resume-table mirroring. Policy (what to resume, the leaf result) moves
into Rust with the generator; the host keeps engine work: compile,
instantiate, table writes, the worker gate.

A forked child starts with the parent's cache: `WebAssembly.Module` objects
can be sent to the child worker with the fork launch.

### Code lifetime

A cached continuation module is kept while any stack might call it and
dropped under a per-program bound (WebKit charges compiled code against the
page budget). Dropping our reference is always safe: an engine keeps an
instance alive while its code is on a stack. A forking server's main loop
lives in generated code after its first fork; its next fork unwinds those
frames too, so nothing generated is pinned beyond the current stack.

## ABI

Program-visible: removed exports and imports (replay controls, resume
catalog and table, peek and next imports), new exports (private globals,
tags, `wpk_fork_resume_begin`), the new `T` import and leaf imports, the new
custom section, and the landing protocol. This needs an `ABI_VERSION` bump,
a regenerated `abi/snapshot.json`, and a rebuild of every fork-using package
and of the SDK. Old artifacts fail admission loudly, as today.

## Phases and gates

During the campaign both kinds of artifact exist on the branch: the
instrumenter gets an on-demand mode, and the host picks the resume path from
the artifact's capability section. The last phase deletes replay and the
mode switch.

1. **Instrumenter on-demand mode.** Per-call landings, no replay output, the
   resume map, the private exports, `wpk_fork_resume_begin`. Gate: Rust
   tests that validate output across the existing fixture corpus and check
   the map against the emitted bodies; a Wasmtime harness that runs capture
   and checks the saved frames.
2. **Generator crate.** Port and harden the spike's peeling. Gate: Rust
   differential tests under Wasmtime: for each fixture, run to the fork,
   capture, generate, resume, and compare the result and memory with an
   uninstrumented run; fork again from inside generated code.
3. **Host resume for main-program fork.** Child, parent and failed fork on
   Node and browsers. Gate: host fork tests, bash `( : )` and command
   substitution loops, CPython `os.fork()` and `subprocess`, on Node,
   Chromium, Firefox and WebKit.
4. **Remaining consumers.** References and exceptions in frames, legacy EH
   translation, storage failure, sinks, pthreads, vfork, side modules, local
   continuations (Ruby, D). Gate: the matching existing host tests, moved to
   on-demand artifacts.
5. **Flip.** Build every fork-using package in on-demand mode, delete replay
   emission and the TypeScript rewind driver, bump the ABI, update
   `fork-instrumentation.md`. Gate: full host test suite, POSIX and libc
   conformance suites, browser tests, and all benchmark suites on Node and
   browsers against `develop`.

## Risks and open questions

- Per-call `try_table` landings are new; their steady-state cost must be
  measured against today's single function-wide handler (expected zero-cost
  on all engines, not yet measured).
- Fiber switch cost for Ruby and D moves from in-instance replay to a host
  import plus a table fill; measure on a fiber benchmark before phase 5.
- Dropping the post-instrumentation `wasm-opt` pass changes package sizes;
  report the net change per package (expected a large net reduction).
- Generator memory: workers keep program bytes for generation. A later
  step can read function bodies on demand from the executable instead.
