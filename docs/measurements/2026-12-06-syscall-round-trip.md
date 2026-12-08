# Syscall round trip, 2026-12-06

The control is Automattic `develop` at `6cb69d76fc8645e46239a18b6c4962b33b898912`. PR #1839 was open during this run. The LÖVE startup record counts 54,460 1 KiB reads and 6,497 seeks before the audio changes. The Lua workload, archived assets and startup traffic differ from the isolated calls here. [PR #1839 measurements](https://github.com/Automattic/kandelo/blob/920e778a12834e41eb778f505e7d77466098ccb2/docs/measurements/2026-12-05-grouped-translator-fast-path.md).

## Baseline

The guest calls musl `getpid()` and `pread(fd, &byte, 1, 0)` against a one-byte tmpfs file. It checks the PID and byte on every call and measures batches of 10,000 syscalls using its monotonic clock. Each engine ran three fresh dedicated kernel Workers per backend. Each had a dedicated guest Worker and five batches per syscall. The order alternated ordinary/grouped and grouped/ordinary. The browser fixture applies the production relisten batch of one. Node uses its default of 64. The fixture compiles one SDK program, transforms it with the production grouped translator, and uses the same kernel and image helper for the two executables. The integration fixture bypasses session boot, UI and application activity. The Node adapter starts the bundled process entry directly for this fixture. Startup is outside the timed batch.

The host was a Mac15,11 with an Apple M3 Max, 14 CPUs and 36 GiB RAM, running macOS 27.2.1 build 26B131. Package provisioning and other worktrees contributed to the load. The values are medians of batch means, in microseconds per call. Load is the observed one-minute system load average at the start and end of the three Worker runs. Browser releases are the Playwright engine builds.

| Engine | Backend | Load | getpid | pread |
| --- | --- | ---: | ---: | ---: |
| Node v24.22.1 | Ordinary | 21.9–27.0 | 32.2 | 32.7 |
| Node v24.22.1 | Grouped | 20.7–25.6 | 52.2 | 50.5 |
| Chromium 159.0.8154.6 | Ordinary | 28.0–30.5 | 17.1 | 21.4 |
| Chromium 159.0.8154.6 | Grouped | 27.0–30.5 | 33.5 | 34.1 |
| Firefox 159.0 | Ordinary | 17.3–19.8 | 33.6 | 37.3 |
| Firefox 159.0 | Grouped | 17.3–18.9 | 113.1 | 74.4 |
| WebKit 27.2 | Ordinary | 16.3–18.1 | 19.0 | 26.4 |
| WebKit 27.2 | Grouped | 15.8–18.1 | 37.3 | 38.4 |

The fixed input hashes and each run's load and batch measurements are in [the sample record](2026-12-06-syscall-round-trip.json). These numbers describe this host and these workloads. In particular, Firefox grouped `getpid` and `pread` have different hot paths and showed high run-to-run variation.

## Phase timings

The separate phase build inserts clock reads into copied libc glue and kernel Worker source at bundle time. It records the guest's request header and notify, the kernel's first ready-channel check, entry into channel dispatch, the scratch-bound Wasm handler invocation, the host's result preparation and first reply notify, and the guest's wait exit and return. For the grouped backend, publication uses the Rust-selected wait queue and can notify the waiter node, queue lock and physical status word. The first-notify timing covers the first of those native calls during reply publication. Guest return includes the remaining libc bookkeeping through its return-value check.

Browser Worker clocks are quantized and can have different offsets. Some signed directional estimates are negative. The *combined crossings* column adds request-to-ready and reply-notify-to-guest-wake so the inter-Worker offset cancels. It includes the first reply notify. On the request side it includes delivery by either native `waitAsync` or an already-pending relisten task. Consequently it cannot be read as an engine-only wake time. *Ready to dispatch* measures the reader's time between seeing PENDING and entering the selected channel, including any subsequent task hop. The *Wasm handler* column brackets the host invocation of `kernel_handle_channel` and includes its boundary checks. It is an upper bound on the handler's Rust work.

