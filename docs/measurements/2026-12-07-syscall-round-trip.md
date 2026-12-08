# Grouped syscall capture and dispatch, 2026-12-07

This experiment tests one fewer host-to-kernel Wasm call on the grouped syscall path. It continues the [syscall round-trip investigation](2026-12-06-syscall-round-trip.md) and uses its control, Automattic `develop` at `6cb69d76fc8645e46239a18b6c4962b33b898912`. This pins the SDK and workload inputs to the earlier investigation. The fetched `develop` tip was `ecc3ad0a1` during the experiment. The runtime patch applies to that tip. The results below are from the pinned commit.

## Change under test

For a fresh grouped channel request, the kernel already captures the syscall number and flags and claims a completion token before a separate host-to-kernel call authorizes dispatch. The prototype adds a completion operation that captures the request and authorizes dispatch in one Rust kernel entry. The resulting effect carries the caller's token. For automatic completion and the memory growth intrinsic, the operation returns the capture first. Progress on those paths can select another task's interrupt token, so the host must know the original token first. Already captured calls still use the existing dispatch operation. Ordinary requests use their existing path.

The experiment bumps the host adapter ABI from 48 to 49 to advertise the additional command. It keeps the guest ABI and completion record layouts. The host executes the effect returned by Rust on both Node and browsers.

## Method

The machine was a Mac15,11 with an Apple M3 Max, 14 CPUs and 36 GiB RAM, running macOS 27.2.1 build 26B131. Browser versions refer to Playwright builds. Load is the one-minute system load average at the beginning and end of the indicated Worker runs.

The guest checks the result of musl `getpid()` and a one-byte `pread()` from a tmpfs file. Startup is outside the timing interval. A new kernel Worker and a guest Worker run five 5,000-call batches per syscall. The four engines run serially. Both variants use the same ABI 49 kernel, image helper and guest bytes. At bundle time the split control selects the existing capture command, which returns a token before the host invokes dispatch. The combined arm selects the new command. The control and treatment use the same Node/browser relisten batch as the previous investigation.

The first comparison runs split, combined, combined, then split across the entire engine matrix. A paired comparison uses the same order inside one engine process. Each arm still starts fresh Workers. A separate instrumented comparison clocks 1,000 grouped `getpid` calls per Worker. The probe means include timing overhead and can change relisten behavior. Combined inter-Worker time adds request-to-ready and reply-notification-to-guest-wake so the clock offset cancels. First reply notify is included in that sum.

## Grouped end-to-end timings

Values are medians of ten batch means in microseconds per call. Load spans the paired split and combined runs. Both calls improved in each adjacent split/combined comparison on every engine.

| Engine | Load | getpid split → combined | pread split → combined |
| --- | ---: | ---: | ---: |
| Node v24.22.1 | 12.8–14.0 | 48.9 → 39.1 (−20.1%) | 50.6 → 40.7 (−19.7%) |
| Chromium 159.0.8154.6 | 14.0–14.6 | 33.8 → 31.1 (−8.1%) | 34.3 → 31.3 (−8.7%) |
| Firefox 159.0 | 12.7–13.1 | 67.2 → 58.6 (−12.7%) | 70.6 → 64.6 (−8.6%) |
| WebKit 27.2 | 13.3–13.7 | 36.7 → 33.9 (−7.7%) | 39.2 → 35.9 (−8.5%) |

The first comparison encountered load from 12.7 to 40.5 across hosts and arms. For example, grouped Node `getpid` batch medians in its two combined runs were 45.3 and 74.3 µs. WebKit's ordinary guest in the second split run timed out, so that run has no grouped result. The paired timings above use a smaller load range and all four engines completed them.

For reference, a separate control on the production ABI 48 used one fresh kernel Worker for each guest mode and 3,000 calls per batch. It was recorded before editing the runtime. Use the paired results for attribution since the baseline was taken under different load.

| Engine | Load | Ordinary getpid | Ordinary pread | Grouped getpid | Grouped pread |
| --- | ---: | ---: | ---: | ---: | ---: |
| Node v24.22.1 | 4.8–4.9 | 24.3 | 26.2 | 45.8 | 45.5 |
| Chromium 159.0.8154.6 | 4.9 | 20.4 | 26.3 | 33.0 | 37.0 |
| Firefox 159.0 | 4.8–5.0 | 31.3 | 35.9 | 63.6 | 72.8 |
| WebKit 27.2 | 4.4–4.6 | 35.7 | 37.7 | 39.3 | 40.1 |

