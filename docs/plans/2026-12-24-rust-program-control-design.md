# Program Control in Rust: Design and Plan

Status: **approved by the maintainer on 2026-12-25; steps 1 to 6 are
implemented, and step 7 is in review.**
See [Decisions](#decisions). The [whole plan](2026-12-25-host-typescript-to-rust.md)
extends it to the rest of the host. It continues Frontier D of the
[Rust-first design](2026-08-25-rust-first-runtime-design.md), which left fork
and exec for last.

## Goal

Kandelo's Rust kernel should decide how programs start, change and end. The
JavaScript hosts should only do what needs a JavaScript engine: create
Workers, memories and modules, pass messages, and report what happened.

What that gives us:

- **One implementation.** Node and the browsers each have their own copy of
  the launch and exit code. About 2,900 lines match, and the copies drift.
- **Correct state.** Today TypeScript keeps a second set of facts about each
  process (stopped, replaced, reaped, starting) beside the kernel's own.
- **Real tests.** A state machine in Rust can be run through every order of
  events without a browser. Those orders are where our launch and exit bugs
  have been.
- **Other engines.** The Wasmtime host can run fork, exec and exit through
  the same code.

It must not make launches slower. See [Launch time](#launch-time).

## Where we are

There are already two systems:

| | Ordinary programs | Programs in memory groups |
|---|---|---|
| Who decides the order of steps | TypeScript | Rust |
| Kernel gives | answers to single questions | the next step to perform |
| Host does | everything else | that step, then reports the result |
| Covers | everything | wasm32 only; no vfork, no WASI |

So the pattern is proven here. It has one flaw not to copy: each kind of
launch has its own set of numbered commands (37 for fork and threads alone,
others for root, exec and exit) and its own loop in TypeScript, about 1,600
lines in all. Extending it as it stands would add yet another set.

TypeScript in scope, in approximate lines:

| Area | Lines |
|---|---|
| Launch handlers in the Node and browser entries | 2,200 each, 93% the same |
| Exit and teardown in the two entries | 850 and 1,000 |
| Launch and exit code in `kernel-worker.ts`, groups included | 6,900 |
| Process memory admission and retirement | 1,400 |
| Fences, generations, vfork lifetime, thread slots | 1,350 |

Already in Rust: process and thread ids, credentials, file actions, finding
the target, `#!` parsing, exec commit, exit status, choosing the signal for a
crash.

## Approaches considered

1. **One program-control machine in the kernel (chosen).** The kernel holds
   one record per operation. The host reports facts and performs effects.
   This is what groups do, with one shared vocabulary.
2. **A separate Rust module that only manages programs.** It would keep
   working while the kernel is busy or has crashed. But process state would
   then have two owners, which is the problem we are trying to remove.
3. **Translate the TypeScript to Rust with JavaScript bindings.** The mirrors
   and the async ordering would move over unchanged, and the Wasmtime host
   could not use any of it.

## Design

### Operations, facts and effects

`crates/runtime-core/src/program_control/` holds the machine. It knows
nothing about JavaScript. Its core is one function:

```rust
fn report(&mut self, fact: Fact, now: Time, out: &mut Effects) -> Result<(), Errno>
```

- An **operation** is one start, replacement or end of a program or thread.
  It has an id that is never reused, the process and its exec generation, and
  a phase.
- A **fact** is something the host saw. A fact is never a request to decide.
- An **effect** is something only the host can do.

The same facts and effects serve every kind of operation and both memory
backends:

| Effects (kernel → host) | Facts (host → kernel) |
|---|---|
| create memory; copy memory; release memory | memory ready; memory refused; memory collected |
| compile program | program compiled; compile failed |
| start Worker; send to Worker; end Worker | Worker ready; fence received; Worker failed; Worker gone (proven or not) |
| set timer; clear timer | timer fired |
| wait for file content | content ready; content failed |
| complete a system call; tell the embedder | (none) |

Memories, modules and Workers are named by ids the kernel issues. The host
keeps one map from id to object and nothing else about a process.

### Effects come in ordered lists

A kernel entry returns a list of effects, and the host performs the list
without yielding. That matters for exec: committing the new program and
starting it must happen with nothing in between. Today a TypeScript rule
about "no `await` here" protects this. With a list, Rust states it.

Effects that finish later (compile, start Worker, timer) report a fact when
they do. Everything else has finished when the list has.

### Facts are safe to repeat and to arrive late

The kernel can be busy when a fact arrives. The host then queues the fact, in
order, and delivers it on the next entry. A fact for an operation or
generation that has ended is ignored, which replaces today's rechecks after
each `await`. An effect that fails is itself a fact, so rollback order is
decided in one place.

### The host side

One shared file, `host/src/program-driver.ts`, performs effects and reports
facts. It replaces the handlers in both entries. Each host supplies a small
platform object: create and end a Worker, create a memory, compile a module.
Real engine differences are values in it, for example that ending a Node
Worker proves it stopped and ending a browser Worker does not.

Target: under 1,000 lines for the driver and 200 for each platform.

### What stays in JavaScript

| Stays | Why |
|---|---|
| Worker, memory, module and message-port objects | Only the engine has them |
| The Worker supervisor's rule about never ending a Worker that holds the kernel lock | It must work while the kernel is blocked |
| The spare Worker pool | A few lines, inside the supervisor. Workers are never reused |
| Waiting for WebKit to collect instances | Garbage collection is not visible to Wasm |
| Ending everything after the kernel itself crashes | No kernel is left to ask. The driver ends every Worker in its map and makes no decisions |
| The page's own time limit on shutdown | The page must be able to give up on a stuck Worker |

### Process memory

The rules on how many memories may exist and how fast ended ones may be
replaced move to Rust as plain counting. The host supplies the limits for the
engine and reports refusals. #2079's rule is the starting point.

### Launch time

A fork or a small command takes 6 to 8 ms on Node and 8 to 22 ms in browsers,
each with a new Worker (Workers are never reused). The new design adds around
ten kernel entries inside the kernel Worker, each a Wasm call and no message,
and removes repeated parsing and checks. I expect no measurable change, but
this has to be shown, not assumed:

- Every step is timed before and after on Node, Chromium, Firefox and WebKit:
  one command, a fork, pipelines of two and four, commands after a pause, and
  the shell script.
- A step that makes any of them more than 3% slower is not finished.

### Versions

The kernel and host change together, so each step raises
`HOST_ADAPTER_VERSION`. Program ABI does not change; no program is rebuilt.

## Plan

Each step is one PR or a short stack, works on both hosts, and **deletes the
TypeScript it replaces in the same step**. At no point do two owners decide
the same thing. Ending comes first, because every failed launch also ends
through it.

| Step | Moves to Rust | Deletes |
|---|---|---|
| 0 | Nothing. Merge the open launch and teardown PRs, which touch the same code | |
| 1. Ending | Exit, death by signal, crash, forced end, machine shutdown; the driver and the fact/effect format | Both entries' exit code, the generation ledger, fence waiting |
| 2. Memory | Admission, refusal, pace of replacement | Most of `process-memory.ts` |
| 3. Exec input | Reading `argv` and `envp`, the `#!` chain, waiting for file content, the fork-instrumentation check, memory layout | `exec-target.ts`, the duplicate Wasm parsing in the kernel Worker |
| 4. Threads | `clone`, thread slots, early thread exit | `handleClone` twice, the slot allocator |
| 5. Exec, spawn, first program | The shared launch, commit and handoff, stopped and stale starts | Five handlers twice, the stop and handoff mirrors |
| 6. Fork and vfork | Clone order, replay permission, rollback, vfork lifetime | Three handlers twice, `vfork-lifetime.ts` |
| 7. Memory groups | Groups become a memory backend of the same machine | The four group vocabularies and their TypeScript loops |
| 8. Close out | Nothing new | Leftover mirrors; docs brought up to date |

After step 6, `kernel-worker.ts` should hold no process state that the kernel
also has.

What step 1 settled for the later ones:

- The host names a program for now, with a number it never reuses. The kernel
  can issue the ids once it starts programs (step 5).
- Only programs that are ending are known to the machine, so a launch makes no
  extra kernel call yet.
- Facts only change what is known; one function then moves each program as far
  as that allows. Order, repeats and late facts need no code of their own.
- Browsers make a new launch wait until ended programs are fully gone, and Node
  does not. Step 5 has to decide which is right.

What step 4 settled:

- The kernel hands out a thread's memory and reads the `clone` request itself.
  A thread is one kernel call to make, one to undo and one to end, so it needs
  no operation of its own in the machine.
- The Wasmtime host starts and ends threads with these calls.

### Checks for every step

- Rust tests that feed the machine every order of the facts that can race: a
  signal, a Worker failure, an exec, a timer and shutdown, at each phase. The
  test host checks that each memory and Worker is released exactly once, and
  that every blocked parent wakes.
- The existing Node and browser tests for that area, in all three engines.
- The parts of the browser memory gate that cover ended programs.
- Launch timings, as above.
- From step 4, the Wasmtime host runs the same operation through the same
  effects.

### Risks

- **Large moves in a busy file.** `kernel-worker.ts` changes daily. Steps are
  kept short and merged as they pass, not collected on a long branch.
- **Hidden differences between the hosts.** I found several with no stated
  reason, such as browsers waiting for Workers one at a time and Node waiting
  for them together. Each is listed in its PR with the choice made.
- **WebKit and lost facts.** If a Worker never reports, only a timer can move
  the operation on. Every wait for a fact therefore has a deadline in Rust.

### What the later steps settled

- **Memory (2).** The kernel decides when a program gets memory, grows and
  clears it, and fills mappings, so `mmap`, `mremap` and `shmat` finish in one
  call.
- **Exec, spawn, first program (5).** One `ProgramLauncher` starts every program
  on Node and in browsers, and the kernel issues the ids. Browsers no longer
  make a launch wait for ended programs: the memory budget holds it back when
  too many memories pile up.
- **Fork and vfork (6).** The Wasmtime host forks and vforks programs too.
- **Memory groups (7).** A group has no launch, thread or exit code of its own.
  It does only what is special there: it finds a place for the program, lets the
  other threads stand still, and copies or maps pages.

## Second track: Rust inside each program's Worker

This is the idea of a compiled module with specific host bindings. It follows
the plan above and does not hold it up.

Each browser Worker parses about 612 KB of JavaScript before it can run a
program. That costs 9 ms in Chromium, 27 in Firefox and 11 in WebKit, against
1.6, 4.5 and 1.4 for an empty Worker. A 5 MB Wasm module that is already
compiled adds at most 0.3 ms.

About 41% of that code is for fork, 15% for loading libraries and 4% for
WASI. Most of it is reading, checking and arranging bytes, which Rust can do.
Creating instances, holding function and object references, and catching
crashes must stay in JavaScript.

| Step | What |
|---|---|
| A | A `process-runtime` module, compiled once and sent to each Worker: reading a program's sections, layout, startup data |
| B | The byte formats used by fork: frames, state, event log |
| C | The library archive that a fork child reads |

System calls already run without JavaScript, so this track is about shared
code and start time, not call speed. Each step is timed as in the plan above.

Loading rarely used code (WASI, library loading) only when a program needs it
is left out on purpose. We build what we need first, then measure what a
Worker still loads and decide.

Node no longer needs this as much: V8's code cache brings a Worker's start
from 22 ms to 13, where an empty one takes 12. Browsers offer no such cache
to a page.

## Decisions

Made by the maintainer on 2026-12-25:

1. **Memory groups move last** (step 7). Ordinary programs define the shared
   vocabulary, and groups keep working meanwhile.
2. **A parent is told that its child ended before the child's Workers have
   stopped**, for ordinary programs and for groups. The parent continues
   sooner, and the memory still counts as in use until the Worker is gone.
   Groups report it after today, and change in step 7.
3. **Step 1, how programs end, comes first.** Loading Worker code on demand is
   a premature optimization and is decided later.
