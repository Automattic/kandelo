# One-word grouped loop checkpoints

The grouped wasm32 translator emits one atomic load and a branch at a
loop header. The full checkpoint still runs at function entry and whenever
the loop sees a zero word. Rust publishes the per-replica idle value and
keeps the existing stop and pause words authoritative. The reserved word
is zero on older kernels, which selects the full checkpoint. The ABI 56
snapshot and supported program digest passed their checks.
[Grouped checkpoint contract](../shared-memory-groups.md#authority-and-admission)

The baseline uses the bounded leaf-call merge with an outlined checkpoint.
Both variants use the same linked source. The benchmark runs the emitted
Wasm in disposable Workers with fixed grouped control inputs. Each host
ran 36 paired rounds in alternating order after warm-up, with 20 million
iterations per sample on an Apple M5 Max. The loop returned the same
result on all engines. Timings exclude instantiation.

| Engine | Before, ns/iteration | After, ns/iteration | Median paired reduction | Pairs improved |
| --- | ---: | ---: | ---: | ---: |
| Firefox 159.0 | 5.755 | 1.691 | 69.9% | 36/36 |
| WebKit 27.2 | 2.450 | 0.950 | 61.2% | 36/36 |
| Google Chrome 158.0.8127.38 | 1.668 | 0.950 | 43.0% | 36/36 |
| Node.js 24.22.1 | 1.489 | 0.948 | 36.6% | 36/36 |

The translated benchmark grew from 18,004 to 18,030 bytes. The existing
SDK-built C loop grew from 37,487 to 37,723 bytes. The timing results apply
to the isolated loop.

All 129 Rust memory-group tests and 13 translator tests passed. The
synthetic Worker acknowledged two distinct pause epochs and stopped on
each engine with either an active idle word or a legacy zero word. The
busy-stop C fixture then ran through the actual grouped kernel. All 16
combinations of engine, old or new kernel, and old or new executable
showed progress before the signal and observed the guest remain stopped
after SIGKILL. The SDK loop and pthread cases passed all the same
combinations.

The broader forced-exit fixture intermittently failed in its first case,
while the child was blocked on a pipe. This reproduced with the baseline
as well as mixed builds. The matched new kernel and executable passed
that fixture on all four hosts. The separate busy-stop fixture reaches
the checkpoint independently of the blocked-pipe case.

The Wasm inputs, checksums, build and Worker drivers, raw timings, and
runtime outcomes are retained under `.context/group-checkpoint-idle-word/`.
