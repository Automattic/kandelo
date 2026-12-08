# Memory through a real browser shell session

The largest measured increase came before the first Bash prompt. A pipeline produced a second, shorter-lived increase. Both utilities exited in all three engines. At 35 seconds after exit, the whole browser occupied slightly less memory than at the original prompt in WebKit and appreciably less in Firefox and Chromium. This observation covers one sequence per engine. [Phase, process, allocator and heap measurements](2026-12-07-shell-attribution.json)

## What grew and what remained

MiB of physical footprint summed over the test browser and its helpers, rounded independently. “Kernel ready” is a gate in the real development app after kernel/image initialization, before host attachment and Bash launch. It includes everything the app and browser had loaded by then. The single command was external coreutils `cat`. The pipeline was `cat | cat`. Both waited for terminal input and completed on EOF. The exit samples were taken after the kernel process table lost the children and a further two seconds elapsed.

| Stage | WebKit | Firefox | Chromium |
|---|---:|---:|---:|
| Blank browser tab | 282 | 407 | 521 |
| App and kernel ready, no Bash | 785 | 1,015 | 929 |
| Bash prompt | 719 | 1,093 | 1,018 |
| One external cat | 759 | 1,168 | 1,054 |
| After cat exited | 736 | 1,118 | 852 |
| Two cats in a pipeline | 832 | 1,167 | 1,060 |
| After pipeline exited | 772 | 1,133 | 866 |
| Settled idle | 717 | 1,059 | 792 |

From blank to kernel ready the increases were 502, 608 and 408 MiB. The live single-command increases above prompt were 40, 75 and 36 MiB. The pipeline added 96, 49 and 208 MiB over its immediately preceding post-command baseline. Of that pipeline increase, 60, 35 and 193 MiB had fallen away at the two-second exit sample. By settled idle the differences from the initial prompt were −1, −34 and −226 MiB. Sampled boot maxima through first prompt were 854, 1,094 and 1,037 MiB. This sampling can miss short peaks.

## What the host and engines could identify

**WebKit 27.2.** Of the 502 MiB blank-to-kernel increase, about 464 MiB appeared in WebContent processes. The macOS region category WebKit Malloc grew from 29 to 425 MiB over this interval and ended at 389 MiB. That is the largest identified allocator here. Its internal objects and owners remain unresolved. The separate WebAssembly Memory category was 61 MiB at kernel ready, 19 at the prompt, 36 in the pipeline and 13 at idle. The JS JIT Generated Code category ended at 14 MiB. Neither tag distinguishes the guest from the rest of the app. The GPU helper already held 223 MiB on the blank tab and ended at 240 MiB. At idle macOS assigned 195 MiB to unmapped graphics ownership and 25 MiB to IOSurface across the browser. Native stacks accounted for 2 MiB of dirty footprint.

**Firefox 159.** Of the 608 MiB blank-to-kernel increase, 261 MiB appeared in the browser parent and 347 MiB in its children. At idle those groups occupied 529 and 530 MiB. macOS classified 955 MiB as Untagged, which gives little information about the objects. A separate instrumented run queried Firefox's memory-reporter manager with the shell still live. Its parent software WebRender allocation was 133 MiB on blank and 189 at idle. The isolated content process's shared immutable strings cache reported 150 MiB at kernel ready, 151 in the pipeline and 113 at idle. The cache counter does not identify the individual strings. Separately, the parent's explicit string reports grew from 9 to 90 MiB. One idle entry identified 19 copies of a 394,247-character generated ABI source string, charged at 7.4 MiB together. The reporter establishes that development source text was present. It does not establish why those copies were retained or what production would retain.

Firefox also exposed the difference between kernel-worker and guest-worker allocations. The following are sums of Firefox's explicit worker report paths in the isolated content process, in MiB. The code columns are subsets of the adjacent worker totals. Attribution of shared buffers and native code follows Firefox's reporter. These numbers cannot be subtracted from the macOS physical totals to derive a remainder.

