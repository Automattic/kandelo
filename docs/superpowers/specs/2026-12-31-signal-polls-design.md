# Signals for programs that compute

Status: approved on 2027-01-01 and implemented. "Now" and `develop` mean the
code before it. It replaces the #1915 part of #1895. The reference documents
are `docs/program-extensions.md` (the interface) and `docs/sdk-guide.md` (the
flag). "Differences from the approved design" at the end says what changed on
the way.

## Purpose

A program receives a caught signal only when it makes a system call. In
`alarm(1); while (!done) compute();` the handler never runs. Ctrl-C with a
handler and Ctrl-Z have no effect until the next call. A program that opts in
should get these signals while it computes.

Not goals:

- turning polls on for all SDK programs
- `ITIMER_VIRTUAL` and `ITIMER_PROF`, which need real CPU accounting
- removing PHP's interrupt hook
- memory64 programs in memory groups, which do not exist

## Summary

1. A link flag, `-fkandelo-signal-polls`, adds a check to every loop, and to
   calls that recursion could repeat. The check is a load and a branch.
2. The kernel clears one word beside the thread's channel when a signal waits
   for that thread, or when its process is stopped.
3. The check then calls a libc function, which makes an ordinary `getpid`
   call. Everything after that exists: the kernel chooses the signal and libc
   runs the handler. A stopped process waits in that call until `SIGCONT`.

There is no new kernel request, no new host transport and no second way to
deliver a signal.

## Approaches

| | A. `getpid` from a link-time poll (recommended) | B. Port #1915 | C. Add polls when a program loads |
|---|---|---|---|
| Kernel request | none | its own (609) | none |
| Kernel bookkeeping | set a word when a signal is generated | set and clear on every signal, mask, handler and task change | as A |
| Host code | declare the extension, prepare the word | import, transport and stop reports | a second rewrite of every program |
| `fork` in a handler | works: polls go in before fork instrumentation | works, same reason | cannot work: fork instrumentation has already run |

B's machinery made sense when every call went through the kernel Worker and
the host held stopped processes. Neither is true any more.

## Where polls go

A new pass, `crates/signal-polls`, runs in the SDK's link step, as
`crates/stack-check` does. It runs before fork instrumentation, so a poll is an
ordinary call that can lead to `fork`.

- **Loops:** at every loop header.
- **Calls:** outside loops, only before calls that could close a cycle.
  `crates/retirement-checks/src/graph.rs` already computes this and proves that
  every cycle is cut, so both passes share it. #1915 polled at every function
  entry, which costs more and covers no more cycles.
- **Not in the code that fills or reads the channel.** A handler that ran there
  would overwrite the request. The pass excludes each function that calls the
  `kandelo.syscall-submit.v2` import, and what those functions call directly.
  It recognizes them by the import, not by name. Handlers, reached through an
  indirect call, stay polled.
- **Not in the start function**, which runs before libc is ready.

The rest of libc is polled. POSIX lets a handler run at any instruction, and
libc already blocks signals where it must.

**The check.** The word normally holds the channel's own address. Each check in
a loop loads from the address the previous check loaded, and the call sits just
outside the loop:

```text
loop again
  block interrupted
    loop body
      link = load(link + WORD)
      br_if interrupted (link == 0)
      ...
    end
    br done
  end
  __kandelo_signal_poll()
  link = channel_base
  br again
end
```

An engine cannot move that load out of the loop. Retirement checks use the same
trick on WebKit. After `fork`, a stale `link` heals itself: a cleared word leads
to one extra poll, which reloads the address. A poll always resets the word, so
unlike #1915's it cannot spin when it has nothing to deliver. A loop that takes
parameters keeps the call inside.

Measured on 2027-01-01 with ten small C kernels (integer, memory, floating
point, recursion, a bytecode interpreter), as the geometric mean slowdown
against no checks. Each value is the median over fresh Workers of the best run.
Two runs differed by up to 4 points, more on Firefox:

