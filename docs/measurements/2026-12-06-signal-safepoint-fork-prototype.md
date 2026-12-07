# Signal safepoint fork prototype

The native fork instrumenter replayed a handler fork through an interrupted
loop on Node, Chromium, Firefox and WebKit for wasm32 and wasm64. When the
selected handler's fork child was proved to exit, the existing sink analysis
left the interrupted loop and its callers outside the capture closure. The
generic full-capture transform adds replay checks on every loop iteration,
even after the standard post-optimizer. The full path therefore needs a
dedicated lowering to satisfy the target of one load and branch on the idle
backedge. [Design plan](../plans/2026-12-06-asynchronous-signal-safepoints.md)

## Correctness and emitted code

The fixtures spell the poll in WAT and pass the linked module to the native
instrumenter. An immutable table slot selects a returning handler or an
exit-only handler. A mutable selector exercises the conservative case. The
poll can interrupt a loop with live locals and a value on its Wasm operand
stack. The fixture host emulates the fork transport and linked-frame journal.
It copies memory into a fresh Wasm instance for the child and uses the actual
instrumenter's resume catalog and generated handlers. Rust signal delivery,
libc handler frames, address-space copy-out, and the package build are outside
this fixture.

| Handler target | Planned functions in the capture closure | Frames captured on the exercised path | Child outcome |
| --- | ---: | ---: | --- |
| Returning, full closure | 6 | 5 | Returns into the loop with the right locals and operands |
| Returning, with sink analysis | 6 | 5 | Returns into the same continuation |
| Exit-only, full closure | 6 | 5 | Exits with status 83 |
| Exit-only, with sink analysis | 2 | 1 | Starts at the sink and exits with status 83 |
| Unresolved at build time, with sink analysis | 6 | 5 or 1 | Returning target replays the loop. Exit-only target stops at its own proved boundary. |

The table describes the register fixture on both pointer widths. Every
returning child and parent produced the same final checksum as the no-poll
module, despite the distinct fork return values. Each resumed with exactly one
handler dispatch and one execution of the root prefix. A separate fixture
announced readiness from inside Wasm and kept spinning until a second agent
published the work word. All 144 runs passed, with nine independent workers
for each combination of host, width and handler target. This exercised a
cross-worker store while Wasm was active. The fixture used a work flag and a
mock fork import, so it established neither signal transport nor kernel
delivery latency.

The plain poll and the proved sink both leave the register loop with one
atomic load and one conditional branch for the check. In the full transform,
the loop reads the replay state, conditionally enters its replay landing,
and spills the live operand before the slow arm. Binaryen's standard `Os`
post-optimization still leaves the replay-state read and spill inside the
loop. At wasm32, the unoptimized exit-only artifact dropped from 6,997 to
6,087 bytes with sink analysis. At wasm64 it dropped from 7,074 to 6,149 bytes.
The tiny fixture includes fixed fork helper code, so these sizes do not
predict package growth or stack depth.

## Focused timings

Source revision `aa8a02e27245669506d39f598da8f03e1a002675` matched `develop`
at measurement. The machine was an Apple M5 Max on macOS 27.2.1. Node v24.22.1
and Playwright 1.65.2 Chromium 159.0.8154.6, Firefox 159.0 and WebKit 27.2
ran one host at a time. Each workload ran in a dedicated worker using the
same inputs across variants. Each warm result is the median of nine timed
samples of five million iterations, with four warm-up runs after the first
invocation and alternating variant order. The timing builds disable the fork
tool's post-optimizer to expose the cost of its emitted shape. The separate
post-optimized disassembly checks whether the extra branches survive.

Times are nanoseconds per iteration. **Poll only** adds the atomic check and a
minimal slow arm. **Full capture** adds the generated continuation around a
returning handler. **Proved sink** is the exit-only handler with native sink
analysis. **Checkpoint** calls the existing compiled `vm_checkpoint` helper
with valid root and replica state. That column measures the helper in the
same loop and omits grouped address translation and the host runtime. Dashes
are wasm64 rows, where there is no existing grouped helper path to compare.

