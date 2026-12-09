# Binding the task inside raw syscall dispatch

This experiment continues the [grouped syscall investigation](2026-12-07-deeper-grouped-syscalls.md) on Automattic `develop` at `398b290e0`. Both arms retain combined grouped capture and dispatch. The earlier grouped `getpid` execution prototype is disabled in both arms so the measurement covers the generic raw handler.

## Change under test

The host usually calls `kernel_set_current_tid` before `kernel_handle_channel`. The prototype passes the exact PID, TID and full retry token to one Rust export for dispatches that use the reusable raw scratch mailbox. The export installs the same one-shot binding, then invokes the existing handler. The scratch header still carries the syscall result and errno. The export's direct status reports failure to establish the transport and task binding.

The change applies to ordinary and grouped raw requests on Node and browsers. Opaque records, larger reserved allocations, and dedicated I/O exports use their existing paths. Both arms use host adapter ABI 51, which also carries combined grouped capture and dispatch. The program ABI is 56.

## Method

The machine was a Mac15,11 with an Apple M3 Max, 14 CPU cores and 36 GiB RAM, running macOS 27.2.1 (26B131). The three browsers were Playwright builds. Load is the one-minute system load average sampled at the start and end of each Worker run.

Within each engine the control and prototype alternate in split, combined, combined, split order for ordinary guests, then repeat for grouped guests. Each pass starts fresh kernel and guest Workers. Kernel and image helper bytes and SDK-built guests are identical between the two arms. Only the bundled host adapter's selection of the raw dispatch export changes. Both Node arms use a relisten batch of 64. Both browser arms use one. The kernel SHA-256 is `ff5b087258b1b180ff88e9a6e8c8c0c58b4ba80e099de522dfea66e899151988`.

The guest checks the result of musl `getpid()` and a one-byte `pread()` from tmpfs. Each Worker runs five 5,000-call batches per syscall. Startup is outside the timing interval. `getpid` exercises the reusable raw mailbox in both modes. An ordinary one-byte `pread` uses the same mailbox. Grouped `pread` always goes through the dedicated guest-I/O export, which gives a control for other changes in the round trip.

The phase pass clocks 1,000 `getpid` requests per Worker. Guest publication includes request notification. Ready-to-dispatch starts when the kernel Worker observes PENDING. The combined Worker crossings add request-notify-to-ready and reply-notify-to-guest-wake, which cancels any constant offset between Worker clocks. That sum includes the first reply notification. Host dispatch is measured up to the staged mailbox handler call, which includes task binding in the combined arm. Compare host dispatch plus handler time for work that moves across this boundary.

## Initial round-trip comparison

Values are medians of 5,000-call batch means, in microseconds. The grouped `pread` control varied substantially on Node and Firefox while other builds increased system load. The second WebKit ordinary split Worker returned a guest deadline error, so the comparison there is incomplete. The original runner stopped before WebKit grouped. Both the successful batches and the failed run are retained.

| Engine | Guest | Load | Split / combined Workers | getpid split → combined | pread split → combined |
| --- | --- | ---: | ---: | ---: | ---: |
| Node v24.22.1 | Ordinary | 11.7–12.1 | 2 / 2 | 30.66 → 27.76 | 34.09 → 32.46 |
| Node v24.22.1 | Grouped | 11.4–19.9 | 2 / 2 | 58.43 → 141.11 | 54.20 → 142.14 |
| Chromium 159.0.8154.6 | Ordinary | 12.6–13.0 | 2 / 2 | 23.23 → 23.62 | 26.83 → 25.02 |
| Chromium 159.0.8154.6 | Grouped | 12.1–12.6 | 2 / 2 | 31.33 → 30.64 | 33.17 → 32.54 |
| Firefox 159.0 | Ordinary | 17.6–19.9 | 2 / 2 | 57.74 → 110.49 | 90.13 → 105.17 |
| Firefox 159.0 | Grouped | 19.8–21.6 | 2 / 2 | 181.35 → 104.35 | 181.50 → 146.32 |
| WebKit 27.2 | Ordinary | 20.3–20.3 | 1 / 2 | 24.16 → 19.34 | 26.76 → 21.65 |

## Phase measurements

Values are means in microseconds per call, from two fresh Workers per arm. The follow-up runner tested the two guest modes independently and completed the entire matrix. It used the same 1,000 traced calls per Worker. Engine versions match the first comparison.