| Check | Node 24 | Chromium 160 | Firefox 162 | WebKit 27.2 |
|---|---|---|---|---|
| chained load, trap (WebKit's check today) | 5% | 6% | 14% | 5% |
| **chained load, call outside the loop** | 7% | 6% | 17% | 10% |
| chained load, call inside the loop | 12% | 15% | 15% | 18% |
| atomic load, call inside the loop | 13% | 17% | 150% | 22% |

The loops are far tighter than a program's, so this is close to a worst case. A
busy loop that touches no memory answered every request on every engine. A real
program is measured with the finished pass.

**Known problem: `sigsetjmp` and a loop in one function.** The usual timeout
pattern jumps out of the handler with `siglongjmp`. The jump lands only if the
poll lies inside the exception region that the compiler made for `sigsetjmp`.
In both shapes I compiled the loop was inside it, but the compiler promises
that only for calls it knew about. #1915's test kept the loop in a separate
function and so did not cover this. The pass checks every such function. A loop
outside the region gets no poll, and the link warns and names the function.

## Who chooses and delivers

The kernel does, with its existing rules.

- **Setting the word.** Signal generation already marks work for
  `wait_park`'s sweep. The same settle step clears the word of each live thread
  that has a deliverable signal, and of every thread of a stopped process. This
  runs in the kernel Worker, which can write any program's memory. `kill` is
  not a call that programs run in their own Worker.
- **Which thread.** For a process-directed signal, every eligible thread is
  told and the first to poll takes it. The others find nothing. A thread stuck
  in unpolled code therefore does not hold up the signal.
- **Resetting the word.** `__kandelo_signal_poll` stores the address back, then
  calls `getpid`, and preserves `errno`. The kernel always queues the signal
  before it clears the word, so a race costs an extra poll and loses nothing.
- **No other tracking.** Unblocking a signal is a system call, and so is
  returning from a handler. Each delivers what it unblocked.

`process_timers.rs` already keeps `alarm`, `ITIMER_REAL` and `timer_create`
deadlines, so timers need no work.

**When the parent sees a stop.** When the process has stopped: once every
thread is held in the kernel. POSIX.1-2024 says that a stop means "the execution
of that process is temporarily suspended", that `SIGCHLD` is generated "when a
process stops", and that `waitpid(WUNTRACED)` reports children "that are
stopped". `develop` reports at once, while threads may still compute. The new
rule holds for every program, opted in or not.

- A thread is held when it waits in the kernel, or when its next request is
  kept because the process is stopping. The kernel looks again each time a
  thread is held or ends.
- Until then the process is *stopping*, not stopped. POSIX holds back other
  signals only "while a process is stopped", so Ctrl-C still ends a program
  whose stop cannot complete. `SIGKILL` always does.
- `SIGCONT` before the stop completes cancels it, and the parent hears of
  neither.
- Ctrl-Z on a busy program without polls returns to the shell at the program's
  next system call, not at once.

## Each kind of program

| Program | How a poll's `getpid` travels | Notes |
|---|---|---|
| wasm32 | in the thread's own Worker; by channel if stopped | the same code on Node and in browsers |
| pthread | the same, with the thread's own word | the kernel prepares the word with the thread's slot |
| wasm64 | always by channel | same source, 8-byte word |
| Worker without an in-thread kernel | by channel | the submit module decides; the poll does not know |
| grouped wasm32 | `groupsubmit.wat`, which checks the group's checkpoint before and after | see below |
| `vfork` child | its own channel and word | in frames borrowed from the parent it may poll the parent's word until its next poll fires |

### One word for every interruption

The poll word means "stop and look", whatever the reason. Signals and stops
clear it, and so does retirement, so a loop needs one check even on WebKit,
where the host also adds retirement checks.

- **The retirement word stays, as the reason.** A signal's request is reset
  after each poll, but a retirement must never be reset. One value cannot do
  both. Retirement clears its own word first and then the poll word.
- **The poll's slow path** stores the address back and then makes its call. In
  this order a poll cannot erase a retirement: either the call finds the
  channel retired, which ends the thread, or the poll word is cleared again.
- **Unpolled code** (`dlopen` libraries, generated fork resume code, the
  functions excluded above) keeps its retirement checks unchanged. If a signal
  cleared the word they read, they would trap and end the program.
- **The WebKit rewriter still adds its own checks** beside the polls, so a loop
  there has two. It could skip a loop that has a poll, but a wrong match would
  leave a Worker that cannot be ended.

**Libraries opened with `dlopen`** get no polls in this version. A loop in one
receives signals at its next system call, as now. `docs/posix-status.md` will
say so. Go programs have their own runtime glue, so the SDK refuses the flag
there. It also refuses programs that use guest-local continuations, until that
combination is tested.

### Grouped programs and the copy-on-write thread

Translation turns a poll's load into a translated load, so polls should work in
groups without special code, at a higher cost per loop. That is this work's
part. Merging the poll with the group's checkpoint, for one check per loop,
comes after copy-on-write lands. It needs this from that thread:

1. The word at replica offset 48 keeps meaning "zero: look", with room for one
   more reason. Restoring it to idle must recheck a pending signal as it
   rechecks a stop or request.
2. The full checkpoint returns when there is nothing to acknowledge. It does
   not park or trap.
3. The checkpoint runs before the program's own poll at the same loop header,
   so a pause or grace is acknowledged before a handler runs.
4. A kernel write to a running thread's channel page is safe after `fork`:
   either it breaks the share, or channel pages are never shared.

Ordinary programs need none of this. Grouped support can ship separately.

## Fork instrumentation

- A handler may call `fork`, so each poll is a possible fork point. Resume code
  is now generated on demand, so nothing is added to the loop to replay a fork.
- More functions must be able to save their frames. If no handler that a poll
  can reach may fork, nothing is added. Without compiler facts, any function
  with a handler's signature counts, which in a large program can mean most of
  it. In dash it is 468 functions instead of 403.
- Compiler facts are tied to a hash of the code, which polls change. The link
  adds the polls before it records the hash. The facts stay true, since they
  name functions and number the indirect calls in each, and a poll adds neither.

## Cost for programs that do not opt in

- Their code does not change, and no system call does more work.
- When a signal is generated, the kernel checks one flag per process.
- The new libc function is linked only with the flag. Changing libc still
  changes package cache keys, so packages rebuild once.

## Compatibility numbers

| | Now | After |
|---|---|---|
| `ABI_VERSION` | 56 | 56; existing programs stay valid |
| `HOST_ADAPTER_VERSION` | 214 | 215 |
| Kernel request | 608 is the last | none added; 609 stays free |
| Program extension | | `kandelo.signal-poll.v1`, a declaration like `kandelo.resume-map.v1` |
| Channel region | retirement word at 65,608 | unchanged, plus the poll word at 65,616 |

- A host that does not know the extension refuses the program. The program does
  not silently lose its signals.
- The kernel learns from the same import, when it launches a program, that it
  has to set the word. It already looks for `kandelo.psync.v1` this way.
- #1915's word was at 65,608, which is now the retirement word.

## What to keep from #1915

| Part | Decision |
|---|---|
| Test fixture `signal-checkpoint.c` and its Node and browser tests | Keep and extend |
| Poll pass `signal_polls.rs` | Rewrite; keep its typed-loop tests |
| Kernel tracking `signal_work.rs` | Drop |
| Stop reported once every task is held | Keep the rule, for every program; rewrite on `develop`'s waits |
| Request 609, host import, `kernel-worker.ts` changes | Drop |
| Timer deadlines | Drop; #2501 has them |
| Teardown stack in `__unmapself.c` | Drop; #2639 ends the thread without using its stack |
| Grouped idle word and leaf checkpoints | Belongs to the copy-on-write thread |
| wasm64 `sigaction` with `SA_RESETHAND` | Keep as a separate fix; `develop` still rejects the sign-extended flag with `EINVAL` |

Commits that carry over #1915 code or tests keep Brandon Payton as author.

## Order of work

1. Measure the check: done, see above.
2. The wasm64 `sigaction` fix.
3. Report a stop when every thread is held.
4. The kernel's word, the extension and the libc function, with retirement
   clearing the poll word too.
5. The pass and the SDK flag.
6. Tests, docs and the draft PR against `develop`, with grouped wasm32 working
   through translation.
7. Later, after copy-on-write: one check per loop in groups.

## Tests

Tests wait for events and have no fixed sleeps. Each busy loop is checked to
make no system call of its own.

| Level | What |
|---|---|
| Kernel unit tests | the word for blocked, directed and shared signals, stop and continue, exec, fork, thread exit |
| Pass unit tests | typed loops, recursion, tail calls, exception regions, excluded channel code, wasm32 and wasm64 |
| Programs, on Node, Chromium, Firefox and WebKit | the cases below |

Program cases (`host/test/fixtures/signal-polls.c`): `alarm`; a repeating
`ITIMER_REAL`; `siglongjmp` out of a loop; `fork` in a handler, from the main
thread and from another, with a loop that goes on in the child; a signal to a
busy thread; recursion; stop and continue as the parent sees them;
`SA_RESETHAND`; and Ctrl-C at a terminal. They run as ordinary wasm32, ordinary
wasm64 and grouped wasm32. `host/test/fixtures/busy-stop*` covers stops of
programs without polls.

Full suites and the full benchmark are the maintainer's.

## Differences from the approved design

- **Who sets the word first.** A new thread's word starts as zero, because the
  channel's region is cleared. The thread's first poll sets it. Neither host nor
  kernel has to prepare it.
- **`fork`.** A stale `link` in a child does not always heal by itself: the
  word it points at was copied with the parent's address in it. The kernel
  clears the word of the thread that forks before the memory is copied. The
  child's first poll then finds its own channel, and the parent polls once more.
- **A second signal.** A system call's answer delivers one signal. If another
  waits, the kernel clears the word again as the thread leaves the kernel.
- **Ctrl-C at a terminal.** `develop` applied its default action only at the
  program's next system call. Now the process ends at once, as with `kill`.
- **The libc function** is compiled into the program by the link with the
  flag, and is not in `libc.a`.
- **Cancelling a thread** that computes with `PTHREAD_CANCEL_ASYNCHRONOUS` stays
  unsupported: Kandelo's `pthread_cancel` sends no signal.
- **A pthread that forks in the middle of a loop.** If its child later creates a
  thread in the slot that the forking thread had in the parent, a loop that was
  active across the fork can look at that thread's word until its next poll
  fires. A signal then waits for the next system call or poll.

## Measured with the finished pass

Node.js 24, one Worker per sample:

| | Without polls | With polls |
|---|---|---|
| Lua 5.2.4, size | 273,916 bytes | 295,492 bytes (+7.9%) |
| Lua, mean of four benchmarks | | 15% slower (fib 18%, sort 9%, strings 12%, matrix 21%) |
| dash 0.5.12, size with fork instrumentation | 234,901 bytes | 257,531 bytes (+9.6%) |
| dash, a counting loop, one run | 163 ms | 188 ms |

Adding the polls after `wasm-opt` instead made no difference that could be told
from noise. Real programs in browsers and the full benchmark were not measured.