| Engine | Backend | Load | Guest write + notify | Worker crossings | Ready to dispatch | Host dispatch | Wasm handler | Host completion | Reply notify (included in crossings) | Guest return | Total |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Node | Ordinary | 4.6 | 2.1 | 12.3 | 2.5 | 5.0 | 1.8 | 7.1 | 1.2 | 0.7 | 31.6 |
| Node | Grouped | 4.6 | 1.7 | 19.0 | 7.6 | 16.0 | 1.5 | 14.7 | 1.4 | 0.9 | 61.4 |
| Chromium | Ordinary | 4.6 | 2.7 | 14.9 | 5.0 | 4.1 | 1.8 | 5.5 | 1.3 | 0.8 | 34.8 |
| Chromium | Grouped | 4.6 | 1.9 | 24.1 | 1.7 | 12.7 | 1.3 | 10.8 | 1.2 | 1.0 | 53.5 |
| Firefox | Ordinary | 4.2 | 0.7 | 13.6 | 4.0 | 7.7 | 2.5 | 9.8 | 1.0 | 0.4 | 38.7 |
| Firefox | Grouped | 4.2 | 1.8 | 16.5 | 3.3 | 24.8 | 2.0 | 21.9 | 1.0 | 0.5 | 70.7 |
| WebKit | Ordinary | 4.1 | 3.9 | 19.7 | 5.2 | 5.2 | 2.0 | 5.3 | 1.5 | 0.4 | 41.6 |
| WebKit | Grouped | 4.1 | 1.2 | 12.4 | 1.1 | 16.2 | 1.5 | 11.8 | 1.4 | 0.6 | 44.7 |

In this pass, Node's ordinary guest averaged 5.3 µs from request notify to kernel readiness and 7.0 µs from reply notify to guest wake. The grouped guest averaged 9.4 and 9.6 µs respectively. Node was at load 4.6 for both. An earlier grouped trace at load 17.5 had 105.6 µs in combined crossings. The low-load retest brought that to 19.0 µs.

These are instrumented arithmetic means from 1,000 measured calls per Worker after 1,000 warm-up calls. The temporary time reads add work, including the guest probe import and its allocation. They can change which side wins the race between request publication and relistening. An earlier 5,000-call phase pass completed on Node, Chromium and Firefox. Its WebKit ordinary guest timed out before printing. The shorter phase trace completed on both WebKit backends.

## Worker scheduling and the engine boundary

The standalone probe uses two native Workers and a single shared status word. There is no Kandelo code in the worker. It measures blocking `Atomics.wait` on both legs, unbounded and bounded `Atomics.waitAsync` on the receiver, and unbounded async wait with `MessageChannel` turns around callback dispatch and rearming. The caller verifies each reply, and the receiver verifies each request. The browser harness runs in a cross-origin isolated page. Each engine/mode has three runs, each with 1,000 warm-up and 10,000 timed handshakes. The values below are medians of the three means, in microseconds. Browser probe timestamps use the same engine versions as the guest measurements.

| Engine | Load | Blocking | Unbounded async | Bounded async | Unbounded async + task turns |
| --- | ---: | ---: | ---: | ---: | ---: |
| Node | 31.2–33.3 | 6.2 | 9.3 | 8.8 | 11.0 |
| Chromium | 33.3–33.3 | 7.2 | 8.7 | 8.9 | 11.8 |
| Firefox | 35.6–37.8 | 12.7 | 31.6 | 48.0 | 75.6 |
| WebKit | 41.2–44.1 | 8.4 | 19.2 | 220.9 | 21.5 |

WebKit's five-second timeout on the receiver's `waitAsync` changed the measured wake cost even though none of those waits timed out. Production's idle channel listeners use the unbounded form. This is an observed scheduling cost of the tested engine build. The probe provides no evidence of a specification violation. It is a performance boundary and has no runtime-workaround registry entry.

