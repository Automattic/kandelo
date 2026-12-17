# Process-memory retirement admission — 2026-12-14

## Purpose and conclusion

Every Kandelo process generation gets a fresh shared `WebAssembly.Memory`.
The engine frees a retired generation's backing only when its collector
runs. `ProcessMemoryAllocator` therefore keeps a retirement backlog. When
this was measured, each retired memory counted for a fixed 50 ms, and new
process memory waited or failed with EAGAIN while the backlog held
`max(4, min(32, 2 × maxWorkers))` memories or 256 MiB. That is 16
memories with the CI daemon's `maxWorkers: 8`.

This record measures what that gate protects in each engine and what it
costs build workloads. What Kandelo changed as a result (a fixed 16 / 50 ms
pace, and retrying engine refusals while retired memory awaits collection)
is described in
[Process memory reclamation](../browser-support.md#process-memory-reclamation).

Conclusions:

- **On Node, the timer gate bounds memory that is retired but not yet
  collected.** In Kandelo on Linux, with a 6 GiB container cap and about
  9,000 short-lived processes, the gate held peak RSS at 3.4–3.8 GiB. With
  the gate off it reached 4.6–5.6 GiB and hit the cap in two of three runs.
  It works as a turnover-rate limit: 16 memories per 50 ms allows at most
  320 new memories a second, just above the 283–312 a second this workload
  produced, which gives V8's collector time to keep up.
- **The 4 MiB pressure hook is also required.** Without it Kandelo was
  OOM-killed within 9 s, gated or not.
- **The gate costs this workload little.** With the host quiet, the gated
  runs took 34.7–38.8 s, against 30.5–40.0 s with the gate off and a 16 MiB
  hook. No gated run hit a deadline or EAGAIN. The longest single wait was
  49 ms, and summed waits were 3–5% of the make jobs' time.
- **A larger hook can replace the gate's memory bound but not improve on
  it.** Gate off with a 32 MiB hook held RSS at 3.0–3.4 GiB but took
  33.1–43.5 s and more CPU. A 16 MiB hook was not memory-safe.
- **The engine-only probe did not predict this.** There the 4 MiB hook alone
  kept Node below 0.8 GiB and the gate cut churn throughput by 35–67% on
  every engine. Kandelo's kernel worker holds a much larger JavaScript heap
  than the probe's, so the hook's 4 MiB allocations trigger collection less
  often. The 600-target stress run on macOS was too short to show the
  difference; the 3,000-target run on Linux shows it.
- **Each engine enforces its own hard limit on live plus uncollected
  memories, and only WebKit's is near ordinary process counts.** The limits
  are about 16,000 (macOS) and 32,700 (Linux arm64) on Node, 125 in
  Chromium, 999 in Firefox and 38 in macOS WebKit, for 1 GiB-maximum
  memories. V8 and SpiderMonkey collected on demand at their limits and
  never refused a churn allocation. WebKit refused with `RangeError: Out of
  memory`; each refusal cleared after one finalization or one 50 ms wait,
  and the timer gate did not prevent the refusals. Kandelo retries such a
  refusal once immediately and then fails with ENOMEM.
- **Firefox's refusal is not an Error.** SpiderMonkey throws the string
  `"out of memory"`, which Kandelo's native-refusal mapping does not
  recognize.
- **The 50 ms window is not a stand-in for collection.** Finalization in
  Kandelo's Node kernel worker took p50 200–440 ms and p99 1.1–4.8 s. A gate
  that waits for observed finalization failed sooner: with a 1 GiB budget
  and the 250 ms wait, the 600-target stress run hit EAGAIN within 1–5 s in
  all three runs.

## Source and environment

- Kandelo: develop `cb894dfcf0` (includes `89068a4dec`), host built from
  source with a measurement-only patch. The patch, kept in the worktree's
  `.context/retire-review/instrumentation.diff`, adds counters and
  environment-selected gate modes to `process-memory.ts`. The kernel was
  built from the same tree. The guest image was the CI guest prepared from
  `27bb3921c7` (ABI 56, same as the tree), with dash as `/bin/sh`.
- Host: Apple Silicon Mac, 18 cores, 48 GiB RAM, macOS 27.2. The machine
  was shared with other agents' builds: load average 12–22 throughout.
  Wall times are therefore noisy. Counts (waits, EAGAIN, refusals) are not
  load-sensitive in the same way.
- Node: 24.21 (V8 13.6.233.17) on macOS; 24.22.2 (same V8) in the `node:24`
  Docker image on Linux arm64 (Docker VM, 8 GiB, 48-bit address space,
  `vm.max_map_count` 262144).
- Kandelo on Linux (2026-12-14 and 2026-12-15): the same host and kernel
  build in `node:24`, with the worktree mounted read-only, `--memory 6g
  --memory-swap 6g` (no swap) and `--cpus 8`. Load average was 13–29 for the
  first runs and 3–7 for the timed matrix.
- Browsers through Playwright 1.63.0: Chromium 153.0.8010.12, Firefox 155.0
  (Playwright Nightly), WebKit 26.6 (Playwright build, not shipping Safari).
  iOS was not measured here. Its pool held about 6 GiB of declared ceilings
  when measured on 2026-09-23; see `host/src/runtime-memory-profile.ts` and
  the [host runtime guidance](../agent-guidance/host-runtime.md).

## Engine-only probe

The probe (`.context/retire-review/probe/`) contains no Kandelo code. A
dedicated "kernel" worker allocates `{initial: 160, maximum: 16384, shared:
true}` memories, which match Kandelo's default 1 GiB process maximum and a
typical 10 MiB initial size. It hands each one to a child worker. The child
touches one byte per 4 KiB page over 8 MiB and replies. The kernel worker
then terminates the child and drops every reference. `concurrency` lanes
overlap these lifetimes, so it approximates `make -j N`. A
FinalizationRegistry on each memory records when collection becomes
observable. Options emulate Kandelo's 16 / 50 ms timer gate, its coalesced
4 MiB pressure hook, and a retry on refusal: wait for the next finalization
or 50 ms, then allocate again.

### Hard limits: live memories that fit at once

| Engine | Live memories before refusal | Refusal | Bound |
|---|---:|---|---|
| Node 24, macOS arm64 | 16,284 | `RangeError: WebAssembly.Memory(): could not allocate memory` | 8 GiB reservation each; VSZ reached 128 TiB |
| Node 24, Linux arm64 | 32,740 | same | VSZ reached 256 TiB (48-bit VA) |
| Chromium 153 | 125 | same | V8's per-process Wasm address-space limit (~1 TiB / 8 GiB) |
| Firefox 155 | 999 | thrown **string** `"out of memory"`, not an Error | SpiderMonkey's live mapped-buffer count |
| WebKit 26.6, macOS | 38 | `RangeError: Out of memory` | JSC's declared-ceiling pool (38 × 1 GiB) |

Untouched memories at the Node limit added only 80 MiB of RSS. The limit
there is virtual address space, not memory. A stock x86-64 Linux host has a
47-bit user address space, so expect about 16,000 there. That was not
measured.

### Ungated churn at concurrency 18

1,500 lifetimes. "Unreclaimed" is the peak count of retired memories not yet
reported by FinalizationRegistry.

| Engine | Hook | Lifetimes/s | Refusals | Peak unreclaimed | Finalization p50 / p99 ms | Peak RSS MiB |
|---|---|---:|---:|---:|---|---:|
| Node macOS | none | 474 | 0 | 987 | 526 / 983, 987 still pending after 5 s | 7,431 |
| Node macOS | 4 MiB | 384–456 (3 runs) | 0 | 44–58 | 35–37 / 86–109 | 604–808 |
| Node Linux, 6 GiB cap | none | — | — | — | — | **OOM-killed** |
| Node Linux, 6 GiB cap | 4 MiB | 541 | 0 | 95 | 44 / 145 | 728 |
| Chromium | none | 883 | 0 | 107 | 31 / 104 | tree 831 |
| Chromium | 4 MiB | 802–1,121 | 0 | 34–36 | 9–12 / 29–59 | tree 498–517 |
| Firefox | none | 565 | 0 | 65 | 73 / 2,405 | tree 1,573 |
| Firefox | 4 MiB | 567–781 | 0 | 56–59 | 47–65 / 2,387–3,105 | tree 1,518–1,584 |
| WebKit | none | 720 | 0 | 20 | 13 / 64 | not attributable |
| WebKit | 4 MiB | 331–1,357 | 0 | 23–29 | 8–24 / 98–1,529 | not attributable |

Chromium and WebKit hit their hard limits in these runs: peak unreclaimed
plus the 18 live memories reached 125 and 38. Neither refused, because both
engines collected at the limit. Browser RSS is the summed process tree of the
Playwright browser. WebKit's WebContent processes are launchd children, so
the tree does not include them.

### The timer gate in the same probe

Emulated exactly: each retirement counts for 50 ms, and allocation waits
while 16 are counted. All runs used the 4 MiB hook unless noted.

| Engine | Lifetimes/s ungated | Lifetimes/s gated | Summed gate wait | Peak RSS gated vs ungated |
|---|---:|---:|---:|---|
| Node macOS | 384–456 | 174–274 | 21–25 s | 771–1,108 vs 604–808 MiB |
| Node macOS, no hook | 474 | 227 | 19 s | 7,512 vs 7,431 MiB |
| Node Linux | 541 | 350 | 30 s | 781 vs 728 MiB |
| Node Linux, no hook, 6 GiB cap | — | — | — | OOM-killed both |
| Chromium | 802–1,121 | 453 | 37 s | tree 464 vs 498–517 MiB |
| Firefox | 567–781 | 390 | 36 s | tree 1,590 vs 1,518–1,584 MiB |
| WebKit | 1,357 | 454 | 42 s | not attributable |

The gate costs 35–67% of churn throughput and lowers no peak.

### Near the hard limit: where refusals happen

| Engine | Concurrency (live) | Refusal handling | Lifetimes/s | Refusals | Retried allocations, max wait |
|---|---:|---|---:|---:|---|
| Chromium | 100 | fail | 1,159 | 0 | — |
| Chromium | 120 | fail | 912 | 0 | — |
| Firefox | 200 | fail | 871 | 0 | — |
| WebKit | 24 | fail | 72 | 1,431 of 1,500 | — |
| WebKit | 30 | fail | 40 | 1,460 of 1,500 | — |
| WebKit | 30 | fail, **with** 16 / 50 ms gate | 42 | 1,458 of 1,500 | gate never engaged |
| WebKit | 30 | retry after next finalization or 50 ms | 898–976 | 0 failures | 538–746, max 20 ms, never more than 2 attempts |
| WebKit | 36 | retry | 749–750 | 0 failures | 1,019–1,129, max 26–54 ms, never more than 2 attempts |

WebKit is the only engine whose limit is near ordinary process counts. On
the iOS pool, which holds ~6 GiB of declared ceilings, that is about 20
processes at 256 MiB. Its refusals are transient. The timer gate does not
prevent them, because the limit counts live memories and the gate does not.
Without a retry, a refused allocation fails even though the next
finalization arrives within tens of milliseconds. With a retry, every
refusal cleared on the first retry.

## Kandelo on Node: stress workload

### macOS, 600 targets

`.context/retire-review/stress.sh` runs in the CI guest as uid 1000 with
dash as `/bin/sh`. It runs `make -j18` over 600 targets, and each recipe
runs two more `/bin/sh -c "exit 0"`. That is 1,540–1,820 retirements per
run. Modes: `timer16` is develop as is; `timer64` and `timer128` raise the
count threshold; `off` never refuses for backlog; `fin1g` releases each
retirement on observed finalization (fallback 1 s) with a 1 GiB byte budget
and no count threshold. Three interleaved repetitions:

| Mode | Wall s | Gate waits | Summed / max wait ms | EAGAIN | Native refusals | Peak timer backlog | Peak unreclaimed (MiB) | Finalization p50 / p99 ms | RSS start → peak MiB |
|---|---|---:|---|---:|---:|---:|---|---|---|
| timer16 | 7.5, 8.0, 9.2 | 338–473 | 2,366–4,375 / 30–48 | 0 | 0 | 21–26 | 224–240 (2,156–2,310) | 129–171 / 916–1,427 | —→2,571–2,742 |
| timer64 | 5.4, 6.2, 7.4 | 0–29 | 0–238 / 0–30 | 0 | 0 | 26–33 | 258–565 | 221–403 / 887–1,936 | —→2,650–2,758 |
| timer128 | 7.9, 7.2, 7.3 | 0–7 | 0–26 / 0–11 | 0 | 0 | 25–31 | 555–787 | 315–915 / 1,924–3,111 | —→2,610–2,762 |
| off | 5.9, 7.5, 8.9 | 0 | 0 | 0 | 0 | 23–28 | 319–685 | 275–974 / 1,199–2,882 | —→2,666–2,676 |
| fin1g | failed at 2.2–5.2 | 13–21 | 1,610–2,128 / 250 | **5–6** | 0 | 110–113 | 112–113 | 187–283 / 476–673 | —→2,520–2,695 |

Exit bursts peaked at 21–38 retirements in 50 ms and 230–386 in a second.
Live process memories peaked at 17–31. Neither depends on `maxWorkers`. No
mode produced a native refusal. Peak RSS did not change with the gate in
this short run; the longer Linux run below shows that it does.

The stress wall times overlap across modes on this loaded host and support
no throughput claim by themselves. The counts do: the as-is gate delayed
about a quarter of all allocations.

### Linux, 3,000 targets, 6 GiB cap

The same workload with `STRESS_N=3000`: 8,800–9,000 retirements per run,
bursts of 24–28 exits in 50 ms and 283–312 in a second, and 26–32 live
memories. RSS was 1.58 GiB when the first process retired. The harness is
kept in `.context/retire-review/linux-stress/`. "Unreclaimed" is the peak
count of retired memories not yet reported by FinalizationRegistry.

| Gate | Hook | Runs | Peak RSS MiB | Container peak MiB | Peak unreclaimed | Result |
|---|---|---:|---|---|---|---|
| 16 / 50 ms (develop) | off | 1 | 5,880 | 6,144 (cap) | 1,626 | OOM-killed at 9.4 s |
| off | off | 1 | 5,911 | 6,144 (cap) | 1,582 | OOM-killed at 9.2 s |
| 16 / 50 ms (develop) | 4 MiB | 8 | 3,404–3,785 | 3,934–4,308 | 374–557 | all finished |
| 64 / 50 ms | 4 MiB | 1 | 4,902 | 5,428 | 1,066 | finished |
| off | 4 MiB | 3 | 4,624–5,562 | 5,208–6,144 (cap twice) | 984–1,334 | finished |
| off | 16 MiB | 3 | 4,509–5,727 | 4,984–6,144 (cap once) | 765–1,321 | finished |
| off | 32 MiB | 5 | 3,032–3,434 | 3,523–4,046 | 301–451 | finished |

Timed matrix, three interleaved rounds with load average 3–7. CPU time is
the container's cgroup usage.

| Gate | Hook | Stress wall s | Container CPU s | Gate waits | Summed / max wait | EAGAIN |
|---|---|---|---|---:|---|---:|
| 16 / 50 ms | 4 MiB | 34.7, 35.7, 38.8 | 169–183 | 2,170–3,001 | 19.7–30.3 s / 43–49 ms | 0 |
| off | 16 MiB | 30.5, 30.5, 40.0 | 158–187 | 0 | — | 0 |
| off | 32 MiB | 33.1, 42.1, 43.5 | 175–199 | 0 | — | 0 |

The gate made about a quarter to a third of allocations wait, each for less
than 50 ms. Summed across waiters that is 3–5% of the 18 make jobs' time,
and the wall-time ranges overlap.

## Kandelo's browser allocator on WebKit

Measured 2026-12-17 with `apps/browser-demos/test/browser-process-memory-churn.spec.ts`
on the code that acts on this record. The fixture runs the browser kernel's
`ProcessMemoryAllocator` and `BrowserProcessMemoryFactory` in a dedicated
worker. It fills WebKit's pool with 1 GiB ballast memories until
construction refuses (29–33 fit), frees 7 of them, and then churns 600
constrained-profile (256 MiB maximum) memories, 20 at a time. Each memory is
handed to its own Worker, which writes to it and is terminated before the
memory is released.

| Engine | Runs | Lifetimes/s | Refused in the disposable realm | Refusals reaching the allocator | Failed processes |
|---|---:|---:|---:|---:|---:|
| WebKit 26.6 | 6 | 493–585 | 152–319 of 600 | 0 | 0 |
| Chromium 153 | 2 | 538 | — | 0 | 0 |
| Firefox 155 | 2 | 444–455 | — | 0 | 0 |

The WebKit runs include tighter settings (4–6 GiB freed, 14–22 at a time),
which refused about half of first attempts. Every refusal cleared on the
factory's existing second attempt in the owner realm, where construction
makes JavaScriptCore collect what that realm dropped; in the four runs that
timed them, those attempts took 87–155 ms per run in total. So the probe's
failure mode, a refusal with no fallback, does not occur in this fixture.
The allocator's own refusal retry was not reached. This fixture ends each
Worker directly and runs no Wasm in it, so it does not show what the kernel's
process Workers do; the next section does.

## The whole browser kernel on WebKit

Measured 2026-12-25 on develop `c4234d504e`, with and without the change that
acts on this record: macOS 27.3, Playwright 1.66 (webkit-2405). A production
bundle of `BrowserKernel` runs `host/test/fixtures/process-churn.c`, which
forks and execs 200 programs one after another, with the default 1 GiB
process maximum. Before the kernel starts, a helper Worker reserves 4 GiB,
the page fills the rest of the pool with 1 GiB memories, and the helper is
terminated, which leaves 4 GiB free. The kernel's own memory comes out of
those 4 GiB too. Ten runs each:

| Host | Runs that started all 200 | Runs with a refusal at the allocator | Longest wait |
|---|---:|---:|---:|
| develop | 2 of 10 | 8, each failing `fork` or `exec` with `ENOMEM` | none |
| with the refusal retry | 10 of 10 | 6 | 389 ms |

At the last refusal of each run one or two process memories were live, and
with the retry every refusal cleared by waiting alone. The likely holders are
ended processes: a process Worker reports that its program has
ended before it drops its Wasm instances and is destroyed
([Ending Workers on JavaScriptCore](../in-thread-kernel.md#ending-workers-on-javascriptcore)),
so its memory stays reserved after the kernel has retired it, and collecting
in the kernel worker cannot release it. With 5 to 8 GiB free, 12 runs with the
retry met no refusal.

## Interpretation and limits

- RSS is the whole Node process on Node, which includes every process
  Worker. It is not private footprint. Browser RSS is the Playwright process
  tree and excludes WebKit's WebContent.
- FinalizationRegistry is observational. Firefox reported all 1,500
  memories of a worker-free run as unreclaimed at once, past its 999-memory
  limit. It cannot have held them all, so its callbacks ran well after
  collection. A design that waits on finalization therefore waits longer
  than the engine needs.
- Host load was uncontrolled on macOS. Wall-time differences under about
  20% are not distinguishable there. The Linux matrix ran with load average
  3–7, but its three runs per mode still overlap.
- Peak RSS depends on how long churn lasts. The 600-target run hid the
  gate's effect that the 3,000-target run shows; a longer run could raise
  the gate-off peaks further.
- Not measured: x86-64 Linux, a GitHub-hosted runner, the CI daemon itself,
  iOS Safari, memory64 processes, and Kandelo's browser host running a
  build. The browser allocator churn above runs the host's allocator, not
  its kernel or guest processes.
  The browser results come from the engine-only probe, which also missed the
  gate's effect on Node, so they do not show that browsers can drop the
  gate.
- Re-run this record before changing the retirement policy or the supported
  browser baseline.
