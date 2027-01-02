# WEBKIT-WORKER-OVERDUE-TIMER-STALL

Status: confirmed on Playwright WebKit 27.2 (`webkit-2405`), macOS on arm64.
Native Safari has not been tested. Not filed.

## Defect

A dedicated worker allocates some memory and then sits idle for more than
about a second. The page posts it two messages, 20 ms apart. The worker runs
the first at once and the second about one second after the first, although
it has nothing else to do.

HTML requires a worker's event loop to keep running its queued tasks. It
sets no deadline, but an idle event loop has no reason to leave a queued task
for a second.

Likely cause, from reading WebKit's source on 2026-12-22 (main, and the
public `safari-7624.5.3.10-branch` and `safari-7625.2.8.18-branch`) and not
verified by instrumenting the engine: each turn of
`WorkerDedicatedRunLoop::runInMode`
(`Source/WebCore/workers/WorkerRunLoop.cpp`) waits on the worker's message
queue, runs one task, and then services overdue Core Foundation timers. When
the next timer was already more than one second overdue as the turn began,
it does that with `CFRunLoopRunInMode(kCFRunLoopDefaultMode, 1, true)`.
That call returns early for a run loop source but not for a timer, so it
fires the timer and blocks for the rest of the second. The worker's message
queue is not a run loop source, so a task posted meanwhile waits. The one
second limit is deliberate: 7b65bcf29a4d (2025-11-04, "Work around CF timers
not being serviced promptly", rdar://163967161) added it so that a timer
whose fire date is wrongly in the past cannot spin the loop.

What leaves a timer that overdue is not established. JavaScriptCore's garbage
collector arms such timers, which fits the need for an allocation, and the
measurements show that an idle worker sleeps past one.

## Why Kandelo is affected

Kandelo's browser Workers sit idle for long periods and then receive several
messages in a row. With the in-thread kernel on (the default), starting a
process or a thread is such a sequence (`docs/in-thread-kernel.md`, "The
Worker supervisor"):

1. the kernel Worker posts `create` to the idle supervisor;
2. the supervisor posts an idle spare Worker the port of its own channel from
   the kernel Worker;
3. the spare reads its init from that port, a second message.

The spare has allocated memory: it prepares a kernel instance while it waits.
So on a computer idle for a second or more, `fork`, `exec`, `posix_spawn` and
`pthread_create` each took one second longer, and sometimes two when the
supervisor stalled as well. With `directSyscalls: false` the kernel Worker
posts the init straight to the spare, one message, so a launch rarely meets
the defect: 1 of 24 measured launches did, for a reason not traced.

## Workaround and its cost

On WebKit browsers every long-lived Worker that waits in its event loop takes
a few turns of that loop after each activity (`WorkerEventLoopTurns` in
`host/src/program/worker-event-loop-turns.ts`): the process and thread Workers,
spares included, the Worker supervisor, the kernel Worker, the Worker that
adds retirement checks to programs, the one that generates the code with which
forks go on, the GPU Worker, the Linux engine's Worker and the OPFS proxy
Worker. A turn is a no-op timer:
it lets the engine's own timers run before one is a second overdue. The first
comes 200 ms after the activity and each later delay is twice the last, up to
205 s. After those eleven turns, about seven minutes, the Worker
has no timer from this until its next activity. Loading, each message it
receives, and each request the OPFS proxy serves count as activity. Only the
launch path and the generator of fork code have been measured to stall; the
other Workers get the turns
because they receive messages the same way.

The delays double because a short run of turns is not enough: how long after
an allocation the engine's timer falls due varies (see Evidence).

Costs and limits:

- Battery life is why the turns end; a repeating 250 ms timer also prevents
  the stall. An idle computer has five Workers that take turns: the
  supervisor, the kernel Worker, the retirement checks Worker and two spares.
  Together they wake at most 55 times after an activity, against 72,000 times
  an hour with the repeating timer. Counted in Kandelo on Playwright WebKit
  27.2 before the retirement checks Worker existed, a computer whose one
  process forked and then slept for 150 s took nine turns in each of the four
  Workers, the last 128 s after the fork, and no message restarted them. The
  tenth and eleventh were not reached.
- A Worker that stays active takes at most five turns a second.
- The kernel Worker has other timers that run on an idle computer and wake it
  far more often than these turns.
- Syscalls are not messages. While guests make requests, the timer for
  `WEBKIT-WORKER-WAITASYNC-LOST-WAKE` keeps the kernel Worker turning, and
  when that timer stops it counts as an activity here.
- The energy cost has not been measured; these are counts of wakes.
- A turn starts the stall itself if it finds a timer more than a second
  overdue, so the first gaps between turns stay under a second (see Evidence,
  "The first launch on a new computer").
- An engine timer that falls due after the last turn, or more than a second
  before a late one, can still cause one stall. None was seen in idle times
  up to 90 s, the longest measured.
- A Worker blocked in guest code or in an atomic wait takes no turns, so its
  turns do not happen. The first messages it reads after it returns to its
  event loop can still wait a second. For a process Worker that is only its
  drain at the end (`host/src/program/wasm-instance-retention.ts`): the kernel has
  its terminal fence by then, so the exit is not delayed, but the Worker and
  its memory can go a second later.
- If WebKit delays the timers of workers in a hidden page, the stall can
  return there. That has not been measured.

Other engines take no such turns. Bun shares JavaScriptCore but not WebKit's
worker event loop; it has not been tested and takes none.

## Evidence

All on Playwright WebKit 27.2 (`webkit-2405`), macOS on an Apple M3 Max, on
2026-12-22.

**In Kandelo.** `apps/browser-demos/test/launch-after-idle.spec.ts` times
each operation three times, each after 1.5 s of idling. The 5, 15 and 45 s
rows are copies of it with a longer idle time (milliseconds, with the
in-thread kernel on):

| | fork | exec | posix_spawn | pthread_create |
|---|---|---|---|---|
| WebKit, no turns | 56, 1038, 1027 | 1034, 1032, 1057 | 1046, 1021, 1024 | 1016, 1012, 1022 |
| WebKit, no turns, 5 s | 3030, 1022, 1051 | 1018, 1018, 1019 | 1021, 1015, 1015 | 1013, 1017, 1011 |
| WebKit, no turns, 15 s | 3029, 1029, 1036 | 1022, 1018, 1017 | 1018, 1015, 1021 | 1012, 1009, 1012 |
| WebKit, with the turns | 122, 46, 43 | 29, 42, 29 | 34, 24, 28 | 32, 15, 15 |
| WebKit, with the turns, 5 s | 174, 44, 30 | 30, 110, 32 | 21, 27, 28 | 17, 14, 12 |
| WebKit, with the turns, 15 s | 122, 37, 50 | 26, 18, 34 | 42, 24, 21 | 25, 13, 15 |
| WebKit, with the turns, 45 s | 164, 41, 29 | 27, 30, 19 | 18, 28, 14 | 10, 18, 13 |
| Chromium | 22, 13, 11 | 9, 9, 8 | 9, 7, 12 | 9, 8, 9 |
| Firefox | 16, 12, 11 | 9, 12, 14 | 10, 6, 7 | 7, 5, 5 |

The runs with the turns shared the machine with other builds, so compare them
with the stall and not with the other browsers. A second 1.5 s run without the
turns gave the same picture (fork 35, 1020, 1021;
the others 1,010 to 1,019 each), and the test failed. With the in-thread
kernel off, the launches without the turns took 12 to 61 ms in the first run
and 8 to 50 ms in the second, except one `fork` of 1,027 ms. With the
turns, 12 launches took 20 to 82 ms.

Timestamps taken in the kernel Worker, the supervisor and the new Worker put
the second in one place. In a typical fork the new Worker received its port
0.3 ms after the supervisor created it, and the init that was already queued
on that port 1,002.7 ms later. In other runs the wait was the supervisor's:
992.6 ms between the kernel Worker posting `create` and the supervisor
receiving it. A 10 ms timer on the page did not help; a 5 ms timer in the new
Worker removed the stall, as did leaving out the spare's prepared kernel
instance.

**The generator of fork code** (2027-01-01, `webkit-2405`). The same spec forks
from three functions, for each of which the host has to get new code. Without the
turns, the first of them took 1,007 or 1,008 ms in 8 of 8 computers, and the
others 16 to 25 ms. With the turns, all took 17 to 22 ms in 8 of 8. The fork
sends that Worker two messages: a head start while the child is made, and the
request that the program waits on.

**The first launch on a new computer** (2027-01-01, `webkit-2405`). Until then the
turns came 250, 500 and 1,000 ms after each other. The first `fork` of a new
computer sometimes took a second all the same. Timestamps of every message and
turn showed the Worker supervisor deaf for 1,001 and 1,002 ms after its *third
turn*, 1.75 s after it had loaded. So the turn itself had found an overdue timer
and started the stall. A `fork` in that second waited for the rest of it:

| The program forks after | 1.5 s | 1.7 s | 1.9 s | 2.0 s | 2.2 s | 2.8 to 8.2 s |
|---|--:|--:|--:|--:|--:|--:|
| 250, 500, 1,000 ms | 52 | 755 | 538 | 385, 469 | 218 | 38 to 75 |
| 200, 400, 800 ms | 59, 52 | 50 | | 50, 48 | | 48 to 74 |

(milliseconds; one new computer for each figure. The program starts about 0.4 s
after the supervisor has loaded.) It is not every time: of 16 more new
computers with the older delays, whose programs forked after 1.4 to 2.1 s, 10
took 317 to 1,030 ms and 6 took 48 to 72. Later forks of the same computers took
14 to 37 ms with either. The turns after longer gaps were not seen to start a stall,
and none was seen with the shorter delays in 26 new computers. The comparison
below did not show this, because none of its messages came in the second after a
turn.

**The standalone page.** `repro/repro.html` through `driver.mjs`:

| Target | Variant | Result |
|---|---|---|
| WebKit 27.2 | default | reproduced in 5 of 5 runs, 6 of 6 workers in the last; second message answered after 980 ms |
| WebKit 27.2 | `?workers=1` | reproduced in 3 of 3 runs |
| WebKit 27.2 | `?alloc=0` | not reproduced |
| WebKit 27.2 | `?idle=900` | not reproduced |
| Chromium 160.0.8195.19 | default | not reproduced in 3 runs |
| Firefox 162.0 | default | not reproduced in 3 runs |

An earlier version of the page, with 18 workers per variant and a 16 MB
allocation, varied the workers' own timer. With periods of 250, 500 and
900 ms no second message was late (90 workers). With 1,500 ms it was about
500 ms late every time: the timer's own turn had started the stall. With the
second message 500 ms after the first, it was still answered 1,001 ms after
the first, so the delay runs from the first message. When both messages were
queued together neither waited, because the second is taken before the
worker blocks.

Another version compared ways to stop the timer. Each figure is the number of
second messages answered late, of 12 (six workers, two rounds), after one
allocation and the idle time shown:

| Turns after each message | 512 KB, 10 s | 2 MB, 10 s | 64 KB, 30 s | 2 MB, 90 s | 16 MB, 90 s |
|---|---|---|---|---|---|
| none | 6 | 6 | 6 | 6 | 6 |
| every 250 ms for 0.5 s | 6 | 6 | 6 | 6 | 0 |
| every 250 ms for 2 s | 0 | 6 | 6 | 6 | 0 |
| doubling from 250 ms to 64 s | 0 | 0 | 0 | 0 | 0 |

The doubling delays had no late answer in any of the 24 cases run (six
allocation patterns, idle for 3, 10, 30 and 90 s; 288 messages).

## Why this is not a Kandelo defect

The page contains no Kandelo code, no WebAssembly and no shared memory. One
worker, one allocation and two messages show the defect, and the same page
answers promptly on Chromium and Firefox.

## Draft upstream report

> **Title:** An idle dedicated worker runs one message, then ignores its
> message queue for one second
>
> **Summary:** After a worker has allocated memory and been idle for more
> than about a second, the first message posted to it runs at once and the
> next one waits until about 1,000 ms after the first.
> `WorkerDedicatedRunLoop::runInMode` appears to call
> `CFRunLoopRunInMode(kCFRunLoopDefaultMode, 1, true)` when the next Core
> Foundation timer was more than one second overdue. That blocks for the
> whole second, because firing a timer does not count as handling a source,
> and `m_messageQueue` cannot wake it.
>
> **Steps:** serve the attached `repro/` directory and open `repro.html`.
>
> **Results (Playwright WebKit 27.2, webkit-2405, macOS arm64):** six of six
> workers answer the second message 980 ms after it was posted. The same
> workers with a 250 ms no-op `setInterval` answer in under 1 ms. Chromium
> 160 and Firefox 162 answer both messages at once.
>
> **Expected:** a message posted to an idle worker is handled promptly.
> Possible fixes: return from the bounded run loop wait when a task is posted
> to the worker's message queue, or once the overdue timer has fired.

## Removal criteria

Remove `host/src/program/worker-event-loop-turns.ts` and its callers when
`repro.html` no longer reproduces on the latest released Safari and on the
oldest one Kandelo supports. Check with
`apps/browser-demos/test/launch-after-idle.spec.ts` on WebKit without the
turns. They do not cover `WEBKIT-WORKER-WAITASYNC-LOST-WAKE`, which
has its own timer.