| Engine | Guest | Arm | Load | Write + notify | Worker crossings | Ready to dispatch | Host dispatch | Handler | Host completion | Reply notify, included in crossings | Guest return | Total |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Node | Ordinary | Split | 22.0–22.0 | 4.14 | 68.23 | 9.07 | 14.80 | 5.15 | 17.95 | 2.86 | 1.57 | 120.92 |
| Node | Ordinary | Combined | 22.0–22.0 | 4.08 | 65.62 | 6.85 | 13.43 | 5.08 | 19.09 | 3.40 | 1.47 | 115.63 |
| Node | Grouped | Split | 22.0–22.5 | 4.80 | 190.37 | 9.42 | 62.69 | 5.81 | 43.92 | 11.61 | 3.39 | 320.40 |
| Node | Grouped | Combined | 22.0–22.0 | 46.65 | 194.26 | 10.48 | 39.19 | 5.82 | 46.68 | 46.56 | 2.60 | 345.67 |
| Chromium | Ordinary | Split | 22.0–22.0 | 2.18 | 13.21 | 3.40 | 3.88 | 1.53 | 5.34 | 1.46 | 0.95 | 30.51 |
| Chromium | Ordinary | Combined | 22.0–22.0 | 2.18 | 10.97 | 3.35 | 3.55 | 1.64 | 5.36 | 1.48 | 0.86 | 27.91 |
| Chromium | Grouped | Split | 22.0–22.0 | 1.87 | 12.69 | 1.73 | 9.51 | 1.43 | 12.20 | 1.66 | 1.24 | 40.68 |
| Chromium | Grouped | Combined | 22.0–22.0 | 1.92 | 12.58 | 1.82 | 9.15 | 1.26 | 11.62 | 1.64 | 0.78 | 39.13 |
| Firefox | Ordinary | Split | 23.0–23.2 | 4.30 | 90.95 | 23.46 | 31.22 | 10.44 | 34.84 | 6.68 | 1.22 | 196.43 |
| Firefox | Ordinary | Combined | 23.2–23.2 | 5.29 | 88.02 | 18.45 | 27.19 | 8.50 | 30.73 | 4.71 | 1.27 | 179.45 |
| Firefox | Grouped | Split | 23.0–23.5 | 3.53 | 173.22 | 20.35 | 57.81 | 10.08 | 63.54 | 12.86 | 1.95 | 330.48 |
| Firefox | Grouped | Combined | 23.0–23.0 | 3.95 | 174.68 | 11.80 | 51.35 | 7.59 | 55.19 | 11.62 | 2.39 | 306.95 |
| WebKit | Ordinary | Split | 23.5–23.5 | 4.02 | 55.52 | 4.25 | 5.66 | 1.67 | 6.68 | 1.53 | 0.48 | 78.28 |
| WebKit | Ordinary | Combined | 23.5–23.5 | 3.38 | 16.56 | 3.76 | 5.26 | 1.95 | 6.79 | 1.55 | 0.40 | 38.10 |
| WebKit | Grouped | Split | 23.4–23.5 | 3.11 | 22.58 | 1.95 | 12.29 | 1.96 | 16.04 | 1.54 | 0.53 | 58.46 |
| WebKit | Grouped | Combined | 23.4–23.4 | 1.57 | 21.45 | 2.16 | 12.12 | 1.26 | 14.32 | 1.53 | 0.44 | 53.32 |

Chromium's dispatch plus handler mean decreased by 0.23 µs for ordinary guests and 0.53 µs for grouped guests. WebKit's corresponding changes were 0.12 µs and 0.87 µs. The loaded Node and Firefox averages moved by several microseconds in multiple phases outside the binding change. Treat their phase deltas as directional. The instrumented total includes probe overhead. Use uninstrumented timings to assess end-to-end latency.

The directional estimates below share the clock offset between Workers. Use the combined crossing phase for comparisons that require canceling that offset. Request time starts after guest notify and ends when the kernel observes PENDING. Reply time starts before the first reply notify and ends when the guest wakes.

| Engine | Guest | Load | Request notify to kernel ready, split → combined (µs) | Reply notify to guest wake, split → combined (µs) |
| --- | --- | ---: | ---: | ---: |
| Node | Ordinary | 22.0–22.0 | 34.21 → 30.85 | 34.02 → 34.77 |
| Node | Grouped | 22.0–22.5 | 128.33 → 43.64 | 62.04 → 150.62 |
| Chromium | Ordinary | 22.0–22.0 | 6.99 → 8.49 | 6.22 → 2.47 |
| Chromium | Grouped | 22.0–22.0 | 4.68 → 4.35 | 8.01 → 8.23 |
| Firefox | Ordinary | 23.0–23.2 | 56.90 → 39.58 | 34.06 → 48.44 |
| Firefox | Grouped | 23.0–23.5 | 97.01 → 78.47 | 76.21 → 96.22 |
| WebKit | Ordinary | 23.5–23.5 | 46.82 → 1.86 | 8.70 → 14.70 |
| WebKit | Grouped | 23.4–23.5 | 13.77 → 5.01 | 8.81 → 16.44 |