## Grouped getpid phases

These are means in microseconds per call across two instrumented Workers per arm.

| Engine | Arm | Load | Guest write + notify | Worker crossings | Ready to dispatch | Host dispatch | Wasm handler | Host completion | First reply notify (included in crossings) | Guest return | Total |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Node | Split | 15.3 | 2.9 | 34.5 | 6.2 | 20.8 | 2.3 | 19.3 | 2.5 | 1.5 | 87.5 |
| Node | Combined | 15.3 | 2.0 | 19.5 | 6.4 | 12.1 | 1.6 | 15.8 | 2.6 | 1.2 | 58.6 |
| Chromium | Split | 15.3 | 2.6 | 20.7 | 2.1 | 13.1 | 1.4 | 12.6 | 2.1 | 1.2 | 53.8 |
| Chromium | Combined | 15.3 | 2.6 | 20.1 | 2.3 | 10.5 | 1.4 | 12.5 | 2.3 | 1.2 | 50.6 |
| Firefox | Split | 14.3–14.8 | 2.2 | 29.0 | 3.1 | 24.9 | 2.6 | 23.2 | 2.7 | 0.8 | 85.8 |
| Firefox | Combined | 14.3–14.8 | 1.7 | 19.1 | 2.9 | 16.9 | 1.9 | 21.9 | 2.2 | 0.6 | 65.1 |
| WebKit | Split | 13.9 | 1.5 | 15.2 | 1.8 | 16.4 | 1.4 | 15.4 | 1.8 | 0.6 | 52.3 |
| WebKit | Combined | 13.9 | 1.6 | 13.3 | 1.5 | 10.8 | 1.4 | 14.1 | 1.8 | 0.7 | 43.4 |

The directional clock estimates for the same samples are below. The request interval starts after guest notify. The reply interval starts before the first reply notify and ends after the guest's wait. The sum is less sensitive to cross-Worker clock offsets.

| Engine | Request notify to kernel ready, split → combined | Reply notify to guest wake, split → combined |
| --- | ---: | ---: |
| Node | 16.3 → 8.5 | 18.1 → 11.0 |
| Chromium | 6.8 → 11.5 | 13.9 → 8.6 |
| Firefox | 18.0 → 0.8 | 11.0 → 18.3 |
| WebKit | 3.9 → 9.1 | 11.3 → 4.2 |

Host dispatch decreased on all four engines. Changes in the Worker crossing phase also contribute to the observed totals. The Worker crossing phase measures runtime wake latency together with Kandelo scheduling. The timing logs retain both directional estimates, load before and after each Worker run, per-batch samples and input hashes in `.context/grouped-dispatch/`.

The durable [benchmark](../../benchmarks/syscall-round-trip/) selects the split control with `KANDELO_SYSCALL_SPLIT_CAPTURE=1` and phase measurements with `KANDELO_SYSCALL_PHASES=1`. The paired run bundles both variants and alternates fresh grouped Workers inside each engine invocation. The paired runner used for this record is retained alongside the logs.

```bash
scripts/dev-shell.sh env KANDELO_SYSCALL_ROUNDS=1 KANDELO_SYSCALL_ITERATIONS=5000 \
  node apps/browser-demos/node_modules/@playwright/test/cli.js test \
  --config .context/grouped-dispatch/paired.config.ts --reporter=line
```

Add `KANDELO_SYSCALL_PHASES=1` to collect the phase pass.

## Validation

The packaged kernel and host builds, generated ABI check and 131 grouped runtime-core unit tests passed. The real-kernel completion test exercises the new operation with a malformed automatic request followed by an accepted dispatch, confirms one hold for the call token, and continues into detach and wait. The selected grouped SDK pthread, exec handoff and native wait/exit probes passed.

The grouped channel transport and listener tests passed all 68 cases. The full grouped SDK configuration passed 189 of 194 cases. The failures had a common Worker lifecycle diagnostic, `Grouped Worker source is stopped or belongs to a different image`, while `kernel_exit` checked a retirement marker. The split command control reproduced that diagnostic in `exec-precommit-retire`, `exec-exit-finish`, and the forced-exit and native-wait-exit cohort tests. The combined rerun passed `exec-precommit-retire` and reproduced the other three. These controls use the same packaged kernel and switch only the relevant host command.

