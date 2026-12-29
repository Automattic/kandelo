# JSC-TERMINATE-WASM-LOOP

Status: confirmed on Playwright WebKit build webkit-2405 (reported as 27.2)
on macOS; an earlier probe of the same defect also reproduced on webkit-2359
and webkit-2388. Released Safari has not been checked. Not filed.

## Defect

`Worker.terminate()` does not stop a dedicated worker that is running a
WebAssembly loop. The worker's thread keeps running, with its CPU time and
memory. HTML's "terminate a worker" aborts the script the worker is running.
WebKit does stop a JavaScript loop, and Chromium and Firefox stop both.

## Why Kandelo is affected

Each guest process and pthread runs in its own Worker. When a process is
killed, its threads usually leave Wasm at their next system call. A thread
that makes none, because it computes or sleeps in its own
`memory.atomic.wait`, does not. On WebKit nothing else stops it: Kandelo may
not call `terminate()` before the Worker has collected its instances
([`JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN`](../JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN/entry.md)),
and the call would stop the wait but not the loop.
Before this workaround, each kill of a busy program left one CPU busy until
the machine was destroyed
([#2127](https://github.com/Automattic/kandelo/issues/2127)). A thread left
computing by `exec`, or by another thread's `exit`, stayed the same way.

## Workaround and its cost

The thread leaves Wasm by itself. Beside the thread's channel is a
*retirement word* (`wasm_posix_shared::retirement`), which the host clears
when it retires the thread. On JavaScriptCore the host rewrites the programs
it loads to read that word and trap when it is clear
(`crates/retirement-checks`):

- at every loop header;
- before calls outside loops that branching recursion or tail calls could
  repeat;
- before each 100 ms slice of a program's own atomic wait.

The Worker then ends as any other does. The word says the thread is retired;
no timing decides it. A slice's length only bounds how long a waiting thread
takes to look.

Until it is cleared, the word holds its own channel's address, and each check
in a loop loads from the address the check before it loaded. This matters:
JavaScriptCore moves an ordinary load of a fixed address out of a loop that
writes no memory, and the thread then never sees the word change. With such
loads, six of the nine cases that `killed-busy-worker.spec.ts` covers left a
Worker running. An atomic load is
safe too, but JavaScriptCore forgets what it knows about memory at each one,
which slowed PHP by 11 to 13%.

- **Main programs** are rewritten once per compilation, in a Worker of the
  kernel (`host/src/retirement-checks-service.ts`).
- **Side modules** are rewritten in the process Worker that loads them
  (`host/src/retirement-checks.ts`).
- **Generated fork resume code** is rewritten by the Worker that generates it
  (`host/src/fork-resume-service-worker.ts`).
- **Programs in shared-memory groups** already have safe points and are left
  alone.

If a program cannot be rewritten it runs without checks, and the console says
so.

Cost, on WebKit only (webkit-2405, Apple silicon, other work running on the
machine). Other engines run programs as built. The full benchmark suites have
not been run.

**While a program computes.** The checks cost time for as long as it runs, and
no cache reduces that. How much depends on the code. Medians, with the program
already compiled:

| Program | Slower by |
|---|---|
| perl | 8 to 10% |
| php, arithmetic and sorting | 1 to 4% |
| php, function and method calls | -1 to 0% on a quiet machine, 3 to 6% on a busy one |
| gawk, gzip, SpiderMonkey | 1 to 4% |
| xz | 2 to 6%, noisy |
| bzip2, sqlite | -3 to +1%, within noise |

Two runs of each. The average of the eight programs is 2 to 3%, which hides
that spread. Small loops written to find the extremes, two runs that agree:

| Loop | Slower by |
|---|---|
| Tiny recursive function, whose compiled body is a short loop (`fib`) | 25 to 28% |
| `qsort` with a small comparison function | 14 to 18% |
| Matrix multiply | 3% |
| Byte scan; arithmetic where each step needs the last | under 1% |

Nearly all of the cost is in the loop checks, except in `qsort`. With only the
checks before calls, php ran 1 to 2% slower, gawk 2%, perl 1% and `fib` no
slower. Those checks are what stops a program that is deep in branching
recursion without a loop.

**When a program is compiled.** The launch waits for the rewriting, and the
larger module then takes a little longer to compile. The first launch on a
new machine of a command that does almost nothing, two runs, medians of eight:

| Program | Size | Rewriting | Launch longer by |
|---|---|---|---|
| sqlite | 2 MB | about 7 ms | within noise |
| perl | 7 MB | 14 ms | 6 ms |
| php | 32 MB | 54 ms | 74 to 86 ms |
| SpiderMonkey | 43 MB | 75 ms | within noise (launches take about 1 s) |
| clang | 52 MB | 147 ms | 173 ms |

Later launches reuse the compiled module while the module cache holds it: as
long as a process runs the program, and for 30 seconds after, except that a
program over 16 MB gets those 30 seconds only from its second launch. After
that, and after a page reload, the next launch pays again. Each process that
loads a side module rewrites it again.

**Memory.** Rewriting used at most 17 MiB of working memory. Modules grow by 1
to 5%.

## Evidence

`repro.html`, three runs per engine, macOS, 2026-12-22. The time is how long
after `terminate()` the worker's Web Lock was released:

| Engine | Idle | JavaScript loop | Wasm loop |
|---|---|---|---|
| WebKit webkit-2405 (27.2) | under 1 ms | under 1 ms | not within 10 s, 3 / 3 |
| Chromium 160.0.8195.19 | under 1 ms | 2.0 s | 2.0 s |
| Firefox 162.0 | under 2 ms | under 1 ms | under 1 ms |

A worker blocked in `memory.atomic.wait32` was stopped on all three engines, in
0.8 ms on WebKit (one run of a copy of the page with that worker added,
2026-12-24). A program's own waits therefore need checks only because of the
drain.

Under Kandelo on webkit-2405, killing programs that had each touched 64 MiB.
CPU and resident size are those of the page's own process:

| | Kills | CPUs busy | Resident size | Workers left |
|---|---|---|---|---|
| Without checks | 6 | 5.79 | 1,121 MB | 6 |
| With checks | 6 | 0.01 | 877 MB | 0 |
| With checks | 20 | 0.01 | 1,116 MB | 0 |
| With checks | 60 | 0.00 | 1,063 MB | 0 |

`apps/browser-demos/test/killed-busy-worker.spec.ts` covers a loop, recursion,
a pthread, an atomic wait, a fork child, a side module, `exec` and `exit`. It
fails on WebKit without the checks.

## Why this is not a Kandelo defect

`repro.html` contains no Kandelo code: a worker, a Web Lock and a six-byte
Wasm loop. Its idle and JavaScript workers show that the lock is released
when a worker does stop.

## Draft upstream report

Not filed.

Title: `Worker.terminate()` does not stop a worker running a WebAssembly loop

Product: WebKit, component JavaScriptCore.

Steps: serve `repro/` from `http://127.0.0.1` and open `repro.html`.

Expected: each worker's lock is released soon after `terminate()`.

Actual: the lock of the worker in the Wasm loop is never released, and its
thread keeps a CPU busy. A JavaScript loop is stopped at once.

## Removal criteria

Both, on every Safari and WebKit build Kandelo supports:

1. `repro.html` does not reproduce. `runtime-workarounds run` fails when that
   first happens on the pinned Playwright WebKit; no CI workflow runs it, so
   it is noticed in the weekly pass. Confirm it on a released Safari.
2. The drain of `JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN` is gone, by that
   entry's own criteria. Until then a Worker may not be terminated before its
   thread leaves Wasm.

Kandelo's docs do not name the oldest Safari it supports. Settle that first.

Then a killed thread's Worker can be terminated at once, as on other engines.

**Delete**

- `crates/retirement-checks`, and its lines in `Cargo.toml` and
  `packages/registry/kernel/build.toml`.
- `host/src/retirement-checks*.ts`, `host/web/src/retirement-checks*.ts`,
  `host/test/retirement-checks.test.ts` and their lines in
  `host/web/vite.config.ts`,
  `scripts/ci-vitest-evidence-classes.tsv`,
  `host/test/wasm-instance-retention.test.ts` and the allowances in
  `host/test/kernel-scratch-contract.test.ts`.
- `wasm_posix_shared::retirement`, its output in `tools/xtask/src/dump_abi.rs`,
  and the kernel's `kernel_retirement_checks_module32_*` exports. This bumps
  `HOST_ADAPTER_VERSION`, not the program ABI: programs do not know the word,
  so no package is rebuilt.
- Every other tagged site (`git grep JSC-TERMINATE-WASM-LOOP`). A tag marks
  where a value is declared or decided. Code that only passes it on, such as
  `retirementChecks` in the launch messages, stops compiling when the
  declaration goes.
- The paragraphs on retirement checks in `docs/in-thread-kernel.md` and
  `docs/architecture.md`.

**Keep**

- `killed-busy-worker.spec.ts`, `killed-busy-worker.test.ts` and their
  fixture. They hold on every engine, however a thread is stopped, and show
  that the removal is safe.
- `crates/kernel/build/private_module.rs`, which also builds the fork resume
  generator.
- `prepareChannel`, without the address it stores: every engine needs the
  channel cleared.
- The safe points of programs in memory groups
  (`crates/shared-memory-instrument`), which are not part of this workaround.
- This entry, as `retired`.