## Repeated round-trip comparison

Both guest modes completed on all four engines. The repeat used two alternations with fresh Workers per engine and guest mode. Values are medians of twenty 3,000-call batch means per arm, in microseconds. The two benchmark comparisons used different guest builds for the iteration count and shared the same kernel within and across comparisons.

| Engine | Guest | Load | Split / combined Workers | getpid split → combined | pread split → combined |
| --- | --- | ---: | ---: | ---: | ---: |
| Node v24.22.1 | Ordinary | 21.5–24.2 | 4 / 4 | 53.23 → 63.40 | 56.61 → 61.95 |
| Node v24.22.1 | Grouped | 22.7–27.1 | 4 / 4 | 90.12 → 109.71 | 112.20 → 119.84 |
| Chromium 159.0.8154.6 | Ordinary | 21.5–22.3 | 4 / 4 | 19.30 → 19.94 | 21.69 → 20.87 |
| Chromium 159.0.8154.6 | Grouped | 24.1–24.5 | 4 / 4 | 31.08 → 31.77 | 35.77 → 34.54 |
| Firefox 159.0 | Ordinary | 27.5–30.7 | 4 / 4 | 97.92 → 67.00 | 100.78 → 61.28 |
| Firefox 159.0 | Grouped | 24.5–29.7 | 4 / 4 | 178.44 → 127.71 | 161.67 → 140.38 |
| WebKit 27.2 | Ordinary | 21.9–23.1 | 4 / 4 | 18.94 → 21.41 | 23.60 → 24.74 |
| WebKit 27.2 | Grouped | 21.1–21.9 | 4 / 4 | 34.68 → 34.00 | 37.14 → 37.06 |

Node and ordinary Firefox `getpid` changed direction between comparisons. In the repeat, Chromium gained 0.82 µs on the ordinary one-byte read while ordinary `getpid` took 0.64 µs longer. Grouped WebKit `getpid` improved by 0.68 µs. The grouped Firefox `pread` control improved by 21.29 µs in the repeat, so part of the simultaneous grouped `getpid` improvement may come from the rest of the round trip.

The prototype does not warrant the application benchmark gate on this evidence. The dispatch phase points to small savings on Chromium and WebKit. Total latency did not improve consistently across both guest modes and the full engine matrix. These are screening measurements under substantial machine load, and would not establish a small regression or gain.

## Validation and disposition

The generated ABI check, standalone resolver bundle, host build and packaged kernel build passed. Four real-kernel cases passed, covering valid bindings, wrong-task and invalid-mailbox rejection, one-shot cleanup, full-width retry-token handling, and syscall errno publication. The 184 host retry cases passed, including two pointer widths for `semop` replay with exact token release. Two selected Node native wait/exit cases and six corresponding browser cases passed.

The scratch, authority, and transport selection passed 309 of 310 cases. The failing static scratch audit requires the reusable mailbox helper to issue one specific export in an identifiable scope between staging and readback. The optional-capability prototype put the split and combined calls in separate branches inside that scope. Any follow-up would need a dispatch shape the audit can verify. The audit and its allowances were kept intact.

The tested patch and both benchmark runners are archived under `.context/grouped-dispatch/task-binding/` with the logs, machine metadata, per-Worker loads, batch and phase samples, and artifact fingerprints. The worktree source was restored to the earlier local grouped `getpid` execution prototype after validation. All nine scratch contract cases then passed on the restored source. The ABI check and host and kernel rebuild passed. The rebuilt kernel matches the SHA-256 from the previous prototype's benchmark.

## Further opportunities

1. Measure the wake-event drain's empty path. The host currently constructs an empty event array, a batch object and a zero-length byte array around a scoped drain. Return the exact empty result without constructing the batch and allocate detached storage when Rust supplies events. Keep the drain and event order for every syscall. Measure allocations and latency separately.
2. Try the existing record-completion export on grouped opaque records with ordinary signal delivery disabled. The export already binds the task, runs the record handler and checks for termination. Grouped signal preparation and publication can still use the captured completion token. Use opaque-record metadata calls such as `fstat` to measure it. Profile the dedicated grouped guest-I/O export separately for small reads, and verify signal interruptions and compaction retries on the appropriate paths.
3. Measure first reply notify through the next PENDING publication and relisten. The phase pass shows that crossing and scheduling time can be larger than raw binding and dispatch together. The earlier completion-plus-acknowledgment experiment showed that reducing post-reply work can change the next call's timing. The [standalone Worker handshake measurements](2026-12-06-syscall-round-trip.md#worker-scheduling-and-the-engine-boundary) separate some of the engine cost. Measure real relisten timing and contention before changing fairness.