| Stage | Kernel worker | Of which Wasm code | Guest workers together | Of which Wasm code |
|---|---:|---:|---:|---:|
| Kernel ready | 59 | 12 | 0 | 0 |
| Prompt | 103 | 18 | 54 | 7 |
| One cat | 95 | 23 | 79 | 18 |
| Pipeline | 165 | 23 | 130 | 29 |
| Settled idle | 83 | 18 | 36 | 6 |

**Chromium 159.** Between blank and kernel ready the renderers grew from 68 to 402 MiB. The GPU helper started at 388 MiB and ended at 270 MiB. The 208 MiB pipeline increase included about 127 MiB in the GPU helper and 81 MiB in renderers. From pipeline to the two-second exit sample the GPU helper fell by about 129 MiB and the renderers by 65 MiB. A per-worker interpretation of that whole-browser delta would overstate the process cost. The trace establishes the GPU helper's movement during these intervals. It cannot assign the graphics movement to a particular draw operation.

Chromium's idle OS categories included 379 MiB in App-Specific Tag 14, 94 MiB in Tag 16, 202 MiB in unmapped graphics ownership and 24 MiB in IOSurface. The first two tags remain unattributed to particular objects. At idle DevTools reported 10.9 MiB used JS heap in the page, 9.6 in the kernel worker, 0.5 in the service worker and 0.3 in the display worker. The parked guest did not answer this query at idle. It reported 3.6 MiB at the prompt. Two guest targets each reported 4.6 MiB during the pipeline and one target timed out. A separate Chromium memory-infra pass reported allocator-level counters, including about 193 MiB for malloc and 203 MiB for PartitionAlloc at kernel ready. The accompanying data preserve the reported subset. Neither that pass nor the heap readings give a complete per-worker split of compiled Wasm, resident linear memory, stacks and native runtime state.

## What Kandelo retained

All three kernels reported the same guest sequence. Only kernel PID 1 existed at kernel ready. Bash remained PID 100, first alongside one cat and then alongside two. At idle Bash was the only user process. At the prompt the app had a kernel worker, bitmap display worker and Bash worker. The utilities added one and two process workers respectively. Chromium also exposed the app's service worker. WebKit's page-worker list omitted nested guest workers, so guest counts use the kernel census.

The kernel's logical Wasm memory grew from 3.19 MiB before Bash to 10.12 at prompt and 12.19 with one cat. It ended at 14.06 MiB in WebKit and 12.19 MiB in Firefox and Chromium. The guest address spaces were 10.12 MiB for Bash at the prompt, 20.69 MiB total with one cat, 31.12 MiB with two and 10.25 MiB at idle. These are accessible extents. None of the three provided a physical resident-page count for each guest in this experiment.

At idle each engine had one live guest memory and one retired 9.56 MiB logical memory record awaiting finalization, with zero admission backlog. The compiled-module cache retention counter fell from 3.91 MiB of input-equivalent bytes to zero. Live modules can still have compiled code. The kernel host's charged filesystem metadata was 88,292 bytes. These counters describe particular resources and lifetimes. They do not reconcile the browser's physical footprint.

## Scope and accounting limits

The run used macOS 27.2.1 arm64, a fresh persistent headless Playwright profile per engine in WebKit, Firefox, Chromium order, the Vite development app, normal display attachment and the official partial shell disk built with Bash and coreutils (SHA-256 `3682f1f489595e211f9ec268f4989f4d70f870947d0c436c237826b6c646a571`). The measured audit worktree was based on `6cb69d76f` with its local exec/vfork changes. The production bundle and the loader PR head were not the measured programs.

The host sampled macOS libproc physical footprint and used the macOS footprint tool for OS region categories at blank, kernel ready, prompt, live command, live pipeline and idle. Process sums and grouped OS snapshots use different accounting for shared pages and occur at slightly different instants. An initial WebKit trace included helpers from an unrelated browser and was discarded. The reported repeat checked for a second Playwright WebKit browser at every native sample and observed none. Firefox reporter and Chromium allocator diagnostics ran separately to keep their collection out of the headline footprint. Reporter values can overlap or omit blocked isolates. The unattributed portion is visible as broad native allocator tags and missing object-level ownership. A single exact byte remainder cannot be obtained by combining these accounting systems.