The fifth case, destroying an already stopped session, reproduced the same diagnostic intermittently in both arms. Four isolated trials per arm had one split failure and two combined failures. The sample is too small to estimate the effect on the failure rate. The grouped SDK failures leave the conformance gate open.

The selected libc regressions (`raise-race`, `pthread_cancel-sem_wait`) and POSIX signal cases passed on Node and Chromium, with 2 libc and 30 POSIX cases per host. The browser wrappers loaded a regenerated resolver bundle from test scratch. The Sortix signal selection passed 33, skipped two and failed `sigaltstack-raise` on each host, matching the baseline.

## Application benchmarks

The [baseline record](2026-12-06-syscall-round-trip.md#application-benchmarks-and-conformance) and candidate each completed three rounds of all nine standard suites on Node v24.22.1 and Chromium 159.0.8154.6. The candidate ran `benchmarks/run.ts` once per host with the rebuilt source-only image inputs and the default sparse fork copy mode. The table shows one runner median per suite. Runner JSON with artifact fingerprints and all metric comparisons is retained in `.context/grouped-dispatch/applications/`.

| Suite | Metric | Node before → after | Chromium before → after |
| --- | --- | ---: | ---: |
| syscall-io | syscall_latency_us (µs) | 39.61 → 36.04 | 35.47 → 22.52 |
| stdin-throughput | stdin_mbps (MiB/s) | 576.3 → 425.61 | 712.27 → 763.48 |
| process-lifecycle | fork_ms (ms) | 119.76 → 118.09 | 64.68 → 59.24 |
| spawn-scratch | spawn_ms (ms) | 107.08 → 105.98 | 59.97 → 54.77 |
| wordpress | http_first_response_ms (ms) | 3834.49 → 5170.8 | 211.73 → 103.95 |
| mariadb-aria | bootstrap_ms (ms) | 4296.49 → 3501.38 | 1762.22 → 1598.28 |
| mariadb-aria-64 | bootstrap_ms (ms) | 3659.95 → 4478.78 | 1784.8 → 1695.13 |
| mariadb-innodb | bootstrap_ms (ms) | 3595.1 → 3530.39 | 1707.13 → 1604.38 |
| mariadb-innodb-64 | bootstrap_ms (ms) | 3295.94 → 3548.91 | 1676.62 → 1634.09 |

The application runs occurred at different times and under different background load. In the independent candidate pass during image provisioning, Node stdin throughput measured 499.16 MiB/s and WordPress first response took 4,320.87 ms. Compare those with 425.61 MiB/s and 5,170.8 ms in the full candidate run before attributing the changes from the historical baseline. The paired grouped microbenchmark is the evidence for the speedup.

A separate Chromium WordPress check called the same suite with the ABI 49 kernel and the exact disk from the ABI 48 baseline. A test-only URL served the disk after verifying its SHA-256 against the baseline package record. The median after three rounds at load 6.5–6.9 was 8,642.11 ms for boot and 204.41 ms for the first HTTP response. The historical suite medians were 8,547.49 ms and 211.73 ms. The fresh image used in the table has a different SHA-256, so the frozen-disk result provides the same-input comparison for this workload.


## Remaining cost

After combining capture and dispatch, grouped completion measured 12.5–21.9 µs in the paired phase runs. The host sends a separate acknowledgment after Rust selects PUBLISHED or DISCARDED. A follow-up can test retiring the exact published token in the same Rust operation when it owns the completion and has no outstanding waiter observation. It needs to cover hold release, relisten, signal delivery and generation retirement, including a guest that publishes again immediately after notification.

For ordinary guests, the next experiment suggested by the baseline is to measure scheduling and Worker wakeups separately from completion. Any scheduling change needs contention cases with multiple ready channels, timers and blocked syscalls. The observed crossings include both Kandelo scheduling and runtime wake costs. See the [baseline handshake experiment](2026-12-06-syscall-round-trip.md#worker-scheduling-and-the-engine-boundary) for an isolated comparison.

## Retest on develop after the GPU integration

The worktree was fast-forwarded to Automattic `develop` at `ee55567d1d50cdadbd8c30f92251c65987b14093` and the prototype was reapplied. Develop's GPU changes reserve host adapter 50, so this prototype uses host adapter 51. The ABI check against develop confirmed the program ABI 56 digest is unchanged by this patch. The host and packaged kernel were rebuilt together.

Two upstream changes matter for interpreting the retest. The grouped translator fast path in `d549fabd8` reduces guest-side memory-access work. This prototype removes a Wasm entry from the host adapter's dispatch path. The grouped loader work in `346be54d8` also handles a cooperative stop without treating a retired memory source as a protocol error, addressing the path in the earlier lifecycle failures.

The retest uses the same Mac15,11 with a 14-core M3 Max, 36 GiB of RAM, and macOS 27.2.1 (26B131). Both timing arms share the rebuilt kernel (`a3950a44344634dc448ab73327200c66290b6787f60d28d5df761c3e1b9e00e6`) and SDK-built guest bytes. The comparison isolates the command switch on this source base. The application numbers above belong to the original base. The raw retest logs and fingerprints are in `.context/grouped-dispatch/develop-retest/`.

| Engine | One-minute load | Grouped getpid split → combined (µs) | Grouped pread split → combined (µs) |
| --- | ---: | ---: | ---: |
| Node v24.22.1 | 9.8–10.5 | 47.46 → 43.96 | 48.13 → 43.69 |
| Chromium 159.0.8154.6 | 10.5–10.7 | 30.52 → 30.55 | 32.34 → 31.05 |
| Firefox 159.0 | 9.0–9.9 | 64.04 → 59.65 | 70.06 → 63.61 |
| WebKit 27.2 | 8.8–9.0 | 37.57 → 34.09 | 39.92 → 35.71 |

These are medians of ten batch means per mode from split, combined, combined, split order within each engine. Three engines showed lower medians for both calls. Chromium `getpid` was flat to the precision of the experiment, and its `pread` median fell 4%.

The instrumented means below repeat the grouped `getpid` comparison with 1,000 calls in each of two fresh Workers per mode. All phase times are in microseconds. Worker crossings include the first reply notify.

| Engine | Mode | Load | Guest write + notify | Worker crossings | Ready to dispatch | Host dispatch | Wasm handler | Host completion | First reply notify | Guest return | Total |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Node | Split | 9.6 | 1.52 | 15.68 | 5.56 | 15.68 | 1.61 | 16.16 | 2.13 | 0.88 | 57.10 |
| Node | Combined | 9.6 | 1.66 | 20.65 | 7.25 | 12.50 | 1.69 | 15.88 | 1.87 | 1.01 | 60.65 |
| Chromium | Split | 9.4–9.6 | 1.81 | 22.83 | 1.71 | 12.86 | 1.26 | 11.68 | 1.21 | 0.94 | 53.10 |
| Chromium | Combined | 9.4–9.6 | 1.73 | 20.45 | 1.75 | 9.62 | 1.24 | 11.40 | 1.42 | 0.88 | 47.07 |
| Firefox | Split | 9.3 | 1.23 | 18.20 | 2.50 | 24.09 | 2.07 | 26.09 | 3.37 | 0.54 | 74.72 |
| Firefox | Combined | 9.3 | 1.22 | 18.49 | 2.64 | 16.70 | 2.22 | 22.92 | 2.71 | 0.54 | 64.73 |
| WebKit | Split | 9.0–9.1 | 1.51 | 13.45 | 1.66 | 15.71 | 1.60 | 14.87 | 1.60 | 0.57 | 49.37 |
| WebKit | Combined | 9.0–9.1 | 1.26 | 12.09 | 1.31 | 11.97 | 1.65 | 14.95 | 1.28 | 0.61 | 43.84 |

Host dispatch fell by 3.18–7.39 µs across the four instrumented engines. On Node, the crossings and ready-to-dispatch intervals more than offset that reduction in the instrumented total. Use the uninstrumented medians to judge end-to-end latency.

The separate ordinary and grouped guest smoke ran on Node and all three browsers with the combined build. It checked both syscalls on both guest modes. Its per-run medians and loads are in `samples.json` alongside both paired passes.

The ABI and standalone resolver checks passed. Runtime-core passed 4,235 tests with three ignored. The Wasmtime guest smoke passed. On Node, five files in the grouped integration configuration passed 149 tests, including the stopped-session and real-kernel command tests. The 49-case SDK file exceeded its 180-second fixture-compilation deadline twice when run as one batch. A test-only Vitest config split fixture selection into two batches and retained the normal setup and case deadlines. All 49 cases passed across those batches. The separate reruns of the five historical lifecycle failures passed. Chromium, Firefox and WebKit passed all 18 selected lifecycle cases, including the repeated forced-exit and native-wait-exit cases.

The nine application suites on each host were measured for the original prototype above. A new target-branch application comparison and broader conformance remain the acceptance work for adapter 51.
