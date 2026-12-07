# Grouped leaf-call checkpoint measurements

The grouped SDK translator now reuses a retained checkpoint for a bounded
direct call to an integer-only leaf. It keeps the original checked function
and appends one private copy when a call site qualifies. This measures the
grouped VM's existing stop and mapping-barrier checkpoints. POSIX signal
handler delivery still occurs at syscall boundaries.
[Grouped checkpoint contract](../shared-memory-groups.md#authority-and-admission)

## Cost of a covered call in a loop

The test loop performs a dependent multiply and add through a direct call on
each iteration. The baseline translator was built from
`aa8a02e27245669506d39f598da8f03e1a002675`. Both translators used the same
linked input and the same compiled grouped-memory helpers. The test uses
the grouped ABI's actual checkpoint and runs in disposable Workers with
fixed root and replica controls. In the baseline the loop header and the
leaf entry both poll. In the candidate the loop header polls and the call
uses the private copy.

On an Apple M5 Max, each engine ran 32 paired samples in alternating order,
with 5 million iterations per sample after warm-up. Timings exclude
instantiation and setup. Provisioning was active in the background.

| Engine | Before, ns/iteration | After, ns/iteration | Median paired reduction | Pairs improved |
| --- | ---: | ---: | ---: | ---: |
| Node.js 24.22.1 | 3.24 | 1.77 | 43.9% | 32/32 |
| Chromium 159.0.8154.6 | 2.71 | 1.51 | 43.8% | 32/32 |
| Firefox 159.0 | 12.07 | 5.66 | 52.4% | 30/32 |
| WebKit 27.2 | 4.50 | 2.80 | 37.5% | 32/32 |

Every engine produced the same computed result. For both artifacts, the
active busy-loop Worker acknowledged two distinct pause epochs and took the
checkpoint stop trap after the controller revoked its run word. This tests
the SDK's compiled checkpoint and its wire inputs with a fixture controller.

## Code size and SDK translation

The test artifact grew from 17,964 to 18,004 bytes. The function and code
sections added 19 bytes and the report added 21. The C version built with the
normal SDK and fork instrumentation grew from 37,447 to 37,487 bytes and
reported one redirected call. Both C builds exited successfully through the
real grouped kernel on Node, Chromium, Firefox, and WebKit.

The existing grouped fork, pthread, and forced-exit C fixtures produced
byte-identical outputs before and after. Their linked bodies had no calls
that met the rule. The Node forced-exit stress case failed during repeated
backing reuse on both builds with the same grouped Worker lifetime error.
Chromium also showed that error in a candidate forced-exit run of the
identical bytes, alongside passes in other runs.

All 13 translator tests and the ABI snapshot check passed. The single-run
fork and pthread cases passed under both ordinary and grouped Node launch,
and the single-run grouped forced-exit case passed in each browser. Full
application benchmark comparisons still require the benchmark programs and
package artifacts being provisioned through the normal build.

The test source, per-iteration samples, byte identities and replayable
worker driver are in `.context/grouped-checkpoint-coalescing/`. Run the
retained loop with `scripts/dev-shell.sh node --import tsx
.context/grouped-checkpoint-coalescing/measure.mjs` from the repository root
after installing the root JavaScript dependencies and Playwright browsers.