| Host | Width | Loop | No poll | Poll only | Full capture | Proved sink | Checkpoint |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| Node | 32 | Register | 1.17 | 1.17 | 1.18 | 1.17 | 1.58 |
| Node | 32 | Memory | 1.41 | 1.41 | 1.42 | 1.41 | 1.44 |
| Node | 32 | Calls | 1.17 | 1.17 | 1.64 | 1.17 | 2.97 |
| Node | 64 | Register | 1.17 | 1.17 | 1.19 | 1.17 | — |
| Node | 64 | Memory | 1.41 | 1.42 | 1.43 | 1.42 | — |
| Node | 64 | Calls | 1.19 | 1.20 | 1.89 | 1.18 | — |
| Chromium | 32 | Register | 1.17 | 1.18 | 1.18 | 1.18 | 1.43 |
| Chromium | 32 | Memory | 1.42 | 1.43 | 1.44 | 1.43 | 1.45 |
| Chromium | 32 | Calls | 1.17 | 1.18 | 1.42 | 1.18 | 2.66 |
| Chromium | 64 | Register | 1.17 | 1.17 | 1.18 | 1.18 | — |
| Chromium | 64 | Memory | 1.41 | 1.41 | 1.42 | 1.41 | — |
| Chromium | 64 | Calls | 1.17 | 1.18 | 1.50 | 1.18 | — |
| Firefox | 32 | Register | 1.34 | 1.64 | 1.89 | 1.60 | 5.01 |
| Firefox | 32 | Memory | 1.58 | 1.88 | 1.91 | 1.64 | 5.12 |
| Firefox | 32 | Calls | 1.36 | 1.68 | 5.78 | 3.24 | 10.16 |
| Firefox | 64 | Register | 1.36 | 1.66 | 2.00 | 1.64 | — |
| Firefox | 64 | Memory | 1.42 | 1.90 | 2.04 | 1.69 | — |
| Firefox | 64 | Calls | 1.36 | 1.66 | 6.14 | 3.21 | — |
| WebKit | 32 | Register | 1.20 | 1.20 | 1.20 | 1.20 | 2.60 |
| WebKit | 32 | Memory | 1.40 | 1.40 | 1.40 | 1.40 | 1.40 |
| WebKit | 32 | Calls | 1.20 | 1.20 | 1.60 | 1.20 | 4.20 |
| WebKit | 64 | Register | 1.20 | 1.20 | 1.20 | 1.20 | — |
| WebKit | 64 | Memory | 1.40 | 1.40 | 1.40 | 1.40 | — |
| WebKit | 64 | Calls | 1.20 | 1.20 | 2.20 | 1.20 | — |

The Firefox wasm32 register loop added 0.30 ns for the atomic poll. Its
full-capture call loop took 4.25 times the baseline, and the sink took 2.39
times baseline. On Node, Chromium and WebKit, the sink's median for that
call loop was within the observed baseline range. WebKit's 1 ms timer steps
are about 0.20 ns per iteration at this sample length. The matching rounded
medians cannot resolve a smaller difference. The WebKit full-capture wasm32
call samples were 1.60–2.20 ns per iteration, while the no-poll samples were
1.00–1.20. First invocation times differed more across variants. For
example, Node's wasm32 register loop ran in 5.85 ms without a poll, 21.05 ms
with the standalone poll and 26.92 ms with full capture on the first call.
Raw first-call times and warm samples are retained with the experiment.

## Implication for the design

The sink proof can keep a poll cheap when the chosen fork child cannot return
or jump into interrupted code. The fixture proves this for a single immutable
table target and exercises a conservative fallback for an unknown target.
Production deployment still needs sound registration, loader and exception
analysis. For returning handlers, the next emitter experiment should send
normal execution through the load and branch, keep spills and capture in
the taken arm, and dispatch replay to that arm before entering the normal
loop. This experiment did not establish that lowering for general Wasm
control flow.

The measurements cover isolated poll and replay shapes. Full benchmark suites
on Node and browser, package timings, Open POSIX signal validation, real
grouped copy-out, and stock PHP require an implementation and ABI-matched
artifacts. The reproducible sources, artifact hashes, raw results and
disassembly are retained in the worktree's `.context/signal-fork-prototype/`.
