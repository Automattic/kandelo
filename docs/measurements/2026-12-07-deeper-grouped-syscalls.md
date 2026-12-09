# Deeper grouped syscall experiments

The control is the capture-and-dispatch prototype reapplied to Automattic `develop` at `398b290e0`. See the [earlier round-trip record](2026-12-07-syscall-round-trip.md) for its original results. The machine is a Mac15,11 with a 14-core Apple M3 Max and 36 GiB RAM running macOS 27.2.1 (26B131).

Each comparison alternates split, combined, combined, split inside one engine. Fresh kernel and guest Workers use the same kernel, image helper and SDK-built guest bytes in the two arms. The uninstrumented figures are medians of ten 5,000-call batch means per arm. Load is the one-minute system load average across the Workers for that engine. Full batches, machine metadata, versions, loads and artifact hashes are in `.context/grouped-dispatch/deeper/`.

## Completion and acknowledgment

Rust published the normal nonterminal result, assembled its reply and released the exact token's hold in the same entry. The reply told the host to omit the separate acknowledgment. Progress requiring an observation, retry, or terminal cleanup kept the existing paths. The test changed only which completion command the host selected. Both arms used combined capture and dispatch.

| Engine | Load | Grouped getpid split → combined (µs) | Grouped pread split → combined (µs) |
| --- | ---: | ---: | ---: |
| Node v24.22.1 | 13.1–14.4 | 46.41 → 46.14 | 47.36 → 46.86 |
| Chromium 159.0.8154.6 | 11.7–14.4 | 32.33 → 37.77 | 33.68 → 38.14 |
| Firefox 159.0 | 12.7–14.8 | 60.62 → 81.37 | 68.31 → 78.51 |
| WebKit 27.2 | 13.8–14.1 | 34.42 → 43.06 | 36.55 → 44.57 |

The instrumented runs use 1,000 measured grouped `getpid` calls per Worker. Their host completion phase ends at the first reply notification. The removed call follows notification, so faster host completion in that table alone cannot establish a benefit. In Firefox the instrumented combined Worker-crossing mean increased from 21.62 to 36.16 µs at load 12.4. In WebKit it increased from 14.23 to 22.75 µs at load 12.0. There were also slightly fewer requests already pending at relisten in both engines. The data support investigating relisten timing. The instrumentation does not isolate where the extra crossing time came from.

The ABI check, host build and real-kernel completion test passed. The test covered exact-token retirement and contention that still needed an observation. The combined mode slowed both calls in all three browsers in the uninstrumented comparison. This variant was set aside before testing handler execution. The complete source patch and matching benchmark instrumentation are retained beside the logs.

## Capture, dispatch and handler execution

The second experiment returned the result of a grouped leader's raw `getpid` in the capture reply. Rust selected the syscall from the captured request, validated the task and reused the existing kernel handler and dispatch cleanup. The host used this command when there was no shared-mapping work to do at syscall entry. It retained diagnostics, result publication and acknowledgment. Other syscalls, request flags, or tasks used the existing route. The control combined capture and dispatch and called the handler through a separate export.

| Engine | Load | Grouped getpid separate handler → fused (µs) | Grouped pread control separate handler → fused build (µs) |
| --- | ---: | ---: | ---: |
| Node v24.22.1 | 8.0–8.4 | 48.18 → 45.19 | 52.20 → 53.77 |
| Chromium 159.0.8154.6 | 8.4–8.9 | 32.33 → 30.42 | 34.20 → 34.27 |
| Firefox 159.0 | 7.2–7.7 | 63.04 → 57.66 | 65.13 → 66.59 |
| WebKit 27.2 | 6.8–7.2 | 34.47 → 30.35 | 36.57 → 36.62 |

The grouped `getpid` median fell by 6–12% in the four-engine comparison. There was no fused execution for `pread`. Its higher Node median reflects run-to-run variation in the control workload and limits precision. Instrumented `getpid` dispatch plus standalone handler time decreased by 4.32–8.83 µs across the four engines. For a fused request, the instrumented dispatch interval includes execution. The standalone-handler interval is zero, and the remaining host work falls into completion. The instrumented total improved on Firefox and WebKit and was approximately flat on Node and Chromium.

The ABI check and host/kernel builds passed. The real-kernel test confirmed the executed result and exact token, proved the hold stayed live until ordinary publication and acknowledgment, and exercised the non-getpid fallback. Ordinary and grouped smoke probes passed on all four engines. The scratch-contract and group transport suites passed 37 tests. The selected Node lifecycle probes passed six cases, and Chromium, Firefox and WebKit passed 12 selected cases across pthread and native-wait exit, including repeated retirement cohorts.

The fused handler remains a local prototype for one syscall. The standard application suites were outside this isolated comparison. They and broader conformance are acceptance gates for a production change.

## Further opportunities

- Bring exact task binding into the raw handler entry. Today the host binds the TID through a separate Wasm export before it leases the mailbox and calls the handler. Moving that authority check into the same Rust entry could reach ordinary and grouped requests. Preserve rejection of stale task identity and consume the authority before cleanup can invoke host callbacks.
- Time the interval from reply notification to the next relisten and PENDING publication. The acknowledgment experiment shows that removing work after notification can make the next steady-state call slower.
- Measure decoding the grouped completion reply within its scratch lease. The adapter currently copies the reply before decoding. Retain only detached scalars and exact identity in the resulting host record.
