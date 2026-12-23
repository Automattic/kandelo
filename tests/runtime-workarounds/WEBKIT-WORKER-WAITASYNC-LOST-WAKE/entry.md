# WEBKIT-WORKER-WAITASYNC-LOST-WAKE

Status: confirmed on Playwright WebKit 27.2 (`webkit-2388`, Playwright
1.65.2, and `webkit-2405`), macOS on arm64. Native Safari has not been
tested. Fixed on WebKit's main branch, not yet in a Safari release.

## Defect

A dedicated worker waits with `Atomics.waitAsync(view, index, value)` and
returns to its event loop. Another thread stores a new value and calls
`Atomics.notify(view, index, 1)`, which returns 1: the engine removed the
worker's waiter from the wait list. The worker's promise must now settle,
which means the engine has to run the promise reaction as a task of that
worker.

When the notify arrives just as the worker is going back to sleep in its
event loop, the reaction does not run. The worker stays asleep. The promise
settles only when something unrelated runs in that worker: a message posted
to it, or one of its own timers. A worker with neither waits indefinitely.

ECMAScript requires `Atomics.notify` to enqueue the job that resolves an
asynchronous waiter's promise on the waiter's agent, and HTML requires an
event loop to keep running its queued tasks. Neither sets a deadline, but
neither allows a queued task to wait for an unrelated one.

Cause: `WorkerDedicatedRunLoop::runInMode`
(`Source/WebCore/workers/WorkerRunLoop.cpp`) looked at the worker's pending
timers to compute how long it may sleep, and only afterwards registered the
callback that wakes it when JavaScriptCore schedules a timer
(`addTimerSetNotification`). `Atomics.notify` on another thread delivers an
asynchronous waiter through JavaScriptCore's `DeferredWorkTimer`, which is
such a timer. A notify between those two steps is seen by neither, so the
worker sleeps for the old duration. Later notifies do not help: they find the
timer already scheduled and wake nobody.

