# Asynchronous POSIX signals at Wasm safepoints

Implementation approved after the grouped checkpoint measurements. In the
opt-in SDK fixture, the fork instrumenter inserts polls at designated Wasm
functions and loop headers. Rust admits the image before guest entry and
publishes an exact task work hint. Each covered ordinary hot loop has
one atomic load and one branch, with the handler call
and its replay landing outside the loop. The grouped translator binds the
signal word at initialization and retains a separate memory-barrier poll.

Node, Chrome, Firefox and WebKit passed the fixture in ordinary wasm32,
ordinary wasm64 and grouped wasm32. Its busy-loop cases cover `alarm()` and
periodic `ITIMER_REAL`, default `SIGALRM`, alternate-stack handlers, handler
return through `fork`, `siglongjmp`, caught and default PTY Ctrl-C,
`SA_RESETHAND` for `SIGTERM`, and a directed signal that stays pending while
its target pthread masks it. The job-control case delays a sibling's first
eligible poll and checks that a parent sees no waitable stop until the sibling
reaches the boundary. General SDK activation, protected regions, side-module
polls, a combined grouped word, grouped memory64 and the program ABI
transition are still open.

The normal kernel and root filesystem builds passed. The canonical Node
and Chromium runners each passed 41 selected Open POSIX signal cases.
The same cases pass on all four hosts with a test-owned image and the
job-control candidate kernel.

The maintainer approved an independent merge gate for asynchronous delivery,
job control, `alarm()` and `ITIMER_REAL`. CPU-time timers require actual CPU
accounting. Stock PHP timeout validation remains the gate for removing its
runtime interrupt hook.
[Capture and sink prototype](../measurements/2026-12-06-signal-safepoint-fork-prototype.md) ·
[Split-poll prototype](../measurements/2026-12-06-signal-safepoint-cold-poll.md) ·
[SDK fixture](../../host/test/fixtures/signal-checkpoint.c)

## Current delivery path