The actual request path makes no polling loop around the channel. Browser relistening uses a MessageChannel polyfill with a fairness yield every four milliseconds of continuous work. The polyfill can use `scheduler.yield()` or a timer fallback. Those turns can affect request latency even though `getpid` itself sets no syscall deadline. More than 99% of grouped browser calls in the lower-load trace were already pending when the relisten task ran. This was also true for 93% of ordinary Firefox calls, compared with under 2% of ordinary Chromium and WebKit calls. Whether the next guest request is already pending when the kernel relistens depends on the engine and workload.

## Experiments

The screening runs used five 3,000-call batches per operation, with fresh Workers for each arm. Each cell is the median getpid batch mean. Values in parentheses give the one-minute load range. The batch means for both getpid and pread are in the sample record.

| Engine | Backend | Wait-loop control | Wait-loop trial | Batch 8 | Transport control | Reused completion frames | Dispatch on native wake |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Node | Ordinary | 33.6 (14.8–16.9) | 35.1 (12.3–13.5) | 31.5 (13.9–14.4) | 31.0 (12.9–19.9) | 32.1 (16.8–18.3) | 25.5 (23.3–24.3) |
| Node | Grouped | 44.7 (14.5–16.9) | 66.8 (12.3–13.3) | 54.2 (14.4–14.4) | 48.7 (13.5–19.9) | 48.9 (18.3–18.3) | 50.6 (23.3–23.3) |
| Chromium | Ordinary | 19.4 (14.8–17.2) | 17.8 (12.2–13.5) | 21.2 (13.9–13.9) | 19.9 (12.9–19.7) | 25.4 (16.8–16.8) | 18.4 (24.3–24.3) |
| Chromium | Grouped | 35.3 (14.8–17.2) | 32.9 (12.2–13.5) | 35.2 (13.9–13.9) | 33.8 (12.9–19.7) | 33.5 (16.8–16.8) | 30.8 (24.3–24.3) |
| Firefox | Ordinary | 54.8 (14.1–15.5) | 52.9 (13.1–13.1) | 30.6 (13.8–14.0) | 32.5 (13.7–19.4) | 36.5 (19.2–19.4) | 31.2 (21.5–22.4) |
| Firefox | Grouped | 78.3 (14.1–15.5) | 132.8 (12.8–13.1) | 66.6 (13.8–13.8) | 66.3 (14.3–18.6) | 59.8 (19.4–19.4) | 83.0 (21.5–21.5) |
| WebKit | Ordinary | 26.3 (13.8–14.2) | 26.6 (12.5–12.8) | 30.7 (13.3–13.6) | 23.3 (15.5–17.7) | — | 25.0 (20.4–20.4) |
| WebKit | Grouped | 36.7 (14.2–14.2) | 42.0 (12.5–12.5) | 42.8 (13.3–13.3) | 36.6 (15.5–17.7) | — | 38.1 (20.4–20.7) |

- **Wait loop.** The temporary glue used an atomic status load after the first wait, then waited again only if PENDING persisted. Both grouped Firefox trials were slower than either control in this screen. In a lower-load repeat, grouped getpid changed from 48.5 to 49.4 µs on Node (loads 2.2 and 4.0) and 64.3 to 65.1 µs on Firefox (loads 2.3 and 4.7). Both are overlapping results. WebKit had an ordinary guest timeout in two controls and in one trial. The measured variant provides no repeatable portable gain.
- **Relisten batch of eight.** This changed Node from 64 and the browsers from one. The screen moved some results in opposite directions and increased WebKit latency on both backends.
- **Reused completion frames.** The grouped transport reused detached request/reply storage under its existing exclusive lease. This removes buffer churn without changing the wire. Chromium, Node and Firefox showed mixed small changes across getpid and pread. The ordinary WebKit guest timed out before the grouped trial. Since the changed codec only serves grouped guests, that timeout does not isolate the codec.
- **Dispatch on native wake.** This elided one browser dispatch task after the native wait settled while retaining the task to relisten after reply. Chromium improved in the screen. Firefox's grouped round regressed and the WebKit results overlapped the controls. The grouped Firefox regression coincided with higher load. To qualify this approach, measure ordinary and grouped contention with worker messages and timers.