WebKit fixed this on its main branch on 2026-12-14
([bug 325822](https://bugs.webkit.org/show_bug.cgi?id=325822), 330220@main)
by registering first. Its commit message gives the cause above, which this
entry had inferred from the source on 2026-12-09. On 2026-12-22 none of the
14 newest public Safari release branches (`safari-7625.2.8.11-branch` to
`safari-7626.1.17.18-branch`, `safari-7626-branch` included) had the change,
and Playwright's WebKit 27.2 (`webkit-2405`) still reproduced the defect in 3
of 3 runs.

A wake can therefore be lost only in the moment in which the worker goes back
to sleep. Once it sleeps, every notify wakes it.

## Why Kandelo is affected

The kernel Worker waits for each guest request with an unbounded
`Atomics.waitAsync` on the channel status word (`listenOnChannel` in
`host/src/kernel-worker.ts`). A guest makes a syscall by storing `PENDING`,
calling `memory.atomic.notify`, and blocking until the kernel answers. If
that notify is the one WebKit loses, the syscall hangs for as long as
nothing else happens in the kernel Worker. On a machine whose only activity
is that guest, that is forever: the kernel is waiting for the guest's
request and the guest is waiting for the kernel's answer.

It was found as an intermittent hang of the ordinary guest in
`benchmarks/syscall-round-trip/round-trip.spec.ts`, a loop of `getpid` and
`pread`, which then failed its 60-second deadline. That fixture has no
other activity in its kernel Worker. A browser session usually has some
(terminal input, timers, service-worker requests), so there the same loss
shows as a pause that lasts until the next such event.

The grouped (shared-memory) guest was not seen to hang. Its requests are
almost always already pending when the kernel's relisten task runs, so the
kernel rarely waits with `Atomics.waitAsync` between them. It is not
immune.

## Workaround and its cost

On WebKit browsers the kernel Worker runs a no-op timer while one of its
channel listeners is armed (`host/src/wait-async-delivery-bound.ts`, used in
`host/src/kernel-worker.ts`). Each time it fires, the Worker's event loop
takes a turn and delivers whatever was stranded. The Worker supervisor does
the same while it waits for the kernel lock
(`host/src/direct/direct-lock-observer.ts`).

The timer does not prevent the loss or make it rarer. It bounds it: a lost
delivery costs at most about one delay. In the standalone page a 10 ms
timer gave a slowest request of 14.6 ms in 2.16 million requests, and a
100 ms timer 100.9 ms in 1.04 million.

The delay follows the cause. While listeners keep being armed, that is, while
guests make requests, it is 10 ms. With no new one it doubles each time up to
500 ms, since losses follow activity. When no listener is armed the timer
stops: a guest thread whose request the kernel holds cannot send another, so
there is no wake to lose. An earlier version repeated every 10 ms for as long
as a process existed, which kept an idle machine awake.

Costs:

- Wakes of the kernel Worker from this timer on an idle machine, counted on
  Playwright WebKit 27.2 on 2026-12-22 over 20 s:

  | Idle machine | every 10 ms | now |
  |---|---|---|
  | Bash at its prompt | 97 a second | none |
  | A program in `sleep`, which waits in its own Worker | not counted | 2 a second |

  The kernel Worker has other timers that also run on an idle machine.
- A lost wake in a Worker that had been quiet costs up to 500 ms. It needs a
  request in the same instant as one of the few turns the quiet Worker takes.
  It has not been observed.
- The energy cost has not been measured. A page whose only worker runs a
  repeating 10 ms timer used 0.37% of one core over 30 s on an Apple M3 Max,
  against 0.10% with a 100 ms one and 0.03% with none.
- A syscall that meets the defect takes up to about 10 ms instead of
  microseconds. In the round-trip benchmark that was roughly one request in
  a million.
- If WebKit throttles a hidden page's worker timers, the bound is looser
  there. That has not been measured.

The timer made no measurable difference to syscall latency in the
benchmark (see Evidence).

Other engines are unaffected and get no timer. Bun shares JavaScriptCore but
not WebKit's worker event loop, and has not been tested; it gets no timer.

`host/src/vfs/opfs-worker.ts` waits the same way (an idle worker with an
unbounded `Atomics.waitAsync`, woken by another thread's notify) and has no
bound of its own. The turns it takes after each request for
`WEBKIT-WORKER-OVERDUE-TIMER-STALL` deliver a stranded wake, but they end.
Whether it meets the defect in practice has not been tested.

## Evidence

All on Playwright WebKit 27.2 (`webkit-2388`), macOS 27.2.1, Apple M3 Max,
on 2026-12-09. The Kandelo runs used `develop` at `35eb7e974`.

**The hang in Kandelo.** `round-trip.spec.ts` on WebKit, three ordinary and
three grouped guests per run: 8 of 32 runs hung without the workaround
(two batches of 10 and 12 runs interleaved with the fixed build; one-minute
load 3 to 10), and 10 of 19 earlier the same day on four other builds.
Every hang was an ordinary guest.

**State at the hang.** A probe build recorded the kernel Worker's listener
events and had the guest record its own progress in its channel
(`.context/webkit-hang/probe/hc1.log` in the producing worktree):

- The guest's last `memory.atomic.notify` returned 1, and the guest then
  timed out of its bounded 100 ms wait 61 times with the status still
  `PENDING`.
- The kernel Worker's last events were a relisten task that read
  `COMPLETE` and armed `Atomics.waitAsync`. It recorded nothing more for
  6.6 s, and its promise was still pending when the test page posted it a
  message.
- A stack sample of the page process during the stall
  (`hc1-sample-23450.txt`) shows the kernel Worker thread in
  `WorkerDedicatedRunLoop::runInMode` →
  `MessageQueue::waitForMessageFilteredWithTimeout` for all 1,580 samples,
  the guest thread in `WaiterListManager::waitSyncImpl`, and the garbage
  collector's threads parked.
- After the page's message the guest ran to completion and exited 0.

**A timer in the kernel Worker hides it.** The first probe polled its own
counters from a 100 ms timer in the kernel Worker and saw no stall in 104
guest runs. A probe that watched from the page instead, with no timer in
the kernel Worker, stalled in 2 of 2 test runs (5 guest runs).

**The standalone page.** `repro/repro.html` through `driver.mjs`:

| Target | Variant | Result |
|---|---|---|
| WebKit 27.2 | default | reproduced in 9 of 9 runs, after 6,492 to 156,979 requests |
| WebKit 27.2 | `?sweep=0` (the client does not align its notify) | reproduced after 241,536 requests |
| WebKit 27.2 | `?keepalive=10` | not reproduced in 2.16 million requests; slowest request 14.6 ms |
| WebKit 27.2 | `?keepalive=100` | not reproduced in 1.04 million requests; slowest request 100.9 ms |
| Chromium 159.0.8154.6 (`chromium-1255`) | default | not reproduced in 2.57 million requests |
| Firefox 159.0 (`firefox-1572`) | default | not reproduced in 2.85 million requests |

Six of the nine default WebKit runs and the `?keepalive=100` run used an
earlier version of the page with the same workers and the same verdict
rule. That version also ran on Chromium (2.85 million requests) and Firefox
(3.98 million) without a stall. A still earlier version, without the
aligned notify and with allocation in the server, did not reproduce on
WebKit in 2.30 million requests, so an unaligned run can need more than a
minute.

**With the workaround.** `round-trip.spec.ts` on WebKit completed 36 of 36
runs: 24 in one batch (load 4 to 13) and 12 interleaved with unfixed runs,
of which 4 of 12 hung. The page-side probe ran 64 guest runs with no stall
and no guest wait timeout.

In the interleaved runs the timer made no measurable difference to syscall
latency. Each guest's median batch mean, averaged over guests, without and
with the workaround: ordinary `getpid` 29.6 and 29.5 µs, ordinary `pread`
31.0 and 32.5 µs (standard deviation 6 to 7 µs across guests, 26 and 36
guests), grouped `getpid` 29.8 and 30.1 µs, grouped `pread` 35.7 and
35.9 µs.

**With the delay that backs off.** On 2026-12-22, Playwright WebKit 27.2
(`webkit-2405`), Apple M5 Max. The benchmark's syscalls now run in the
guest's own Worker and never meet the defect, so these runs used a temporary
copy that sent them through the channel, with 500,000 requests per guest and
six guests per run, the three timers interleaved:

| Timer | Runs completed |
|---|---|
| Backs off and stops (now) | 6 of 6 |
| Every 10 ms (before) | 6 of 6 |
| None | 1 of 6; the others hung |

Median latency did not differ measurably: ordinary `getpid` 23.7 and 22.7 µs
with the new and the old timer over all six runs, and 22.1 and 22.9 µs over
the last four. One more run of each timer was discarded because the computer
slept during it. `launch-after-idle.spec.ts` changed to idle for 15 s, with
the kernel Worker's audio timers removed so that nothing else kept it awake,
started every process and thread within 80 ms.

## Why this is not a Kandelo defect

The standalone page contains no Kandelo code and uses only
`SharedArrayBuffer`, `Atomics.waitAsync`, `Atomics.wait`, `Atomics.notify`,
`MessageChannel` and `postMessage`. It reports a request as stalled only
when the client's `Atomics.notify` returned 1, so the server's waiter was
armed and the engine accepted the wake. It then requires the server to
answer a message from the page, which shows the server was idle rather
than busy or blocked, and requires the stalled request to complete within
1.5 s of that message.

Kandelo's own channel protocol was checked first. In the hang the kernel
held exactly one pending listener on the status word, armed with the value
it had just read, and the guest's notify counted that waiter. No request
was dropped and no second waiter took the wake.

Chromium and Firefox run the same page for a minute without a stall.

## Draft upstream report

Not filed, and no longer needed: WebKit fixed this independently (see
"Defect"). Kept as the record of what was found.

- **Title:** Dedicated worker misses an `Atomics.waitAsync` wake that
  arrives while it returns to its event loop
- **Product and component:** WebKit, JavaScriptCore or WebCore Misc.
  (workers)
- **Summary:** A worker waiting in `Atomics.waitAsync` is notified from
  another thread; `Atomics.notify` returns 1. If the notify arrives as the
  worker goes idle, its promise does not settle until an unrelated message
  or timer runs in that worker.
- **Steps:** serve `repro/` with `Cross-Origin-Opener-Policy: same-origin`
  and `Cross-Origin-Embedder-Policy: require-corp`, open `repro.html`, and
  wait up to a minute.
- **Expected:** `not-reproduced`: every request is answered promptly, as in
  Chromium and Firefox.
- **Actual:** `reproduced`: after some tens of thousands of requests, one
  stays unanswered for 2 s and is answered about a millisecond after the
  page posts the worker a message.
- **Cause:** see "Defect" above;
  `WorkerDedicatedRunLoop::runInMode` computes its sleep time before
  `addTimerSetNotification`.
- **Versions:** Playwright WebKit 27.2 (`webkit-2388`), macOS 27.2.1,
  arm64.

## Removal criteria

Remove the workaround when released Safari versions that Kandelo supports
no longer reproduce `repro.html`. Delete
`host/src/wait-async-delivery-bound.ts`, its test, the
`#waitAsyncDeliveryBound` field and its two call sites in
`host/src/kernel-worker.ts`, its use in
`host/src/direct/direct-lock-observer.ts`, and the two tests in
`host/test/multi-worker.test.ts`. The timer also keeps the kernel Worker's
event loop turning between syscalls, which are not messages, so check
`WEBKIT-WORKER-OVERDUE-TIMER-STALL` when removing it.