Rust already owns task-directed pending queues, per-thread masks and alternate
stacks, process-directed pending signals, and process-wide dispositions. PTY
line discipline, `kill`, `pthread_kill` and timer expiry feed those queues.
The syscall completion path selects the signal and prepares a `CH_SIG` record.
Libc calls the handler in Wasm, switches shadow stacks when requested, and
restores the handler context on return or a nonlocal jump. A worker spinning
in Wasm never reaches this path. Libc's existing
`__wasm_posix_signal_checkpoint` submits `GETPID` at selected boundaries after
host-owned imports. It provides a guest-side delivery path at those boundaries.
[Signal architecture](../architecture.md#signal-subsystem) ·
[Libc channel and trampoline](../../libc/glue/channel_syscall.c)

Grouped `vm_checkpoint` runs at each source function entry and loop header in
the grouped translator's input. It checks the group image and replica run
words, acknowledges the exact mapping pause epoch, then waits for release.
Related wait helpers can acknowledge with a physical wait target pinned.
The acknowledgement permits mapping work under the existing barrier rules.
Physical storage retirement still requires an exact execution stop. POSIX
job-control state, signal masks and handler frames belong to a different
owner in Rust. The current checkpoint can share a poll site with signal
delivery if it finishes the mapping barrier before any guest handler runs.
[Grouped helper](../../crates/shared-memory-instrument/helpers/helpers.c) ·
[Grouped channel publication](../shared-memory-groups.md#grouped-channel-publication)

`ITIMER_REAL` has a Rust-owned monotonic deadline and phase. The shared
Node/browser host schedules wakeups for it and for the supported
`timer_create` clocks. `setitimer` currently accepts valid `ITIMER_VIRTUAL`
and `ITIMER_PROF` values without scheduling them. The PHP hook uses a
dedicated host timer to write Zend flags in ordinary shared memory and
has no grouped worker binding. [Interval timer implementation](../../crates/runtime-core/src/syscalls.rs) ·
[Cooperative runtime interrupts](../architecture.md#cooperative-process-runtime-interrupts)

## Poll and delivery protocol

1. Give each live execution a kernel-owned, aligned 32-bit work word in its
   reserved channel control area. Bind the address to the exact task and
   program image before user code starts. The emitted fast path loads the
   word atomically and branches around the slow path when it is zero. The
   ordinary address uses the existing pointer-width-specific `__channel_base`
   arrangement. In grouped builds, bind the physical alias of the validated
   private control word once, pin the mapping until execution retires, and
   use that alias for the emitted atomic load. The physical alias is an
   engine binding. The kernel publishes through the real task receipt and
   virtual channel address using the grouped translated copy-out path in
   `memory_group/storage/completion.rs`. TypeScript transports the exact
   binding and memory operations. It never computes a pending-signal offset
   in the backing or assigns signal work to a worker.
2. Rust maintains the word as a hint for work on that task. Pending queues,
   signal masks, lifecycle state and grouped barrier epochs remain
   authoritative. Refresh affected tasks when deliverability changes through
   signal ingress, mask or disposition changes, consumption, or task/image
   transitions. Route directed work to the exact TID. Re-evaluate eligible
   recipients of process-directed work when masks or task membership change.
   Use the same Rust selection rules for safepoints and blocked calls, with
   one dequeue for each delivered instance. A task with only blocked signals
   can stay on the zero path. Preserve `sigwait` and wait-mask semantics at
   syscall boundaries. Use Rust-owned dirty task updates at these transitions,
   with no process-table scan on unrelated completions.
3. On the slow arm, a local Wasm trampoline submits an internal safepoint
   request on the current guest-owned channel. It enters Rust's existing
   signal selection and default-action path without dispatching a POSIX
   syscall. Rust may return normally, prepare one caught `CH_SIG`, hold the
   execution stopped, or retire it. A request uses the existing exact-channel
   publication and wait machinery. Grouped requests enter the Rust
   `ProcessTable` completion owner and use its translated copy-out, ordered
   notification, and failure containment. Persist the chosen delivery and
   handler state before any foreign copy so a failed copy cannot consume a
   second pending instance. Release the request and all transport resources
   before calling the handler. Recovery and fork replay stay inside Wasm once
   the transport import has returned.
4. Serialize work-word publication and clearing with the Rust state change or
   the exact request that observes it. The guest only reads the work word.
   An atomic release store publishes work and an acquire load observes it.
   Request completion publishes the full signal record before the worker can
   read it. A racing arrival after a clear republishes work, and a stale hint
   causes a harmless recheck. Detach writes on task retirement, zero new
   pthread slots and copied child mailboxes before entry, and initialize new
   exec/vfork bindings from their own live state. A child may inherit a
   handler frame and its mask and stack state, while its pending queues start
   empty. Fence deferred timer callbacks and publications against the task,
   image and applicable timer identity.

### Grouped barriers and job control

For source polls, fold grouped mapping pause and retirement indications into
the same work word so the zero path retains one load and one branch. The
existing epoch and run words remain the slow path's authority and continue to
serve the grouped native wait and bulk helpers. Publish the source-poll reason
before relying on a pause acknowledgement or revoking execution, retain that
reason until the epoch ends, and preserve the wait predicate and notification
ordering. The grouped slow arm checks retirement and runs `vm_checkpoint`
before it touches the channel or calls a signal handler. Enter it only where
no translated address temporary or queue lock survives. Clear signal and
barrier reasons independently in the Rust writer. Verify the ordering with
concurrent pause, resume, cancellation and foreign-copy failure tests.

Bind the combined word at grouped channel admission using the replica's
exact receipt and virtual channel address. The storage owner can update the
barrier bit through the same translated word used for signal publication.
Keep the control page pinned for the lifetime of the Wasm binding and
keep the replica idle check for code without a verified signal poll. A
grouped translator may remove a duplicate loop check only when it proves
the replacement branches to a slow arm that runs the barrier before any
source instruction can execute. Matching a guest load at the expected
offset alone grants no such proof.
[Grouped mapping and lifecycle owner](../../crates/runtime-core/src/memory_group/storage/lifecycle.rs)

Default `SIGSTOP`, `SIGTSTP`, `SIGTTIN` and `SIGTTOU` establish a Rust-owned
process stop. Mark all live tasks for a stop check and hold publication for
tasks already at a kernel boundary. A task counts as stopped once it has
parked for that stop or an existing gate prevents its return to guest code.
Publish the waitable stopped status when every task is held, with no worker
replacement. `SIGCONT` clears the hold at generation time even if masked,
ignored or caught, and resumes the saved Wasm activations after the Rust
resume checks. Count an acknowledgement only after checking the current
stop and the exact task gate in the same kernel entry. Preserve cancellation
of opposite pending signals, wait status replacement and `SIGKILL` while
stopped. An accepted job-control park carries no authority to reclaim
grouped physical storage.

The stop gate must close before the parent receives a stopped status. For
ordinary tasks, a pending channel request under the closed gate is evidence
that the next guest instruction cannot run. For grouped tasks, use the
Rust-owned captured request and completion state. A task that has not entered
a request must reach a poll or be held by a separate kernel-owned wait or
start gate. Revalidate each acknowledgement against the task and image, and
keep group mapping pause acknowledgements under their existing owner.

## Instrumentation and libc

- Plan polls in `fork-instrument`'s typed source IR after link-time
  optimization and before call-closure, sink, liveness and continuation-site
  analysis. Cover interruptible source function entries and loop headers so
  recursion and taken backedges recheck. Check loop-parameter stacks, catches,
  tail-call paths and reference carryovers. Keep dispatch and frame spills in
  the taken slow arm. Use a typed branch out of the hot loop to carry live
  operands to the handler call and put replay dispatch outside that loop.
  The idle poll contains an address operand, a single atomic load and a
  conditional branch. It adds no call, spill, signal-mask check, timer
  decrement or host clock read. For a statically known leaf, the prototype
  also moved its entry poll just ahead of the call, preserving poll order
  and the live call operand. If a retained poll already covers the exact
  call through bounded straight-line code, elide the entry poll at that
  call site. Keep the checked entry for callers without that proof. The
  prototype invalidates the proof at branches and joins, calls, memory
  accesses and unmodelled instructions. Keep coverage for recursion,
  indirect targets and leaves with other capture sites. Use only retained
  polls as proof anchors so repeated elision cannot extend an unchecked
  span. Publish latency and performance results before choosing production
  limits for the span.

  The grouped SDK translator now applies this proof to its existing memory
  barrier checkpoints. The translator keeps a checked original function and
  appends one private, unchecked body per leaf used from a covered call
  site. Its 16-unit budget applies to grouped stop and pause only. The
  eventual signal poll still needs a fork capture and replay landing.
  [Grouped checkpoint behavior](../shared-memory-groups.md#authority-and-admission)
- Treat the synthetic call to the guest trampoline as a potentially
  fork-reaching call. A handler can call `fork` from a loop in a function
  with no original fork edge. The planner must save the caller and all live
  activations above it, including across prepared side modules. Use existing
  continuation records and preserve each site's resume landing. Replay
  resumes inside the handler after `fork`, then returns once to the
  interrupted Wasm instruction stream. It must skip a fresh poll and dequeue
  at the replayed site. Recompute sink proofs with the synthetic edges and
  treat an unresolved handler target conservatively. Expect a wider capture
  closure and measure its cost separately from the branch itself.
- Add a retained libc slow entry that returns from transport before running
  the current guest trampoline. Reuse the `CH_SIG` wire record, siginfo,
  shadow-stack switch and handler return and jump cleanup, including nested
  delivery and saved-mask restoration. Suppress asynchronous signal entry in
  uncertified setup, channel publication/consumption, stack-window and
  signal-frame transitions, and during continuation unwind or rewind.
  Publish no handler while the same channel is in flight. Define narrow
  protected regions with explicit exits and honor existing grouped safety
  checks while delivery is deferred. Handlers themselves remain pollable.
  A safepoint has no interrupted syscall to restart. Preserve the existing
  `SA_RESTART` decisions for the syscall path and preserve `errno` across
  the poll machinery, with ordinary handler behavior for `errno`.

  If a protected runtime path calls instrumented application code, that code
  must inherit the protection. A slow arm that defers delivery must resume
  at the source body. Returning to the same poll with an armed hint would
  trap the guest in the check. Test a signal arriving inside a protected
  callback, including eventual delivery when the outermost protection ends.
- The grouped pass lowers the planned poll to the grouped binding and
  preserves the source continuation landing. Replace its duplicate
  source-entry and loop polling at corresponding sites, while retaining any
  group-only check in generated code or a protected region required for
  barrier progress. Audit start functions, deferred constructors, TLS
  initialization, the staged loader, pthread bootstrap and fork replay so
  every poll has a valid binding before use. Keep the existing group wait,
  bulk, growth and retirement helpers under their current owners. Supply the
  slow entry through the process libc for side modules even when they have
  their own instance globals. Treat artifact metadata exports read by the
  loader as constant bodies.
- Require the poll contract for native Kandelo executables through the
  normal SDK/package finalization path, including programs that formerly
  bypassed fork instrumentation and guest-built or loaded side modules.
  Validate the version and required bindings in the artifact guard, resolver,
  runtime and grouped translator. Cover custom entry producers such as the
  Go SDK and test their runtime-specific signal and continuation entry
  contracts. Reject incomplete artifacts at build or admission time.
  [Fork call graph and replay](../fork-instrumentation.md#call-graph-discovery) ·
  [Native producer](../../crates/fork-instrument/src/native/instrument.rs)

### Pointer widths

Use an i32 work word with either guest address width. Ordinary wasm64 keeps
i64 addresses through bindings, marshalling and alternate-stack handling.
Grouped admission currently rejects guest pointer width 8 and the translator
accepts only a shared wasm32 source memory. The requested matrix therefore
includes a grouped Memory64 prerequisite. Prototype a versioned grouped ABI
that retains its wasm32 physical backing and current virtual extent ceiling
while accepting i64 guest addresses. Check the full effective address and
range before narrowing to a translated physical word. Preserve i64 guest
`memory.size` and `memory.grow` signatures, pointer-width ABI records, fork
and loader continuations, and reject overflow without wraparound. Record and
validate the guest address width independently of the backing Memory type.
Cover this prerequisite explicitly in review and validation.
[Grouped translator](../../crates/shared-memory-instrument/src/lib.rs) ·
[Grouped exec admission](../../crates/runtime-core/src/grouped_exec.rs)

## Timer clocks

Keep timer state and expiration decisions in Rust. Use monotonic deadlines
and the existing kernel worker wake transport for `alarm`, `ITIMER_REAL` and
wall-clock POSIX timers. The real interval timer now uses the kernel deadline
for subsecond and periodic schedules, preserves interval phase after late
wakeups and shares its slot with `alarm`. Keep POSIX timer metadata, overrun counts
and exact `SIGEV_THREAD_ID` routing in the existing timer owner. For all
interval timers, validate values, support disarm and readback, coalesce
standard signals, preserve timers across exec and start a fork child with
disarmed interval timers.
[Interval timer semantics](https://man7.org/linux/man-pages/man2/setitimer.2.html) ·
[Current timer boundary](../architecture.md#signal-subsystem)

`ITIMER_VIRTUAL` consumes the sum of the process's task user CPU time and
generates `SIGVTALRM`. `ITIMER_PROF` also includes CPU time spent in Kandelo's
kernel on that process's behalf and generates `SIGPROF`. Choose one Rust
accounting owner that tags user, kernel and parked phases, aggregates exact
task samples, and advances only the timers whose clock actually progressed.
Sample only while a CPU timer is armed, at transitions and via periodic work
on the existing safepoint slow path. A timer without a syscall still has to
make progress, and a parked task contributes no execution time. Compatible
timing sources can also serve process/thread CPU clocks if those are exposed
with the same semantics.

The CPU-time timer merge gate requires time actually scheduled on a CPU,
with the usual timer granularity. Node exposes per-worker CPU
samples on versions with `worker.cpuUsage()`. The browser adapter has an
elapsed monotonic clock and currently has no comparable per-worker CPU
counter. Timing an interval in which a worker can execute charges OS
descheduling and may include runtime activity such as GC. Counting Wasm
operations defines a different clock and adds work to the fast path. An
estimate may be studied separately for an explicitly approximate execution
budget. Compare it with native CPU counters under oversubscription,
backgrounding, sleeping, stop/continue and parallel pthreads. Verify the
CPU-time semantics independently of signal delivery in a busy loop.
[Node worker CPU API](https://nodejs.org/api/worker_threads.html#workercpuusage) ·
[Browser monotonic clock](https://www.w3.org/TR/hr-time-3/#dom-performance-now)

## Rollout and evidence

1. **Review.** Approve the grouped Memory64 prerequisite and program baseline
   migration. The CPU-time contract is a separate merge gate. The frozen ABI-56 program
   digest is an enforced supported baseline. A new `ABI_VERSION` and snapshot
   alone leave the normal build gate failing. Require an explicit baseline
   decision for mandatory polls and PHP import removal. Preserve ABI-56
   fixture bytes and manifests as historical evidence. Establish any new
   baseline from clean normal SDK builds through the documented bootstrap.
   [Persistent executable compatibility](../persistent-program-compatibility.md)
2. **Measure before implementation.** Prototype the exact zero path in
   paired Wasm modules on real workers. Compare no poll, atomic load and
   branch, the current grouped checkpoint and the grouped bound-word poll.
   Include a prototype safepoint with the planned fork post-call shape and a
   forced slow-path run. Use tight register loops, memory-heavy loops and
   call-heavy code on Node, Chromium, Firefox and WebKit. Check emitted Wasm
   for fast-path calls, dispatch checks and spills. Record per-iteration
   cost, code size, warm/cold runs and slow-path latency separately. Freeze the
   `develop` baseline with its own SDK, kernel, programs and images before
   changing runtime code. Run all suites on Node and the standard browser
   harness baseline through the dev shell.
3. **Implement and rebuild after review.** Land the Rust delivery path,
   transport and worker bootstrap on both hosts, then enable SDK polls and
   timers through the approved contract. Bump `ABI_VERSION`, regenerate
   `abi/snapshot.json` and generated bindings, and bump the host adapter and
   group layout versions where their wire contracts change. Rebuild the
   resolver bundle, both SDK/sysroots, kernel, host, programs, package graph
   and canonical VFS products. Run `bash scripts/check-abi-version.sh update`
   and the ABI check, then `scripts/build-resolve-binary-bundle.sh` and
   `scripts/test-resolve-binary-bundle.sh` through `scripts/dev-shell.sh`.
   Use `./run.sh setup --all` and `scripts/build-programs.sh` through the same
   shell. Require matching artifact identities at launch and retain exact
   baseline hashes. Treat the pre-removal runtime as an unpublished validation
   stage. A separately released removal would require its own program ABI
   bump.
   [ABI workflow](../agent-guidance/abi.md) ·
   [Build workflow](../agent-guidance/build-docs-and-prs.md)
4. **Validate the asynchronous delivery merge.** Use the real SDK and host worker
   entry points. Run every case in the table below on Node and Playwright
   Chromium, Firefox and WebKit, for ordinary and grouped wasm32 and wasm64.
   Use shared readiness gates and binary inspection to prove the interrupted
   interval makes no syscalls. Compare Open POSIX signal results with the
   baseline using `./run.sh test posix` and
   `scripts/run-browser-posix-tests.sh`. Also run fork/loader, pthread,
   grouped SDK and `./run.sh test browser-memory` gates. Confirm grouped
   failures through existing Rust protocol tests with injected copy and
   retirement faults. Include real interval timers and job control in this
   gate. Reserve CPU-clock cases for the CPU accounting change.
5. **Remove the PHP hook after stock PHP timeout validation.** Rebuild PHP CLI and FPM with the stock timeout
   sources and remove the configure override that enabled the patch-backed
   timer mode. PHP 8.5.13's upstream `HAVE_SETITIMER` branch uses
   `ITIMER_PROF` on this target. Its separately configured Zend timer branch
   uses a wall-clock `timer_create` with `SIGEV_THREAD_ID`; exercise the
   latter via the POSIX fixture even when the production build selects
   `setitimer`. Verify configuration and imports, and run a CPU-bound
   `php -n -d max_execution_time=1` script on the four hosts in ordinary and
   grouped wasm32. Assert a Zend timeout diagnostic and nonzero exit before
   the external watchdog. Keep existing hard-timeout regression coverage.
   Delete the PHP timeout patch, the import declaration and bindings, the
   timer module and worker messages, and obsolete docs and artifact guard
   fixtures. Update `docs/posix-status.md`, architecture, fork instrumentation
   and grouped docs to the tested limits. Regenerate the final ABI artifacts
   after removal and test the rebuilt package binaries.
   [Upstream setitimer path](https://github.com/php/php-src/blob/php-8.5.13/Zend/zend_execute_API.c#L1525-L1568) ·
   [Upstream POSIX timer path](https://github.com/php/php-src/blob/php-8.5.13/Zend/zend_max_execution_timer.c#L40-L78)
6. **Report the final comparison.** Run every suite with
   `npx tsx benchmarks/run.ts --rounds=3` and
   `npx tsx benchmarks/run.ts --host=browser --rounds=3` on each side. The
   standard browser benchmark harness uses Chromium. Compare using
   `benchmarks/compare.ts`, with equivalent ABI-matched inputs, alternating
   run order and no missing suites. Report per-suite deltas, engine versions,
   artifact hashes, variance, fork-copy mode, Wasm bytes, and process-worker
   stack headroom. Include the four-engine focused poll results and grouped
   versus ordinary results separately. If the continuation closure adds work
   to the zero path or causes stack exhaustion on a previously supported
   workload, revise the transform before accepting the result.
   [Performance guidance](../agent-guidance/performance.md)

| Case | Required observation |
| --- | --- |
| `alarm()` and `ITIMER_REAL` | `SIGALRM` interrupts an inspected busy loop. Subsecond, periodic, replacement and disarm tests exercise the real deadline and readback. |
| PTY Ctrl-C and `SIGTERM` | ETX reaches the foreground group through `ISIG`, terminates `while (1);` with `SIGINT`, and leaves the shell usable. Exercise caught and default `SIGTERM` against the same boundary. |
| `ITIMER_VIRTUAL` and `ITIMER_PROF` (CPU accounting change) | Busy work receives `SIGVTALRM` and `SIGPROF`. Use sleep, stop, multiple pthreads and kernel work to verify the clock domains and rate, and check the periodic, masked and disarmed cases. |
| `timer_create` | Test process and exact-thread notifications, `SI_TIMER`, overrun, and pointer-width `sigev_value` with the recipient running Wasm. |
| `SIGTSTP` and `SIGCONT` | `waitpid` reports a stopped process, all task progress counters stay fixed, and the same activations continue. Cover blocked, ignored and caught `SIGCONT`, rapid stop/continue and `SIGKILL` while stopped. |
| Handler stack, flags and jump | Verify `SA_ONSTACK`, `SA_SIGINFO`, `SA_NODEFER`, `SA_RESETHAND` and masks with nested delivery. `siglongjmp` leaves the handler, restores the saved mask and permits a second alternate-stack delivery. Existing `SA_RESTART` interrupted-wait cases still pass. |
| Handler fork, `write` and `_exit` | Parent and child get distinct fork returns with live locals/operands intact. Both can finish the interrupted continuation through an alternate-stack handler. Exercise handler `write`, child `_exit`, parent `waitpid`, fork from a pthread and replay across a side module. Check duplicate delivery, fork rollback and exact child status. |
| Exact-thread delivery | Two busy pthreads and a busy leader have distinct masks and observable progress. `pthread_kill` reaches only its target, remains pending if that target blocks it, and never migrates to a sibling. Verify process-directed selection as masks change. |
| Grouped ownership and lifecycle | Publish via the translated private channel even when its virtual and physical addresses differ. Exercise signal arrival during a mapping pause, retirement, failed copy-out, exec and reused task/control storage. |
