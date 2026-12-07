# Split signal polls for returning fork handlers

The optimized wasm32 and wasm64 fixtures put one atomic load and one branch
at each idle poll. The handler call, replay checks, and operand capture sit
outside the hot loop. A child that forks inside the handler can resume and
return to the interrupted loop. This follow-up isolates the layout change
with the same returning handler in every timing variant.
[Design plan](../plans/2026-12-06-asynchronous-signal-safepoints.md) ·
[First prototype](2026-12-06-signal-safepoint-fork-prototype.md)

## Matched builds

The same linked code supplies the polling control and the conventional
capture variant. The **poll-only control** runs the atomic check and retains
the returning handler in the module. It bypasses the fork instrumenter and
is timed with the flag clear. **Generic capture** applies the current native
fork tool with sinks disabled. **Split capture** applies the same tool to a
source layout that branches out of the hot loop when the flag is set. All
three use Binaryen 133 `-Os` and the same constraint-analysis skip.

The split branch gives its destination the live Wasm operand through a typed
block result. The fork planner sees a normal call to the handler beyond that
block. The existing replay path reaches the suspended call with its saved
locals and operands and rejoins the loop after the handler returns. The
call-heavy fixture has a loop poll and a poll at the entry to a scalar rotate
helper. Its split variant moves the entry poll just ahead of that known leaf,
after computing the argument. A third poll in the cold code preserves the
entry check after a handler interrupted the loop poll. The idle iteration
still samples the flag twice, in the same order.

Inspection of the optimized disassembly checked all six loops. The inner
loop of the split layout reads only the flag global and contains one atomic
load and one conditional exit per poll. It has no continuation check, extra
staging local, frame store, or handler call. The only call in any split hot
loop targets the arithmetic leaf. The generic control still reads replay
state and contains the handler call inside the inner loop.

## Replay

Node v24.22.1 and Playwright 1.65.2 Chromium 159.0.8154.6, Firefox 159.0 and
WebKit 27.2 exercised the real instrumenter's replay code. A separate agent
published the work word after the guest reached its fifth remaining loop
iteration. The six busy cases per host and width pair are each repeated
three times. They cover register and call-heavy loop polls and the helper
entry poll, each with generic and split capture. All 144 passed. The parent
and fresh child finished with distinct fork return values and the expected
checksum. Each saw one handler dispatch and one root prefix. The generic
helper-entry variant captured six active frames. The split variant captured
five because the leaf poll runs at the call boundary. Every other tested
path captured five.

The host stands in for fork IPC and journals the generated frames. It copies
the captured bytes into a fresh Wasm instance and starts genuine rewind
there. The experiment exercises a work-word store, Wasm capture and fresh
replay. It supplies no POSIX signal queue, alternate stack, grouped copy-out,
or PHP runtime.

## Size

The table counts bytes from the optimized modules with the debug name section
excluded. Generic and split capture include the same fork ABI helpers. The
poll-only bytes show the size of this control fixture before those helpers
are added.

| Layout | Poll only | Generic capture | Split capture | Split minus generic |
| --- | ---: | ---: | ---: | ---: |
| wasm32 register | 248 | 4,607 | 4,585 | −22 |
| wasm32 memory | 266 | 4,624 | 4,619 | −5 |
| wasm32 calls | 266 | 4,874 | 4,780 | −94 |
| wasm64 register | 248 | 4,686 | 4,676 | −10 |
| wasm64 memory | 267 | 4,704 | 4,712 | +8 |
| wasm64 calls | 266 | 4,973 | 4,865 | −108 |

These cuts include optimizer effects and the lack of a capturable arithmetic
leaf in the split layout. They bound the size of these fixtures. Package-scale
growth still depends on how many functions and control regions need capture.

## Timings

The source revision was `aa8a02e27245669506d39f598da8f03e1a002675` on an Apple
M5 Max running macOS 27.2.1. Each table value is the median of nine warmed
samples in nanoseconds per iteration. The first run timed five million
iterations per sample, then repeated at twenty million. Each host ran alone
with one worker per workload. The variant order rotates between samples.
Cold times and sample ranges are available in the retained data.

| Host | Width | Loop | Poll only | Generic capture | Split capture |
| --- | ---: | --- | ---: | ---: | ---: |
| Node | 32 | Register | 1.215 | 1.222 | 1.215 |
| Node | 32 | Memory | 1.460 | 1.470 | 1.464 |
| Node | 32 | Calls | 1.210 | 1.940 | 1.215 |
| Node | 64 | Register | 1.217 | 1.224 | 1.215 |
| Node | 64 | Memory | 1.440 | 1.450 | 1.427 |
| Node | 64 | Calls | 1.214 | 2.149 | 1.189 |
| Chromium | 32 | Register | 1.174 | 1.179 | 1.169 |
| Chromium | 32 | Memory | 1.411 | 1.416 | 1.404 |
| Chromium | 32 | Calls | 1.173 | 1.820 | 1.174 |
| Chromium | 64 | Register | 1.174 | 1.173 | 1.176 |
| Chromium | 64 | Memory | 1.414 | 1.422 | 1.415 |
| Chromium | 64 | Calls | 1.173 | 1.866 | 1.168 |
| Firefox | 32 | Register | 1.607 | 2.175 | 1.646 |
| Firefox | 32 | Memory | 1.628 | 2.183 | 1.650 |
| Firefox | 32 | Calls | 3.255 | 4.552 | 3.123 |
| Firefox | 64 | Register | 1.619 | 2.152 | 1.644 |
| Firefox | 64 | Memory | 1.698 | 2.239 | 1.753 |
| Firefox | 64 | Calls | 3.247 | 5.444 | 3.128 |
| WebKit | 32 | Register | 1.150 | 1.200 | 1.150 |
| WebKit | 32 | Memory | 1.400 | 1.400 | 1.450 |
| WebKit | 32 | Calls | 1.150 | 1.900 | 1.150 |
| WebKit | 64 | Register | 1.200 | 1.200 | 1.150 |
| WebKit | 64 | Memory | 1.400 | 1.450 | 1.400 |
| WebKit | 64 | Calls | 1.200 | 2.850 | 1.200 |

On the call-heavy loop, the split layout took 31–58% less time than the
generic layout in the longer run. All eight call-heavy medians were within
4.2% of the poll-only control. The five-million-iteration run showed the
same ordering of generic and split times. Firefox's split wasm64 memory
loop took 3.2% more time than its poll-only control in the longer run and
4.0% more in the shorter run. WebKit quantizes the longer test at about
0.05 ns per iteration, so the small differences near that scale are
unresolved.

## Remaining implementation work

The production emitter needs to generate the split shape for general loops,
including typed loop parameters, nested catches, and live reference values.
The scalar leaf case demonstrates one way to preserve the call-heavy fast
path. Calls into functions with independent capture sites still need their
normal continuation edges. Production instrumenter coverage, ABI-matched
applications and the full benchmark suites remain separate gates.

Reproduction sources, module hashes, optimized loop excerpts and raw samples
live in the worktree's `.context/signal-fork-cold-poll/` directory.