The experiments support further work on grouped setup and completion. The tested candidates gave no repeatable improvement across all backends and engines. The patch adds diagnostics and measurement records. The timing variants remained experimental.

## Application benchmarks and conformance

All nine standard application and throughput suites completed three baseline rounds each on Node and Chromium. The runs used the standard `benchmarks/run.ts` entry point, with one suite selected at a time so the remaining suites could run while WordPress inputs were being provisioned. The inventory was syscall I/O, stdin throughput, process lifecycle, spawn scratch, WordPress, and the four MariaDB Aria and InnoDB suites. The fork suites used the default sparse copy mode.

The initial all-suite preflights stopped for missing inputs. WordPress and the wasm64 InnoDB runs hit disk exhaustion during provisioning and execution respectively. The baseline inventory completed after reclaiming checkout-local build space and materializing the WordPress package in the source-only projection. The runner JSON for the 18 successful suite/host combinations is retained under `.context/syscall-round-trip/applications/`.

The selected channel-listener, wait and group transport tests passed 68 cases. libc-test passed the two selected regressions, `raise-race` and `pthread_cancel-sem_wait`, on Node and Chromium. Open POSIX passed all 30 selected `raise`, `sigaltstack` and `sigprocmask` cases on both. The Sortix signal selection on both passed 33, skipped two implementation-defined cases, and failed `sigaltstack-raise` with exit 139 on the control. The Chromium conformance rerun used a shell resolver bundle regenerated from this checkout after the committed bundle rejected the current Bash artifact. The checked-in bundle was restored afterward.

The conformance and application runs cover the control revision. A production candidate and its application after run remain outstanding.

## Follow-up options

- For grouped dispatch, prototype a single Rust-owned capture and dispatch operation. It must preserve the exact channel generation, the completion token, stopped and terminal states, and the signal barrier. Measure how much it removes from host dispatch and require the host adapter version and ABI snapshot checks for a new wire command.
- For ordinary calls, measure kernel export and signal-completion batching independently from the event-loop scheduler. A candidate must continue to publish signals, copy-outs, shared mappings and wakeups in order. Include contention with timers, worker messages and blocked syscalls alongside the steady single-guest probe.
- For cases dominated by engine wake or event-loop latency, qualify scheduling options on all three browsers under both sparse and continuous requests. The isolated blocking-wait control estimates the cost of a different waiting primitive. Blocking the actual kernel Worker would prevent it from serving platform messages while idle.

## Reproduction

From a checkout with the kernel and SDK built through the development shell:

```bash
scripts/dev-shell.sh bash -c '
  node apps/browser-demos/node_modules/@playwright/test/cli.js test \
    --config benchmarks/syscall-round-trip/playwright.config.ts --reporter=line
'
scripts/dev-shell.sh bash -c '
  KANDELO_SYSCALL_PHASES=1 KANDELO_SYSCALL_PHASE_COUNT=1000 KANDELO_SYSCALL_ROUNDS=1 \
  node apps/browser-demos/node_modules/@playwright/test/cli.js test \
    --config benchmarks/syscall-round-trip/playwright.config.ts round-trip.spec.ts --reporter=line
'
```

Use `atomic.spec.ts` to run only the isolated handshake. The standalone worker is [atomic-worker.mjs](../../benchmarks/syscall-round-trip/atomic-worker.mjs). Build the SDK and sealed kernel projection with `./run.sh build kernel`. The source-only projection supplies the kernel and image helper. Playwright's three engines must be installed for the checkout's browser test runner.
