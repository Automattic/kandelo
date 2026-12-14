# In-thread kernel syscalls: design, spike and staged migration

Status: design and prototype (2026-12-13). Nothing here is the default
runtime. The prototype is behind the `direct-entry` cargo feature and a
compile-time libc flag; stock kernels and the stock sysroot are unchanged.

## Purpose

Every Kandelo syscall today crosses from the process Worker to the single
kernel Worker and back. The archived round-trip measurement
([2026-12-06](https://github.com/Automattic/kandelo/blob/cb3466784f49b6f89106e8e942ed72839d898ce9/docs/measurements/2026-12-06-syscall-round-trip.md))
put an ordinary Node `getpid` at 31.6 µs, of which the kernel's Wasm
handler was 1.8 µs. The rest is two Worker crossings (12.3 µs) and
JavaScript dispatch and completion (12.1 µs). The architecture document
records that tweaks to that path do not pay. The cost is structural.

This design runs the kernel in the calling thread instead: each process
Worker instantiates the kernel module against the one shared kernel memory,
and libc calls the kernel's entry as a plain Wasm import. The spike and
prototype below show:

- musl's `getpid()` through the real host and kernel at 0.24 µs in
  Chromium, 0.37 µs in Firefox, 0.26 µs in WebKit and 0.28–0.33 µs in Node,
  against 19.5–26.1 µs on the channel in the same session: 71–87× faster;
- `stat` at 2.2 µs (channel 28.8 µs), `open`+`read`+`close` at 3.5 µs
  (83.3 µs), and a pipe round trip between two processes at 35 µs (124 µs),
  with the blocked reader sleeping inside the kernel and woken by the
  writer's thread;
- 18 processes in `stat` loops at 7.5× the channel's aggregate throughput
  under one big kernel lock;
- signal semantics preserved on the direct path (`SIGPIPE` death, `EINTR`,
  `SA_RESTART`), the ABI digest unchanged, and the grouped backend
  untouched.

The rest of this document is the design that makes that the default
safely, and the order to do it in.

## Summary of the design

1. **Direct calls.** Each process Worker (and later each thread Worker)
   instantiates the kernel module on the shared kernel memory, with its own
   shadow stack and TLS block allocated in that memory. The kernel's
   `kernel_direct_syscall` export is passed to the program as its
   `kernel.kernel_direct_syscall` import, so the call is Wasm to Wasm.
2. **The request format does not change.** libc writes the ordinary channel
   request (header and opaque record) into its own channel and passes the
   channel's address. The kernel copies it out through the existing
   `host_proc_read_bytes` import, dispatches it through the same
   `handle_owned_channel_allocation` the channel path uses, and copies the
   result and any caught-signal record back. Marshalling, validation and
   signal handoff are shared with the channel path.
3. **Guest memory access without JavaScript.** In a process Worker, the
   kernel's `host_proc_*` imports are bound to a small *bridge* module that
   imports both the kernel memory and that one process's memory
   (multi-memory) and copies with bounds-checked `memory.copy`. Guest code
   never imports kernel memory.
4. **One big kernel lock first.** A futex-style lock word in kernel memory
   (`crates/runtime-core/src/kernel_sync`) serializes every kernel entry from every instance,
   including the kernel Worker's. Uncontended entry is one compare-and-swap.
   A syscall that must block releases the lock and sleeps on its thread's
   wake word; wakers notify it from inside kernel code.
5. **Per-syscall eligibility is the migration switch.** The direct entry
   refuses any request it does not yet handle *before any side effect*, and
   libc then uses the channel. This is FreeBSD's `MPSAFE` column applied to a
   transport instead of a lock.
6. **Host-bound work stays on the kernel Worker.** Imports that need the
   kernel Worker's JavaScript state (host file handles, sockets, timers,
   Worker creation) are never reached from a direct entry: eligibility
   keeps those syscalls on the channel. The kernel Worker becomes the
   host-service thread for them.
7. **The kernel Worker learns about direct work through a doorbell.** A
   direct entry that leaves wake records for requests the kernel Worker has
   parked, or a pending exit, bumps and notifies a doorbell word the kernel
   Worker watches with `Atomics.waitAsync`.

## Where the time goes now

From the archived measurement, Node, ordinary backend, load 4.6:

| Phase | µs |
|---|---|
| Worker crossings (request notify → kernel ready, reply notify → guest wake) | 12.3 |
| Host dispatch and completion (JavaScript) | 12.1 |
| Kernel Wasm handler | 1.8 |
| Total `getpid` | 31.6 |

A direct call removes both crossings and all of the JavaScript. What remains
is the kernel handler plus the copy of the request in and out of process
memory.

## Facts verified first

### Kernel memory and instance cost

`kernel.wasm` (`local-binaries/source-only-v1/kernel.wasm`, 4.04 MiB) imports
`env.memory` as shared, 22 initial and 16384 maximum pages, and its data
segments are passive behind an atomic init flag. The linker's start function
initializes the segments once; a second instance on the same memory skips
initialization.

Instance cost, repeated on this machine (`benchmarks/in-thread-kernel/instance-cost.mjs`,
Node 24.15, Apple M3 Max, 14 CPUs, one-minute load 42 during the in-isolate
run and about 12 for the Worker runs):

| Measurement | Result |
|---|---|
| Compile `kernel.wasm` once | 40.9 ms |
| 100 instances in one isolate, stub imports, one shared memory | 1.92 ms and 0.40 MiB RSS per instance |
| One instance per Worker, Module posted to the Worker | 0.37 ms median instantiation (0.29–5.3 ms) |
| 20 bare Workers | 9.2–9.5 MiB each |
| 20 Workers each with a kernel instance | 9.85–9.95 MiB each, so +0.3–0.7 MiB per instance |
| Shared kernel memory | 1.38 MiB, not duplicated per instance |

Workers that receive the same `WebAssembly.Module` share compiled code; the
instance adds globals, tables and a few hundred KiB of engine metadata. This
matches the earlier study (0.45 MiB, 0.55 ms).

### Blocking and engine primitives

Engine-level microbenchmarks (`benchmarks/in-thread-kernel/node-micro.mjs`, `browser-micro.mjs`), dedicated Workers,
no Kandelo code. The "kernel" module imports a shared memory and the
"process" module imports the kernel's exports:

| Operation | Node 24 | Chromium 159 | Firefox 159 |
|---|---|---|---|
| Cross-instance Wasm→Wasm call (no-op) | 3.4 ns | 2.0 ns | 3.7 ns |
| Same, through a JavaScript wrapper | 21.6 ns | 13.1 ns | 138 ns |
| Uncontended lock + unlock around a trivial body | 5–10 ns | 2.6 ns | 6–25 ns |
| Multi-memory copy, 64 B in and 144 B out, under the lock | 10.5 ns | 6.2 ns | 103 ns |
| Two-Worker blocking wake/notify round trip | 13.5 µs | 5.2 µs | 19.5 µs |
| Same with a 1000-iteration spin before waiting | 1.1 µs | 0.15 µs | 30.9 µs |

The machine was heavily loaded during this table (load 57–72, other agents'
builds), so absolute values are noisy; the ordering is what matters. WebKit
27.2 ran the kernel-level spike below, including the multi-memory bridge.

Blocking with `memory.atomic.wait32` and `Atomics.wait` is permitted in
dedicated Workers in every target engine and in Node `worker_threads`. The
main thread never runs kernel code in this design.

## Spike

Code: `crates/runtime-core/src/kernel_sync`, `crates/kernel/src/wasm_api/direct.rs`,
`crates/kernel/build.rs`, `benchmarks/in-thread-kernel/spike.mjs` and
`spike-browser.mjs`.

### Making the kernel thread-safe enough to instantiate twice

- **Stack.** The kernel's `__stack_pointer` is a module-defined global
  initialized to 1 MiB, so every instance would start on the same stack.
  With `direct-entry`, `build.rs` exports `__stack_pointer`. The kernel
  Worker's instance keeps the linker's stack. The spike gave every other
  instance its own 256 KiB stack. The prototype now uses three stacks (see
  [Kernel memory per thread](#kernel-memory-per-thread)): a static boot
  stack that a new instance borrows to create its descriptor, a 4 KiB stack
  of its own, and one shared 1 MiB stack for everything that runs with the
  kernel lock held. Host code sets the global before calling any kernel
  export.
- **TLS.** With shared memory, lld already defines `__tls_base`,
  `__tls_size`, `__tls_align` and `__wasm_init_tls`; the build exports them.
  The linker's start function points `__tls_base` at the static TLS block
  only in the *first* instance to run it (the kernel Worker's). Every other
  instance must call `__wasm_init_tls` with its own block before running
  kernel code, or its thread-locals alias address 0. The prototype keeps one
  `#[thread_local]` (the instance's thread descriptor). Wasm globals are
  per-instance, so TLS costs one global read.
- **Lock.** `KernelLock` (`crates/runtime-core/src/kernel_sync`) is Drepper's three-state
  futex mutex plus an owner and recursion depth: uncontended acquisition is
  one `i32.atomic.rmw.cmpxchg`; contended acquisition spins up to 2000
  iterations (Solaris-style adaptive spinning, on the assumption that the
  holder is running a short syscall) and then sleeps with
  `memory.atomic.wait32`. The lock is recursive for its owner so the kernel
  Worker can hold it across a whole entry and again around each export.

### Results

The real kernel, built with `direct-entry`, instantiated in a kernel Worker
and in N process Workers on one shared memory. A Wasm "process" module
writes a `getpid` channel request into its own memory and calls
`kernel_direct_syscall` through a plain import. Medians of seven rounds of
10⁶ calls:

| Engine | Direct `getpid` | Refused call (entry + 72-byte header copy, no lock) |
|---|---|---|
| Node 24.15 | 234–246 ns | 8.3 ns |
| Chromium 159.0.8154.6 | 195 ns | 8.1 ns |
| Firefox 159.0 | 274 ns | 14.8 ns |
| WebKit 27.2 | 194 ns | 13.1 ns |

Lock entry and exit made from JavaScript (what the kernel Worker pays per
export) cost 10.4 ns in Node. The ~225 ns that remains is the kernel's
generic channel dispatch (task binding, retry activation, descriptor fence
check, outer-scope cleanup, signal check, result encoding); a dedicated fast
path for scalar syscalls can remove most of it.

The stop criterion (direct `getpid` under about 2 µs) is met by roughly an
order of magnitude in every engine.

Contention under the single lock, every process in a tight `getpid` loop
(Node):

| Processes | ns per call per process | Lock sleeps |
|---|---|---|
| 1 | 244 | 0 |
| 2 | 655 | 15,793 |
| 4 | 1,532 | 74,125 |
| 8 | 4,318 | 267,299 |
| 14 | 9,182 | 641,135 |
| 18 | 11,892 | 1,120,356 |

The lock serializes the ~240 ns handler, and once the spin budget runs out
each handoff costs a futex wake. Even at 18 processes each call is still
2.6× faster than an uncontended channel call, but this is the case that
justifies marking hot read-only syscalls lock-free first (`getpid`,
`getppid`, `clock_gettime` read immutable or atomic state), then splitting
the lock where measurements show it.

## Prototype

Code in this branch:

| Area | Files |
|---|---|
| Kernel lock and wake words | `crates/runtime-core/src/kernel_sync/`; loom models in `benchmarks/in-thread-kernel/sync-check/` |
| Direct entry, thread descriptors, doorbell, sleep path | `crates/kernel/src/wasm_api/direct.rs` |
| Sleep queue (`sleep(chan)`/`wakeup(chan)`) | `crates/runtime-core/src/sleepq.rs`, hooks in `wakeup.rs` and `signal.rs` |
| Kernel-owned namespace predicate | `crates/runtime-core/src/rootfs.rs` (`namespace_is_kernel_owned`) |
| Kernel Worker: lock around every entry, descriptor release per Worker generation, doorbell, host-interest publication | `host/src/kernel-entry-gate.ts`, `host/src/kernel.ts`, `host/src/kernel-worker.ts` |
| Process Worker: kernel instance, bridge, clocks, entropy | `host/src/direct/` |
| Worker init messages | `host/src/worker-protocol.ts`, `host/src/node-kernel-worker-entry.ts`, `host/src/browser-kernel-worker-entry.ts` |
| libc | `libc/glue/channel_syscall.c` (`KANDELO_DIRECT_SYSCALLS`, `KANDELO_CHANNEL_SPIN`) |

### Request path

```
libc __do_syscall_impl (process Worker)
  marshal request into own channel (unchanged)
  kernel_direct_syscall(&channel)            -- Wasm import = kernel export
    kernel instance (same thread, own 4 KiB stack and TLS)
      host_proc_read_bytes(pid, chan, scratch, 72)   -- bridge: memory.copy
      [record: copy record_len bytes]
      BKL.acquire
      switch to the shared kernel stack
        eligibility (before any side effect) --> DIRECT_FALLBACK
        kernel_set_current_tid(pid, tid)
        handle_owned_channel_allocation(scratch, ..., transport)
        [blocking pipe transfer: register on the sleep queue, return to
         the own stack, sleep, step again with the retry token]
        exit-signal check --> DIRECT_EXITED
        dequeue one caught signal into scratch
        doorbell if the kernel Worker must settle anything
      back to the own stack
      BKL.release
      host_proc_write_bytes(pid, chan+56, result) + record + signal area
  read result from channel, unmarshal, deliver signal (unchanged)
```

A refusal leaves libc on the existing channel path for that call.

### What runs direct in the prototype

| Syscall | Condition |
|---|---|
| `getpid`, `getppid` | always |
| `clock_gettime` | `CLOCK_REALTIME`, `CLOCK_MONOTONIC` (CPU clocks are host-accounted) |
| `stat`, `lstat`, `fstatat`, `open`, `openat` | namespace entirely kernel-owned (no host-backed mount, no host root, no persistent overlay) |
| `fstat`, `lseek` | descriptor is a rootfs or tmpfs file |
| `read`, `write` | descriptor is a tmpfs file or a kernel pipe |
| `pread`, `pwrite` | descriptor is a tmpfs file |
| `close` | descriptor is a rootfs/tmpfs file or a kernel pipe |

Content I/O on rootfs files falls back for now: their bytes may be paged from
the image through `host_image_read`, or copied up from it on write, and only
the kernel Worker holds the image reader. The image is immutable, so this is a
class A import: the fix is to hand each process Worker its own reader (a
shared byte buffer, a Node file path, or a read-only OPFS handle). The
prototype found this gap with the debug mode, which reports any
Worker-only import a direct instance reaches: a direct `read` of
`/etc/passwd` reached `host_image_read` and returned `ENOSYS` before the
eligibility rule was tightened.

For every call the process must be running (not stopped), not grouped, and
have no `MAP_SHARED` mapping, and no file may have a shared file-backed
mapping anywhere in the machine (the descriptor fence reads other processes'
memory). Cancellation-point requests are accepted; signal-deferring host
completions are not.

### Blocking: a pipe read with a writer in another process

A `read` or `write` on a kernel pipe that would block, on a blocking
descriptor, sleeps inside the kernel:

1. The first attempt returns the kernel's internal `EAGAIN`. The direct
   entry takes the kernel's blocking-retry token (the same authority the
   host takes for a parked channel request), registers the thread on
   `WaitChannel::Pipe(idx)` in `sleepq`, arms its wake word, and releases
   the lock.
2. It sleeps on the wake word with `memory.atomic.wait32`.
3. Any change of that pipe's readiness, by any thread or by the kernel
   Worker, already pushes a `WAKE_READABLE`/`WAKE_WRITABLE` record through
   `wakeup::push`; that function now also wakes matching sleepers. Signal
   generation wakes every sleeper. Producers need no changes.
4. The sleeper reacquires the lock and replays the request with the retry
   token. On a terminal result it releases the token. A pending signal
   returns `EINTR` and libc runs the handler and applies `SA_RESTART` as it
   does for a channel `EINTR`. A cancellation request with wake authority
   does the same. A process that stopped or gained a shared mapping while
   asleep is handed back to the channel path, which is safe because nothing
   was transferred.

Arming the wake word while holding the lock, before deciding to sleep, is
what makes the handoff free of lost wakeups. The loom models in
`benchmarks/in-thread-kernel/sync-check/tests/loom.rs` check this. An earlier version of one
model armed the word and slept *without* re-checking its condition; loom
found the lost wakeup that permits, which is exactly the rule the kernel
path follows.

### Doorbell and host interest

Direct pipe writes push wake records that only matter to requests the kernel
Worker has parked on the channel path. The kernel Worker publishes "I hold
parked requests" into kernel memory as the last step of every kernel entry,
still under the lock (`kernel_direct_set_host_interest`, from
`activeChannelRequests`). A direct entry rings the doorbell only when that is
set, a kernel-owned park exists, or an exit is pending; otherwise it discards
the pipe readiness records, whose in-kernel effects (sleepers, parks, epoll
candidates) happened at push time.

Without this gating every direct pipe write woke the kernel Worker, which
then contended for the lock: a pipe round trip measured 60–100 µs with the
doorbell always on and 22 µs with it off. With the gating it measured
27–39 µs. The residue is the heuristic publishing a stale "interested" value
after some entries; a precise count of parked requests is follow-up work.

Discarding records is only safe if nothing else in the kernel Worker waits
for them, and the first version missed one consumer: the host's stdin pump
pushes more bytes into a process's stdin pipe only when a pipe-writable
record says a read drained it. A direct read that drained host stdin
dropped that record, the pump never resumed, and the reader slept forever.
An autoconf `configure` fed to `sh` on stdin hung this way on the first
whole-workload run. Interest now also covers host stdin pipes with
undelivered bytes or a pending close, and `sysbench stdin` (read 1 MiB of
host stdin to EOF) is the regression test: it hangs with the fix reverted.
This is the general risk of the discard: every host-side consumer of wake
records must be counted in interest, or the records must be kept for pipes
with a host endpoint. Stage 1 should replace the heuristic with a per-pipe
"host endpoint" mark in the kernel, so the decision is made where the pipe
state lives.

### Prototype measurements

All Node measurements in this section use the real `NodeKernelHost`
(`benchmarks/in-thread-kernel/run.ts`), the guest `sysbench.c` built three
ways (stock glue, `KANDELO_DIRECT_SYSCALLS`, `KANDELO_CHANNEL_SPIN=20000`),
fork-instrumented, and report the median of five rounds after a warm-up
round. The channel arm uses the stock kernel; "direct off" uses the
direct-entry kernel with `KANDELO_DIRECT_SYSCALLS=0`, which isolates the
cost the kernel lock adds to the channel path. See
`benchmarks/in-thread-kernel/README.md` to reproduce.

#### Node, real host, one process

`benchmarks/in-thread-kernel/table.mjs`, real `NodeKernelHost` booted with
the canonical rootfs (`ROOTFS=default`, so the kernel serves `/` and `/tmp`),
a fresh host per run, three repetitions in alternating variant order, median
of per-run medians of five rounds. One-minute load 4.7–18.7. Machine: Apple
M3 Max, 14 CPUs, macOS 27.2, Node 24.22.1.

| Test | Channel (stock kernel) | Direct kernel, direct off | Direct | Arm (a): spin both sides | Channel ÷ direct |
|---|---:|---:|---:|---:|---:|
| `getpid` | 25.7 µs | 23.3 µs | 329 ns | 22.2 µs | 78× |
| `getppid` | 58.6 µs | 25.2 µs | 331 ns | 20.2 µs | 177× |
| `clock_gettime(CLOCK_MONOTONIC)` | 25.9 µs | 32.3 µs | 980 ns | 22.4 µs | 26× |
| `stat` (tmpfs file) | 28.8 µs | 30.1 µs | 2.2 µs | 25.2 µs | 13× |
| `fstat` | 27.9 µs | 27.7 µs | 990 ns | 21.3 µs | 28× |
| `open` + `read` + `close` (tmpfs, 100 B) | 83.3 µs | 98.1 µs | 3.5 µs | 78.2 µs | 24× |
| pipe ping-pong between two processes (round trip) | 124 µs | 125 µs | 34.9 µs | 128 µs | 3.6× |
| create + write + close + unlink a file | 132 µs | 161 µs | 45.0 µs | 112 µs | 2.9× |
| `fork` + `_exit` + `waitpid` | 48.5 ms | 48.4 ms | 49.5 ms | 49.4 ms | 1.0× |
| `fork` + `exec` + `waitpid` | 94.0 ms | 93.0 ms | 94.3 ms | 96.1 ms | 1.0× |

Reading the table:

- "Direct off" (the direct-entry kernel with direct syscalls disabled) is
  within noise of the stock channel: the kernel lock the kernel Worker now
  takes around every entry costs nothing measurable on the channel path.
- Arm (a) gains 10–20% on single calls and nothing on pipes. It removes part
  of the crossing but none of the JavaScript dispatch.
- `clock_gettime` is slower than `getpid` because the kernel calls back out to
  JavaScript for the time (`host_clock_gettime`, BigInt arithmetic). A
  vDSO-style answer (stage 3) would remove that.
- The pipe round trip is two kernel sleeps and two wakeups across Workers;
  its floor is the engine's cross-thread wake latency (13.5 µs per wake at
  load in the micro table, 22 µs per round trip with no doorbell traffic).
  Spinning briefly in `WakeWord::wait` before sleeping is the next step.
- `create-files` still sends `unlink` through the channel, and
  fork and exec are host-side Worker creation, so they do not change.

#### Contention: P processes in `stat` loops

`benchmarks/in-thread-kernel/parallel.mjs stat 5000`, each process in its own
Worker, median per-process cost per call:

| Processes | Channel | Direct (one big lock) | Load |
|---:|---:|---:|---:|
| 1 | 52.0 µs | 2.8 µs | 11.2 |
| 2 | 48.9 µs | 8.2 µs | 11.6 |
| 4 | 83.4 µs | 14.5 µs | 12.5 |
| 8 | 155 µs | 27.2 µs | 11.8 |
| 14 | 261 µs | 45.0 µs | 11.1 |
| 18 | 367 µs | 48.9 µs | 9.9 |

At 18 processes the machine completes about 370,000 direct `stat` calls per
second against 49,000 on the channel, close to what one lock serializing a
~2.2 µs handler allows (~450,000). The two-process row shows the cost of lock
handoff once the spin budget runs out: 8.2 µs rather than the ideal 4.4 µs.
Both point at the stage-3 work: `stat` on immutable metadata without the
big lock.

#### Browsers and Node, the archived round-trip harness

The harness from the 2026-12-06 measurement
(`benchmarks/syscall-round-trip/round-trip.spec.ts`, real kernel Worker and
process Worker, no session or UI), with `KANDELO_SYSCALL_KERNEL` pointing at
the direct-entry kernel and `WASM_POSIX_GLUE_DIR` at the direct glue. The
guest calls musl `getpid()` and `pread(fd, &byte, 1, 0)` on a one-byte tmpfs
file and checks every result. Median of five batch means of 10,000 calls;
three rounds for direct, one round for the same-session channel baseline;
load 4.8–7.2:

| Engine | Channel `getpid` | Direct `getpid` | Channel `pread` | Direct `pread` | Grouped `getpid`, stock kernel / direct kernel |
|---|---:|---:|---:|---:|---:|
| Chromium 159.0.8154.6 | 19.5 µs | 0.24 µs | 19.5 µs | 0.46 µs | 27.1 / 27.2 µs |
| Firefox 159.0 | 26.1 µs | 0.37 µs | 31.6 µs | 0.59 µs | 51.5 / 51.4 µs |
| WebKit 27.2 | 22.6 µs | 0.26 µs | 26.8 µs | 0.43 µs | 28.9 / 28.1 µs |
| Node 24.22.1 | 21.9 µs | 0.28 µs | 24.1 µs | 0.53 µs | 35.4 / 36.0 µs |

Direct `getpid` is 71–87× faster than the channel in every engine. The
prototype leaves grouped processes on the channel (direct support is
planned, see [Grouped processes](#grouped-processes)), and the direct kernel
leaves their timings unchanged. An earlier run at load 34–86 had grouped Node and
Firefox executions hit the harness's guest deadline; the A/B at load about 6
(stock kernel with direct glue,
direct kernel with stock glue, and both direct) and the three-engine rerun
above all passed, so that failure tracked machine load rather than the
direct kernel. It is recorded here because it was observed.

#### Whole workloads

`benchmarks/in-thread-kernel/workload.ts`, timed inside the guest, with the
kernel and every package from the active projection: the baseline, or the
direct variant (`variant.sh direct`: direct-entry kernel package, every
package rebuilt with `KANDELO_DIRECT_SYSCALLS`). Three repetitions each.

| Workload | Baseline | Direct, first prototype | Direct, current prototype |
|---|---:|---:|---:|
| autoconf `configure` (small project, a few hundred short-lived processes) | 35–37 s | 28–29 s | 25.5–26.5 s |
| Shell loop: 50 × (`test`, `test`, `cat`, `ls`) | 12.1–13.8 s | 9.85–9.96 s | 8.79–8.84 s |
| Reading 1 MiB of host stdin | 21.3 ns/byte | 5.5 ns/byte | 5.3–5.5 ns/byte |

The baseline and first-prototype runs were sequential, not interleaved, at
loads between 4 and 20; the current-prototype runs were at load 15–20. The
gap is larger than the run-to-run spread, but the interleaved comparison
(`workload-ab.sh`) is still to be run before these become claims.

### Memory

Measured with `benchmarks/in-thread-kernel/memory.ts` (Node) and
`browser/run.mjs` (Chromium 159, Firefox 159, WebKit 27.2): boot a host, then
start N processes that each make `CALLS` syscalls and block. "Per process" is
(live − idle) ÷ (N + 1), the shell included. Node reports whole-process RSS
(every Worker thread is in it); browsers report the browser's process tree.
Medians of three Node runs and two browser runs, alternating path order.


Three versions of the prototype were measured:

- **v1**: the kernel Worker kept a pool of pre-created descriptors; each
  thread had a 256 KiB kernel stack and a 64 KiB scratch.
- **v2**: no pool. A process Worker creates its descriptor itself on its
  first eligible syscall (lazy attach through a one-slot funcref
  trampoline, `host/src/direct/trampoline.wat`), on a static boot stack.
  Scratch shrank to 8 KiB.
- **v3**: everything that runs with the kernel lock held moves to one
  shared 1 MiB stack, so each thread keeps only a 4 KiB stack. Descriptors
  are freed per exact Worker generation. Separately, source-checkout Node
  hosts stop inlining the source map into the process-worker bundle (below).

#### Node, per process at 100 processes

| Version | `CALLS` | Channel | Direct | Kernel linear memory, channel / direct |
|---|---:|---:|---:|---:|
| v1 | 1 | 30.0 MiB | 26.4 MiB | not captured |
| v1 | 2000 | 38.8 MiB | 26.6 MiB | not captured |
| v2 | 1 | 30.4 MiB | 26.9 MiB | 10.1 / 36.1 MiB |
| v2 | 2000 | 34.8 MiB | 26.8 MiB | 10.1 / 36.1 MiB |
| v3 | 1 | 20.3 MiB | 16.7 MiB | 10.2 / 12.3 MiB |
| v3 | 2000 | 22.9 MiB | 17.6 MiB | 10.1 / 12.3 MiB |

At 18 processes v3 measures 23.7 / 19.8 MiB (`CALLS=1`) and 35.0 /
20.8 MiB (`CALLS=2000`). Idle host RSS with the direct kernel: +14 MiB in v1,
+4.5 MiB in v2, +3.6 MiB in v3.

The v2 → v3 drop on *both* paths is the source-map change. The kernel
Worker's peak JavaScript heap explains the channel path's growth with
`CALLS`: 110 MiB with `CALLS=1`, 297 MiB with `CALLS=2000` at 100 processes;
with direct syscalls it stays at 107 MiB.

#### Browsers, per process (v3)

| Engine | Processes | `CALLS=1` channel / direct | `CALLS=2000` channel / direct | v1, `CALLS=2000` channel / direct |
|---|---:|---:|---:|---:|
| Chromium | 18 | 20.3 / 12.6 MiB | 24.7 / 13.1 MiB | 26.6 / 13.2 MiB |
| Chromium | 100 | 18.9 / 11.2 MiB | 20.0 / 11.6 MiB | 20.0 / 11.7 MiB |
| Firefox | 18 | 22.0 / 17.3 MiB | 28.5 / 17.8 MiB | 28.1 / 17.4 MiB |
| Firefox | 100 | 20.8 / 16.5 MiB | 17.7 / 16.9 MiB | 19.0 / 16.3 MiB |
| WebKit | 18 | 27.1 / 23.8 MiB | 39.5 / 25.6 MiB | 47.1 / 24.9 MiB |

WebKit fails both paths at 100 processes with `fork: Out of memory` (its
Worker memory reservation budget, `host/src/runtime-memory-profile.ts`); this
predates the prototype. Idle tree RSS with the direct kernel: Chromium −2,
Firefox +3.6, WebKit +8 MiB (v1: +6, +16, +19 MiB). The browser bundle never
inlined a source map, so the browsers show no v2 → v3 drop.

Firefox gains least, and its channel numbers are noisy. Four repetitions
on the stock kernel (`CALLS=2000`, per process, each run listed):

| Processes | Channel | Direct |
|---:|---|---|
| 18 | 27.7, 28.4, 28.5, 28.6 MiB | 17.3, 17.4, 17.8, 17.8 MiB |
| 50 | 14.4, 18.3, 22.8, 23.1 MiB | 17.3, 17.6, 17.9, 17.9 MiB |
| 100 | 12.7, 13.3, 15.5, 16.5 MiB | 13.0, 16.8, 17.2, 17.4 MiB |

Direct stays near 17 MiB per process. Firefox's channel processes get
cheaper per process as their number grows and vary widely between runs, so
at 100 processes the two paths are about equal. A direct process costs about
6 MiB more in Firefox than in Chromium. The kernel is not the cause: an idle
kernel instance costs 0.35 MiB per Worker in Firefox (0.41 in Chromium, 0.84
in WebKit) and running attached adds 0.4–0.7 MiB (`browser-instance-rss.mjs`).
The remainder is in the direct path's host JavaScript or Firefox's handling of
it, and is not yet located.

#### Kernel memory per thread

| | v1 | v2 | v3 |
|---|---:|---:|---:|
| Kernel stack per thread | 256 KiB | 256 KiB | 4 KiB (152 bytes used) |
| Scratch per thread | 64 KiB | 8 KiB | 8 KiB |
| Shared | pool of idle descriptors | 32 KiB boot stack | 32 KiB boot stack, 1 MiB lock-held stack (7 KB used by `configure`) |

The shared stack works because of the big kernel lock: only the lock holder
runs kernel code, and a step never sleeps or re-enters on that stack (a
blocking pipe transfer registers on the sleep queue and returns to its own
stack first). `kernel_direct_on_stack`, a ten-instruction `global_asm!`
routine, switches `__stack_pointer` around each locked step. The shared stack
is allocated on the kernel heap at the first attach, so its untouched pages
stay non-resident, and it matches the kernel Worker's own 1 MiB stack, so no
syscall has less stack than on the channel path. When the lock is split, each
lock domain needs its own stack, or threads go back to their own (stage 3).

Descriptors belong to an exact Worker generation (pid and process Memory; a
vfork child shares its parent's Memory under its own pid). The host's
generation ledger frees them once that generation's Worker is retired. That
includes an exec's superseded image, which never reaches a kernel detach.
Before this, signal-killed children and exec'd images kept their
descriptors: 689 were still live after three `configure` runs, and 511
after about 500 `SIGPIPE` rounds.

#### Where a process's memory goes

With direct syscalls the per-process cost is almost entirely the Worker and
the JavaScript loaded into it, not the kernel:

| Node Worker (`worker_threads`, idle) | RSS per Worker |
|---|---:|
| Empty | 9.1 MiB |
| Loading the process-worker bundle as source checkouts built it (4.7 MB, 3.5 MB of it an inline source map) | 27.8 MiB |
| The same bundle with a linked map (1.19 MB; the production `dist` build has the same shape) | 14.1 MiB |
| Only the fork and dynamic-linking modules and their dependencies (0.93 MB) | 12.3 MiB |

`host/src/worker-adapter.ts` now writes a linked `.map` file beside the
bundle. That saves about 14 MiB per process for every Node host run from a
source checkout: tests, benchmarks and local demos.

Further reductions, measured but not made:

- **Loading fork and dynamic-linking code on demand.** About 3 MiB of the
  5 MiB that the process-worker code costs per Worker is fork and
  dynamic-link support. A process that never forks or calls `dlopen` (most
  leaf processes in a build) would save about 2–3 MiB, in Node and the
  browsers alike. Fork capture runs synchronously inside the fork import, so
  the code would have to be loaded ahead of time for every program that
  imports `kernel_fork`.
- **Per-syscall allocation in the kernel Worker.** A sampled heap profile of
  channel `getpid`
  shows about 23.7 KB allocated per syscall (an earlier reading of 19 KB
  miscounted the benchmark's calls). About a third is the entry gate's
  per-ingress capability objects (`createKernelEntryScopedInstance` and the
  void-ingress scope: a Proxy, a frozen facade and a wrapper per export
  looked up) and the rest is scratch-lease views, argument checks and channel
  re-arming. The 30-entry crash history
  (`formatSyscallEntry`) is about 2%. This garbage is what raises the kernel
  Worker's heap peak from 110 to 297 MiB. Reducing it means redesigning a
  security mechanism on the syscall hot path, which the performance
  contract gates on the full benchmark suites; direct syscalls already avoid
  it for every eligible call. Planned as its own workstream:
  [Entry-gate allocation](#entry-gate-allocation).
- **Smaller channel areas.** Each process reserves three 64 KiB pages for its
  main-thread channel and fork-save area. They are address space; a page
  becomes resident only when touched (the header, the used part of the data
  area, the signal area, and the fork-save page on fork). Not measured; the
  expected saving is tens of KiB per process.
- **Grouped processes.** Shared-memory groups translate every guest address
  through Rust-owned page tables and use their own completion protocol.
  Running them direct makes them faster, not smaller (grouping already shares
  their pages). Planned: [Grouped processes](#grouped-processes).

## Inventory of global state

Mechanical inventory (full table and method in
[the global-state appendix](2026-12-13-in-thread-kernel-global-state.md)): 142 non-test `static`
items in `crates/kernel` and `crates/runtime-core`.

| Kind | Count | Thread safety today |
|---|---|---|
| `UnsafeCell`/`Cell`/`RefCell` globals with `unsafe impl Sync` | 59 | Relies on the host serializing every entry |
| Atomics | 48 | Individually safe; compound invariants with other state are not |
| `spin::Mutex` / `Mutex` / `Locked` | 14 | Safe; ordering with the big lock must be fixed (see lock order) |
| Metadata budget counters | 8 | Atomic internally |
| Other wrapper types (allocator, wake buffer, mount tables, caches) | 12 | Mixed; the allocator has its own spin lock |
| Immutable tables | 1 | Safe |

Other mechanical counts that bound the work:

- 105 `unsafe impl Sync` declarations; 28 comments that state a
  single-threaded assumption outright.
- 239 direct `PROCESS_TABLE.0.get()` dereferences and 276 `.0.get()`
  dereferences of global cells in total.
- 26 functions return `&'static mut` to global state
  (`get_process`, `global_unix_socket_registry`, ...); 313 call sites take
  the vestigial `GklGuard` or `get_process*`.
- 370 kernel exports.

The largest single-threaded structures are the process table (with its
ambient "current task" binding), the pipe, FIFO, PTY, socket, epoll, IPC and
message-queue tables, the rootfs and tmpfs globals, the wake-event buffer,
the wait-park queue, the shared-mapping table, and device singletons (audio,
DRM/KMS, framebuffer, input, clipboard).

### Assumptions that something else does not run

1. **Ambient task binding.** `kernel_set_current_tid` installs a one-shot
   binding in the process table that the next dispatch consumes. Two
   exports in sequence (bind, then dispatch) were safe only because nothing
   ran between them. Under the big lock the whole sequence must be inside one
   hold; the kernel Worker holds the lock for a whole void ingress, and the
   direct entry binds and dispatches inside one hold. Finer locking needs the
   binding to move into TLS or into the call's arguments.
2. **`&'static mut` borrows across host imports.** Many paths hold a
   `&mut Process` from `PROCESS_TABLE` while calling host imports. Under the
   big lock that stays sound because the lock is held across the import.
   Splitting the lock requires every such borrow to be scoped under the lock
   that protects its table.
3. **The `GklGuard` outer-scope work.** `gkl_acquire`/`gkl_release` apply
   queued process exits and drain private-mapping releases at the outermost
   kernel scope. That depth counter is now protected by the big lock. It must
   become per-thread (or move into the big lock's depth) before entries can
   overlap.
4. **Wake records and parks drained by one consumer.** The host is the only
   consumer of `WAKEUP_BUFFER` and of kernel wait completions. The doorbell
   keeps that true for the prototype.
5. **`host_proc_*` by pid.** The kernel reads and writes *other* processes'
   memory for shared-mapping coherence, direct wait publication
   (`host_publish_wait_completion`) and fork replay. A process Worker can
   reach only its own memory. Eligibility keeps those paths off direct
   entries.
6. **`currentHandlePid`.** Several host imports (`host_set_alarm`,
   `host_set_posix_timer`, `host_net_listen`, `host_udp_bind/unbind`, and
   stdout/stderr through `host_write` handles 1 and 2) find their process
   through the kernel Worker's "pid being handled". They must take the pid
   explicitly before they can be served from any thread.

## Inventory of host imports

The kernel imports 99 functions (`crates/kernel/src/wasm_api.rs:61-402`,
plus `host_clock_gettime` declared again in `runtime-core`). The import
object is built in `host/src/kernel.ts` (`#buildImportObject`). No import
calls a kernel export synchronously; the entry gate forbids it.

| Class | Imports | Plan |
|---|---|---|
| **A: callable from any Worker** | `host_getrandom`, `host_clock_gettime` (with a shared time base), `host_is_thread_worker`, `host_resolve_export_lazy_url`, `host_image_read` (immutable image: per-Worker reader or shared buffer), `host_proc_read_bytes`/`write_bytes`/`validate_range`/`compare_bytes` *for the caller's own pid*, `host_proc_quiescent_epoch` (a direct caller is never quiescent: answer -1), `host_group_memory_*` data operations *if the Worker already holds the group's Memory* | Served in the process Worker; the bridge serves `host_proc_*` |
| **B: needs the host-service thread** | `host_kernel_wake`, `host_set_alarm`, `host_set_posix_timer`, `host_task_cpu_time`, `host_resolve_resource`/`cancel`/`rejection`, `host_resolved_store_read/write` (OPFS exclusive handle), `host_overlay_*` (15, browser exclusive handle and runtime slot swaps), `host_exchange_source_read`, `host_read`/`pread`/`write`/`pwrite`/`close`/`append*`/`seek`/`fstat`/`fstatfs`/`fpathconf`/`ftruncate`/`fsync`/`fchmod`/`fchown` (handle tables in the kernel Worker), the Node host-directory family (`host_openat`, `host_fstatat`, ... `host_readdir`), `host_net_*`, `host_udp_*`, `host_getaddrinfo`, `host_network_interface` (remote segments), framebuffer and KMS imports, `host_kgpu_kick` | Stay on the kernel Worker. Short term: eligibility keeps their syscalls on the channel. Long term: an Atomics-based RPC to the kernel Worker for the synchronous ones, and fire-and-forget messages for `host_kernel_wake`, timers and kicks |
| **C: must be redesigned** | `host_proc_*` and `host_publish_wait_completion` for *another* pid; `host_proc_quiescent_epoch` as a JS-held epoch map; `host_group_memory_create`/`drop` (a Memory created in one Worker cannot reach the others synchronously); `host_task_cpu_time`'s accounting model | Move the epoch and quiescence state into kernel memory; pre-create group memories in the kernel Worker; account CPU time per task in kernel memory from each thread's own clock; leave cross-process memory work on the kernel Worker, which can reach every process memory |

Rump kernels' `rumpuser` interface and Linux's LKL host operations are the
same classification problem: a kernel running on borrowed host threads needs
a narrow, explicitly threaded host-call surface. The table above is that
surface for Kandelo.

## Threading model and lock plan

- **Threads.** Kernel code runs on: the kernel Worker (all channel requests,
  host callbacks, timers, process lifecycle), and each process Worker that
  has a direct instance (its own direct syscalls). Thread Workers get direct
  instances in a later stage; until then their programs see the import as
  "always fall back".
- **The big kernel lock.** One recursive futex lock word around every kernel
  entry from every instance. The kernel Worker takes it for each whole void
  ingress and around each export call (recursive). A direct entry takes it
  after copying the request and checking eligibility, and drops it before
  copying the result back.
- **Sleeping releases the lock**, as Linux's BKL did (2.0 to 2.6.39) and as
  DragonFly's serializing tokens do. Code that blocks needs no lock-specific
  rewrite: it sleeps on a wait channel and re-runs.
- **Adaptive waiting.** Lock waiters spin (2000 iterations) before sleeping;
  Solaris adaptive mutexes spin only while the holder is running. Kandelo
  cannot see whether the holder's Worker is scheduled, but a holder never
  sleeps holding the lock, so a bounded spin is the right default. The same
  applies to wake words (follow-up: spin briefly before `wait32` in
  `WakeWord::wait`, which the micro table suggests saves 5–15 µs per wake).

### Lock order

There is one lock in the prototype, so the order is trivially "BKL, then
the allocator's internal spin lock, then the per-structure `spin::Mutex`es
that exist today." Before any second lock exists, debug builds get a
lock-order checker in the style of FreeBSD's `WITNESS` and Linux's
`lockdep`: every `KernelLock` gets a class id; a per-thread stack of held
classes lives in TLS; acquiring class B while holding A records the edge
A→B in a global table and panics on the first cycle. The checker is in
`crates/runtime-core/src/kernel_sync/lock_order.rs` behind the `lock-order`
feature (kernel feature `lock-order`), with unit tests for direct and transitive
inversions, recursion and out-of-order release. The kernel's `Bkl` guard and
the kernel Worker's entry/exit already report to it. With one lock class it
checks only bookkeeping; it is there so the first split is checked from its
first commit. Its held-lock stack does not yet count recursion depth, which a
second lock class will need.

### Marking syscalls safe without the lock

Order, each step behind measurements:

1. `getpid`, `getppid`, `gettid`: the values are immutable for the life of
   the thread descriptor. Answer from the descriptor without taking the
   lock (the vDSO answer, inside the kernel).
2. `clock_gettime` for realtime/monotonic: the kernel adds only the image
   build's fixed epoch and any `clock_settime` offset; keep that offset in
   an atomic or seqlock and read it lock-free.
3. Read-only metadata (`stat` family, `access`, `readlink`) on the
   immutable image layer: RCU-like, because the image is immutable and the
   overlay changes under a writer lock. A seqlock around the overlay's
   generation lets readers retry instead of locking.
4. Per-descriptor I/O on regular files: a lock per open file description
   for the offset, plus the file's inode lock.
5. Pipes: a lock per pipe buffer; wakeups already go through `sleepq`.

### Splitting the lock

Split only where contention shows up in the parallel benchmarks, in
FreeBSD's SMPng order: give a subsystem its own lock, take the big lock
around everything that still assumes global exclusion, and keep narrowing.
Expected first candidates, from the inventory: the process table (reads
dominate: a reader-writer lock or per-process locks), the VFS (rootfs/tmpfs
trees and their caches), and pipes. Device singletons stay under the big
lock indefinitely; they are rare and host-bound.

## Memory-access model

- **Process memory from the kernel.** Through the existing `host_proc_*`
  imports. In the kernel Worker they remain JavaScript (they need every
  process's memory). In a process Worker they are the bridge module:
  multi-memory `memory.copy` between the kernel memory and this process's
  memory, bounds-checked against `memory.size`, refusing every other pid
  with `-EFAULT`. Out-of-range guest addresses return `-EFAULT` rather than
  trapping inside the kernel.
- **Engine support for multi-memory.** Compiled and ran in Chromium 159,
  Firefox 159, WebKit 27.2 and Node 24 in this work. Kandelo's minimum
  browsers need checking against each engine's first multi-memory release
  before this becomes the default; the fallback is a JavaScript bridge
  (about 10–20 ns more per call in V8, about 100 ns in SpiderMonkey).
- **Guest isolation.** A program receives exactly one kernel export
  (`kernel_direct_syscall`); it never imports the kernel memory and cannot
  name another export. The kernel instance's identity (pid, tid) is bound by
  trusted host code at attach time and validated by Rust. Arguments come
  from the guest's own channel and go through the same validators as the
  channel path.
- **wasm64 processes.** Need a 64-bit bridge (process memory index type
  i64). Deferred; wasm64 processes fall back.
- **Grouped processes.** Share one memory with Rust-owned capture and
  completion protocols. The prototype keeps them on the channel (their
  Workers receive the always-fallback import); direct support is planned, see
  [Grouped processes](#grouped-processes).

## Termination and trap policy

Today a process Worker can be terminated at any time because the kernel
lives elsewhere. With kernel code on process threads that is no longer true.

- **Cooperative termination only.** A Worker may be terminated by the host
  only while it holds no kernel lock: when it is in guest code, blocked in
  the channel wait, or asleep on its wake word (the lock is released there).
  `terminateTrackedWorker` (both hosts) waits, bounded at 2 s, until no
  thread of the Worker's process holds the lock before calling
  `terminate()`. A running direct syscall releases the lock within
  microseconds and a sleeping one already has, so the wait costs nothing in
  practice; if the bound passes, the Worker is terminated anyway and the
  dead-holder rule below fails the machine.
- **Robust lock.** Linux's robust futexes recover a dead owner's lock and
  report `EOWNERDEAD` so the *application* can repair its data. The kernel
  cannot repair a half-done update, so the policy is truthful failure:
  - `KernelLock` has a poisoned word. Once set, every acquisition, waiter and
    sleep-reacquire traps (`Futex::abort`) instead of waiting forever.
  - A holder word records which Worker generation holds the lock. When the
    kernel Worker releases a generation whose Worker is gone, it calls
    `kernel_direct_poison_if_holder` through a raw, lock-free export; if that
    generation held the lock, the lock is poisoned and the kernel instance
    fails with a message naming the process.
  - The kernel Worker never blocks its event loop on the lock for deferrable
    entries: it try-enters, and if a process Worker holds the lock the entry
    goes back to the FIFO until `Atomics.waitAsync` on the lock word (2 ms
    retry tick) sees a change. So it keeps processing Worker exits while the
    lock is held, which the dead-holder check needs. Immediate entries and
    result-bearing exports still block.
  A Worker that dies between taking the lock and recording itself as holder
  (a few instructions) is not detected.
- **Traps inside kernel code.** The kernel is built with
  `panic=immediate-abort`, so a Rust panic is a Wasm trap. A trap in a direct
  entry unwinds into the process Worker's JavaScript with the lock held. The
  process Worker's top-level failure path first calls
  `kernel_direct_poison_if_held`, which poisons the lock only if this
  thread's own id holds it (an unattached instance never mistakes the kernel
  Worker's id for its own), then reports a kernel fault. A trap while
  attaching poisons as the boot owner. The kernel Worker's next entry then
  traps inside its entry gate, which fails the generation.
  `benchmarks/in-thread-kernel/poison-check.mjs` checks these rules on the
  real Wasm kernel.
- **Asynchronous signals and cancellation.** Signals are still delivered at
  kernel exit in the calling thread (the signal record is written into the
  guest channel exactly as the host writes it). A default action that ends
  the process during a direct call (`SIGPIPE`, `SIGXFSZ`, or a default action
  applied at signal handoff) queues the pid for the kernel Worker and rings
  the doorbell; the kernel Worker runs the same termination it runs after
  such a channel call (`#handleProcessTerminatedWithinKernelEntry`), and libc
  parks the dead thread on its idle channel until the Worker is retired. The
  first version of the prototype re-sent the call on the channel instead;
  the host treated the dead task's binding failure as fatal and the whole
  kernel Worker failed, which the `sigpipe` test caught.

## Fork, exec and clone

- `fork`, `vfork`, `exec`, `clone` and `posix_spawn` remain host-intercepted
  channel calls; none is in the direct set. Programs call `kernel.kernel_fork`
  as a host import, and fork instrumentation unwinds and replays the
  program's Wasm stack. The kernel module is not instrumented, so kernel
  frames must never be on the stack during that unwind. They are not: a
  direct entry always returns to libc before the program can reach
  `kernel_fork`.
- A fork child's Worker gets its own direct instance, which creates its own
  descriptor on its first eligible syscall; the parent's instance is
  unaffected.
- A `vfork` child borrows the parent's memory; its bridge binds the child's
  pid to the borrowed memory, which is what the kernel expects.
- `exec` replaces the Worker; the old generation's descriptors are freed
  when that exact generation (pid and process Memory) is detached, after its
  Worker has been terminated. Freeing by pid alone could free the new
  image's descriptor.

## Browser and engine constraints

- **SharedArrayBuffer and cross-origin isolation** are already required.
- **Multi-memory**: see the memory-access model. WebKit 27.2 runs the bridge.
- **Blocking in Workers** is allowed everywhere; the main thread never blocks
  because it never runs kernel code.
- **JavaScriptCore garbage collection and blocked Workers**
  (`[RUNTIME-WORKAROUND: JSC-BLOCKED-WAIT-GC-STARVATION]`): libc bounds its
  channel wait so a JSC VM can finish a collection. A direct sleeper waits in
  kernel code with an unbounded `memory.atomic.wait32`. On JSC, direct sleeps
  must use the same bounded wait plus heap safepoint, or that workaround
  becomes ineffective. Not done in the prototype.
- **Worker clocks.** `performance.now()` has a per-Worker origin. Direct
  `clock_gettime` computes `timeOrigin + now()` minus the kernel Worker's
  `timeOrigin`, so direct and channel answers share one time base. Node uses
  `process.hrtime`, which is process-wide.
- **`crypto.getRandomValues`** refuses views of shared memory in some
  engines; the process Worker copies through a private buffer.
- **Worker memory budgets** (WebKit reservation accounting,
  `host/src/runtime-memory-profile.ts`): an instance adds no linear memory;
  each thread costs about 13 KiB inside the kernel memory (a 4 KiB stack,
  8 KiB of scratch, its TLS block and descriptor), plus the 1 MiB shared
  stack once. See [Kernel memory per thread](#kernel-memory-per-thread).

## Comparison arms

The brief asked for two controls.

- **(a) Adaptive spinning on both sides of the channel**, no kernel changes:
  libc spins on the status word before `wait32` (`KANDELO_CHANNEL_SPIN`), and
  the kernel Worker spins for the next request before arming `waitAsync`
  (`KANDELO_CHANNEL_SPIN_NS`). Results are in the measurement table. This
  removes at most the 12.3 µs of crossings and none of the 12.1 µs of
  JavaScript dispatch, and it burns a core per spinning Worker. FlexSC and
  io_uring's SQPOLL get their wins by dedicating a polling kernel core and by
  batching; Kandelo's requests are synchronous and unbatched, so the
  ceiling is the dispatch cost.
- **(b) A pool of K kernel Workers sharing kernel memory and serving
  channels.** Not built. It needs the same thread-safe kernel (the big lock
  in this branch provides that), plus K copies of the kernel Worker's
  JavaScript state machine, which today owns host handle tables, parked
  requests and process registrations as single-owner JavaScript objects.
  Its latency floor is one blocking handshake each way (5–20 µs measured
  above, or about 1 µs with spinning) plus the JavaScript dispatch the
  direct path eliminates. Its throughput under the big lock is bounded by
  the same lock as direct calls. It dominates the direct design in no
  dimension, so building it is not recommended.

## Prior art

| System | What it teaches here |
|---|---|
| Linux Big Kernel Lock (2.0–2.6.39) | One lock first, dropped automatically on sleep so blocking code is unchanged; then 15 years of pushdown into subsystems, RCU for read-mostly data, per-CPU data and seqlocks, and `lockdep` for order. This design copies the start of that path and should plan the end: the BKL's removal took far longer than its introduction. |
| FreeBSD SMPng (5.x) | Giant pushed down subsystem by subsystem; `MPSAFE` in `syscalls.master` marked syscalls that ran without Giant; `WITNESS` checked lock order. Kandelo's per-syscall eligibility is the same switch, applied to the transport (direct vs channel) first and to the lock second. |
| Solaris adaptive mutexes | Spin while the holder runs, sleep once it blocks. Kandelo's lock spins then sleeps; holders never sleep holding it. |
| DragonFly BSD serializing tokens | Locks released automatically when the holder blocks and reacquired on wakeup: the BKL's sleep behavior, made general. `KernelLock::sleep_on` is a token release/reacquire. |
| NetBSD rump kernels, Linux Kernel Library | Kernel code running on borrowed host threads behind a narrow host interface (`rumpuser`). The host-import classification above is Kandelo's `rumpuser`. |
| Emscripten WasmFS | A multithreaded filesystem in shared memory called directly from any thread, with only JavaScript-bound backends (OPFS) proxied to a dedicated thread. The closest shipping browser analogue: Kandelo's rootfs/tmpfs play WasmFS's in-memory backends, and its host-backed mounts and OPFS overlay play the proxied ones. |
| gVisor | A user-space kernel whose dominant cost was syscall interception; its systrap platform uses shared-memory stubs and spinning, and it checks lock order statically. Confirms that the transport, not the handler, is the cost, and that spinning helps only when cores are idle. |
| FlexSC (OSDI 2010), io_uring SQPOLL | Exception-less syscalls through shared rings served by polling kernel threads. Arm (a) is the closest Kandelo analogue; without batching its ceiling is the remaining dispatch cost. |
| Barrelfish multikernel | Per-core kernels with message passing: the opposite pole, closest to arm (b). Its benefit comes from not sharing kernel state; Kandelo's kernel state is shared by design (one process table, one VFS), so a multikernel would need a different kernel. |
| Browsix | Unix in the browser with the kernel in a Worker, i.e. today's Kandelo; its published per-syscall overheads are the same structural crossing cost. |
| vDSO | Process-side answers for `clock_gettime` and `getpid`. The lock-free stage-1 syscalls are a vDSO inside the kernel instance: the guest still calls the kernel, but nothing serializes. |

## Risks

| Risk | Mitigation |
|---|---|
| Kernel traps or Worker deaths with the lock held deadlock the machine | Cooperative termination; owner-id dead-owner detection fails the generation truthfully; kernel-trap detection in process Workers (stage 2 gate) |
| Silent races in the 59 serialization-reliant globals once the lock is split | Never split before the lock-order checker exists; split one subsystem at a time with loom models for its primitives and the stress suite |
| Host state that silently depended on seeing every syscall (stat leases, CPU accounting, shared-mapping epochs, crash-history ring, VFS change listeners) | Each is listed in "Host work a direct call skips"; the prototype disables stat leases with direct kernels; each must be moved into the kernel or proven unnecessary before its syscalls go direct |
| Lock contention at high process counts | Lock-free read syscalls first; measure the 18-process stat loop after each split |
| JSC GC starvation with unbounded kernel sleeps | Bounded wait plus heap safepoint in `WakeWord::wait` on JSC |
| Kernel memory pressure from per-thread stacks | Lock-held work runs on one shared 1 MiB stack (the kernel Worker's size); each thread keeps a 4 KiB stack (152 bytes used); descriptors are freed per Worker generation |
| Overflow of a thread's small stack | No guard page in Wasm. Only the lock, the sleep and the guest copies run on it; measure its high-water (`kernel_direct_stat(4)`) across the suites before shipping |
| Multi-memory missing in a supported browser | JavaScript bridge fallback, selected by capability |
| ABI | The libc import is new program surface. Shipping it means registering a `kandelo.direct.v1` program extension (or a documented `kernel.*` import) in `crates/program-abi`, regenerating `abi/snapshot.json`, and an `ABI_VERSION` bump if the snapshot classifies it as incompatible. New kernel exports and the `kernel_direct_set_host_interest` contract bump `HOST_ADAPTER_VERSION` |

### Host work a direct call skips

The channel path does more than call the kernel. For the prototype subset,
each item is either reproduced, excluded by eligibility, or recorded as a
gap:

| Host step on the channel path | Direct path |
|---|---|
| Stat-lease fence on every kernel entry | Leases are not published when the kernel has direct entry |
| Task binding (`kernel_set_current_tid`) | Done inside the direct entry under the lock |
| `currentHandlePid` for host imports | Not needed: eligible syscalls reach no such import |
| Request-flag capture and validation | Kernel checks the flags; unknown or deferring flags fall back |
| CPU-time accounting spans | Gap: direct syscall time is counted as user time |
| Stopped/terminal lifecycle gates | Eligibility requires `Running`; a stop during a sleep hands the call back |
| Signal-death check and termination | `DIRECT_EXITED`: pid queued, doorbell, kernel Worker runs its termination path, libc parks |
| Caught-signal handoff into `CH_SIG` | Same record, written by the kernel into the guest channel |
| Wake-event drain after each completion | Doorbell when the kernel Worker holds parked requests |
| Retry snapshot and token lifecycle | Same tokens, taken and released by the direct entry |
| Persistent-journal compaction backpressure | Gap: a compaction `EAGAIN` from a direct write is not handled; persistence hosts must keep writes on the channel until it is |
| Shared-mapping boundaries and descriptor fence | Excluded by eligibility |
| Memory-epoch bumps for quiescence proofs | A direct caller is never quiescent (`host_proc_quiescent_epoch` answers -1) |
| PTY output drain, TCP send flush | Excluded: PTYs and sockets are not eligible descriptors |
| VFS change notifications | Gap: a direct write does not trigger the kernel Worker's `kernel_fs_changes_pending` check |
| Crash-history ring (`lastSyscalls`) | Gap: direct syscalls are absent from crash reports |

## Staged migration plan

Each stage keeps the channel as the fallback for everything it does not
cover, and keeps the full conformance suites passing on the channel backend.

**Stage 0 — this branch.** Feature-gated kernel, compile-time libc flag,
prototype subset, measurements. Not for merge as is.

**Stage 1 — ship the mechanism off by default.**
- Keep the experiment out of package cache keys until it ships: every SDK
  package's key hashes the workspace `Cargo.toml`, `Cargo.lock` and
  `libc/glue`, so adding a crate or editing the glue (even default-off code)
  re-keys and rebuilds every package. The prototype keeps its lock module in
  runtime-core, its loom checks in a standalone crate, and its glue changes
  in a patch for this reason. Shipping changes the glue for real, which is a
  one-time rebuild of every package to state in the PR.
- Register the program extension and the kernel exports in the ABI
  (`crates/program-abi`, `HOST_ADAPTER_KERNEL_EXPORTS`), regenerate the
  snapshot, bump versions as classified.
- Build libc with the direct import always; hosts without a direct kernel
  answer "fall back". Rebuild packages once.
- Kernel-trap detection in process Workers; dead-owner detection; the bounded
  JSC wait in `WakeWord::wait`; precise host-interest counting.
- Lock-order checker skeleton (done in the prototype: `kernel_sync::lock_order`).
- Gate: all suites pass with direct disabled and with direct enabled for the
  prototype subset, on Node and in all three browsers.

**Stage 2 — default on for the safe subset.**
- Move stat leases, CPU accounting and VFS change checks into the kernel so
  direct syscalls stop being gaps.
- Thread Workers get direct instances.
- Widen eligibility: the rest of the stat and path family, `lseek`, `pread`,
  `pwrite`, `readv`/`writev`, `dup*`, `fcntl` (non-lock), `getcwd`, `umask`,
  `access`, `readlink`, `getdents`, `pipe`, `poll`/`select` on kernel
  descriptors with kernel sleeps.
- Make "never terminate a Worker inside kernel code" an enforced invariant.
- Gate: application benchmarks (configure, Ruby startup, file-heavy
  installs) on Node and browser, before/after, per the performance contract.

**Stage 3 — lock-free reads and the first split.**
- `getpid`, `getppid`, `gettid`, `clock_gettime` without the lock.
- Seqlock/RCU-style read side for image-layer metadata.
- First lock split chosen from the 18-process contention benchmark,
  with lockdep-style checking on in debug builds.

**Stage 4 — host-service thread for host-bound imports.**
- Synchronous Atomics RPC from a direct entry to the kernel Worker for host
  file handles (Node host mounts) and the OPFS overlay; fire-and-forget for
  `host_kernel_wake`, timers and kicks; explicit pids for the
  `currentHandlePid` imports.
- Then sockets, timers and blocking waits (`poll`, `epoll`, `accept`) with
  kernel sleeps.

**Stage 5 — channel as compatibility only.**
- Direct becomes the default transport for every syscall except the
  host-intercepted lifecycle calls (`fork`, `exec`, `clone`, `spawn`), which
  stay on the channel because they create Workers.
- The channel remains for hosts without multi-memory.

### Workstreams alongside the stages

#### Grouped processes

Goal: grouped processes (shared-memory groups) get direct syscalls with the
same eligibility rules as ordinary processes, on Node and in every browser
where grouping is supported.

What it needs:
- **Address translation in the direct entry.** A grouped process's guest
  addresses are virtual; the kernel already translates them through the
  group's Rust-owned page tables and reaches the group's physical Memory
  through bounded `host_group_memory_*` operations on a kernel-issued backing
  descriptor. In a process Worker those operations are served against the
  group Memory the Worker already holds, by a bridge like `bridge32.wat` (or
  the same bridge with a backing-descriptor check), so the kernel's
  translation code is reused unchanged.
- **The grouped request and completion protocol.** Grouped syscalls are
  captured and completed through Rust-owned protocols, not the plain channel
  copy. The direct entry has to run that capture and completion in the
  calling thread, including frozen retries and output plans that check write
  authority before publishing.
- **Group lifecycle without cross-Worker calls.** `host_group_memory_create`
  and `drop` cannot reach other Workers synchronously; group memories are
  created in the kernel Worker before members attach, as the import
  inventory already proposes.
- **Eligibility.** The same kernel-owned-target rule, plus the group's own
  conditions: no mapping transaction, barrier or retirement in progress for
  the task, and the group's storage quiescence rules unchanged.

Gate: the shared-memory group suites and the grouped round-trip harness pass
with direct on and off, on Node, Chromium and Firefox (WebKit grouping is
experimental); grouped `getpid`/`pread` latency measured before and after; no
change to group budgets or page custody.

#### Entry-gate allocation

Goal: cut the kernel Worker's per-syscall allocation without weakening what
the gate guarantees, and without slowing the syscall path.

Invariants to keep:
- An export facade obtained during one ingress fails once that ingress ends.
  Leaking it into a later ingress must not grant authority there.
- No re-entrant export calls, and the same serialized host-operation and
  effect-registration rules.
- Guest-visible behavior unchanged; the facade still exposes no Memory or
  other mutable Wasm object.

Measured baseline: 23.7 KB allocated per channel `getpid` (V8 sampling heap
profile of `sysbench getpid`, which makes 5.1 calls per requested iteration:
a warm-up plus five rounds; GC traces agree within 5%). Each syscall is one
void ingress, which looks up six exports through a fresh scoped facade.
Every lookup misses the facade's cache, which lives for one ingress, so a
cache-hit fix saves nothing. Code relies on each ingress returning the same
wrapper per export (the scratch allocator compares them), so the cache stays.

Results so far (exploration worktree, each step cumulative; host files only):

| Step | Bytes per syscall |
|---|---:|
| Baseline | 23,700 |
| Wrapper calls pass argument arrays to the gate directly (no operation closure or `Reflect.apply` list per call); facade cache as two small arrays | 22,000 |
| One frozen private-field object per ingress is its token and scope, replacing a token, a scope, a WeakMap record and two closures | 20,000 |
| Export presence answered from the raw namespace (two of the six lookups only checked presence) | 19,300 |
| Argument checks as methods instead of per-syscall closures | 18,200 |

All entry-gate, scratch-region, pointer-width and scratch-boundary tests pass
(192 + 513). Two tests were added: lookalike and prototype-built scopes are
rejected, and one ingress's scope, facade and registrar fail inside the next
ingress. The second is the only test that fails when the active-scope check
is removed; the older stale-scope tests run outside any ingress, where a
second check also rejects them.

Remaining options:
- Fold the four per-syscall bookkeeping calls (`kernel_set_current_tid`
  before; `kernel_signal_dequeue_has_work`, `kernel_settle_wakeup_events`,
  `kernel_get_process_exit_signal` after) into the channel entry and one
  after-syscall export returning flags. About 1.9 KB and three Wasm crossings
  per syscall; it moves host sequencing into Rust, as the host-runtime
  contract prefers, and needs a `HOST_ADAPTER_VERSION` bump on both hosts.
- Channel re-arming allocates a Set, a Map entry, a label string and four
  closures per syscall. Reworking it touches channel retirement.
- Scratch-lease views (`withLease`, `checkedMemoryRange`, `dataView`), about
  1.3 KB.

Not yet measured: the benchmark suites on Node and browser before and after,
which the performance contract requires before any speed claim. The known-bad
changes in `docs/agent-guidance/performance.md` stay off the table.

## Validation in this branch

Commands and results for the claims in this document. Everything ran on one
Apple M3 Max (14 CPUs, 36 GiB) under macOS 27.2, shared with other agents'
builds; each table states its load.

| Check | Command | Result |
|---|---|---|
| Build everything the experiments use | `scripts/dev-shell.sh bash benchmarks/in-thread-kernel/build.sh` | OK |
| Lock and wake-word unit tests | `cargo test --target aarch64-apple-darwin` in `benchmarks/in-thread-kernel/sync-check` | 7 passed |
| loom model checks | `RUSTFLAGS="--cfg loom" cargo test --target aarch64-apple-darwin --test loom --release` in `benchmarks/in-thread-kernel/sync-check` | 4 models pass (preemption bound 3 for the two sleep models); one model initially failed and exposed a test that broke the arm-then-check rule |
| runtime-core with the feature on | `cargo test -p runtime-core --features direct-entry --target aarch64-apple-darwin --lib` | 4,288 passed, 0 failed |
| Kernel crate unit tests | `cargo test -p kandelo --target aarch64-apple-darwin --lib` | 19 passed |
| Kernel builds with lock-order checking | `cargo check -p kandelo --features lock-order -Z build-std=core,alloc --target wasm32-unknown-unknown --release` | OK |
| ABI | `bash scripts/check-abi-version.sh` | "program digest unchanged; existing programs stay valid" |
| Host tests touching the changed paths (stock kernel) | `cd host && npx vitest run` on 13 files: entry gate, channel completion/listeners/validation, import failures, stat lease, import contracts, copy-back, pthread channel reuse | 121 passed |
| Signal semantics, both paths | `run.ts … sigpipe 5`, `sigint-read 3`, `sigrestart-read 3` | pass on channel and direct; `SIGPIPE` deaths confirmed to take the direct exit hand-off |
| Stress, direct | 8 concurrent pipe ping-pong pairs (16 processes), 18 concurrent file creators, 18 concurrent `open`/`read`/`close` loops, 6 concurrent `SA_RESTART` interruptions | all completed and exited 0 |
| Grouped backend unchanged | round-trip harness, three engines plus Node | passes; timings equal to the stock kernel |
| Conformance, fallback (channel) backend, v3 | `scripts/ci-run-test-suite.sh libc`, `posix`, `sortix` with the baseline variant | libc-test 306 passed, 0 failed, 17 expected failures; Open POSIX 252 passed, 0 failed, 5 expected failures, 3 skipped; Sortix 5,059 passed, 1 failed, 3 timeouts |
| Conformance, direct backend, v3 | the same suites with the direct variant (programs rebuilt with the direct glue) | libc-test 306/0/17 (`pthread_cond-smasher` passed on retry); Open POSIX 252/0/5/3; Sortix 5,058 passed, 1 failed, 4 timeouts |
| Conformance, both backends, v1 | the same suites | libc-test and Open POSIX as above on both; Sortix 5,060/1/2 timeouts (channel), 5,062/1/0 (direct) |
| Descriptor release per process generation | `npx vitest run test/process-generation-observation.test.ts test/node-worker-adapter.test.ts`; live descriptor count after `configure` | 48 passed and the adapter tests pass; 2 live descriptors remain after `configure` (689 before the release hook) |
| Merge with PR 1967 (kernel-owned memory groups) | trial merge, type-check, kernel build with `direct-entry`, `cargo test -p runtime-core --features direct-entry` | two text conflicts; 4,326 passed, 1 failed (`procfs_listed_entries_have_distinct_inodes_matching_stat`, which also fails on PR 1967's head alone) |

Not run, and therefore not claimed:

- The full host Vitest suite on either backend.
- Sortix's single failure (`stat-unreported-fields`) is pre-existing and fails
  on both backends. Its timeouts rotate among `select`, `poll`, `system`,
  `popen` and `pclose` under machine load 19–60 on both backends, and each
  passes when run alone (3 of 3). They are load sensitivity, not a direct-path
  regression, but the suites were not rerun on an idle machine.
- The application benchmarks the performance contract requires
  (`benchmarks/run.ts`, Node and browser), interleaved `workload-ab` runs,
  and Ruby startup. The `configure` and shell-loop workloads were measured on
  Node only; see "Whole workloads".
- Control arm (b), a pool of kernel Workers. See "Comparison arms".
- Browser memory tests (`./run.sh test browser-memory`).

### Benchmark targets for stage 2

| Benchmark | Target with direct syscalls |
|---|---|
| `getpid`, `getppid` | under 0.5 µs in every engine (met) |
| `clock_gettime` realtime/monotonic | under 0.5 µs (980 ns today; needs the vDSO-style read) |
| `stat` on a kernel-owned path | under 2 µs (2.2 µs today) |
| `open` + `read` + `close` | under 4 µs (3.5 µs today) |
| Pipe ping-pong round trip | under 10 µs on an idle machine (35 µs today; needs wake spinning) |
| Process start (`fork` + `exec`) | unchanged by this work; tracked separately |
| Creating 1,000 files | under 10 µs per file once `unlink`/`mkdir` are direct |
| 18 processes in `stat` loops | at least 5× channel throughput (7.5× today) |
| autoconf `configure` (small project), Ruby startup | wall time on Node and in Chromium, before and after, per the performance contract |
