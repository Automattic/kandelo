# Host Runtime Contract

Rust owns guest-visible state and portable decisions, including syscall
validation and dispatch, blocking and wake decisions, signal scope, lifecycle
transitions, fork capture and replay sequencing, and VFS and device policy.
Use `runtime-core` for semantics, `kernel` for the Wasm entry points and
host-import adapter, and `shared` for versioned records and generated bindings.

Hosts instantiate Wasm, manage workers and engine objects, move bytes and
notifications, and provide clocks, timer delivery and platform I/O. They also
control which embedding capabilities the guest can access. Report platform
facts such as I/O completion, time elapsed or a worker trap to Rust. For
example, Rust sets the next guest deadline and decides which wait completes.
The adapter arms the timer and transports the completion. Use opaque handles
or typed records declared in Rust for handoffs across the boundary.

Some TypeScript paths still interpret syscall arguments, drive blocking
retries or sequence fork state. When work changes a decision in one of those
paths, move the affected decision to Rust before extending it. Document the
specific platform constraint and removal condition for any maintainer-approved
exception. For an added or expanded host capability, show why the existing
interface is insufficient, and add it to `abi/host-boundary.toml` with the
concrete primitive and what a host without it answers. The review of that
entry [approves it](../development-workflow.md#change-what-the-kernel-needs-from-its-host).
Follow the [ABI guide](abi.md) for wire changes.

Maintainer-approved exceptions in force:

- **Side-module TLS block ownership** (approved 2026-12-04, slice 7 round
  5). Each Worker's loader records which per-thread TLS blocks its thread
  owns and unmaps them at `dlclose` and before the thread's `SYS_EXIT`
  (`releaseThreadTls` in `host/src/program/main.ts`, `threadTls` in
  `host/src/program/dylink.ts`). Constraint: in a shared-memory group a mapping
  change is a group memory change whose physical half the host drives for
  a running caller (`group_memory_change.rs`, one pending change per
  process); the kernel has no way to retire an exited task's mappings.
  Removal condition: the kernel can retire an exited task's mappings in a
  shared-memory group (a group operation for an exited task), at which
  point the kernel frees a thread's TLS blocks on any exit.

On Node.js and browsers, the kernel must run in a dedicated worker.
`KernelDriver` must never run on the main thread. Keep JavaScript
engine types and worker protocols inside their adapters so a native engine
can use the same kernel and guest ABI.

A declared memory ceiling is a spent resource, not a free upper bound. On
WebKit/JavaScriptCore — Safari on every device, and Bun — a shared
`WebAssembly.Memory`'s `maximum` and a growable `SharedArrayBuffer`'s
`maxByteLength` are charged against one process-wide reservation pool the
moment the object is constructed, whether or not a single page is ever
touched. When the pool is exhausted the constructor throws `Out of memory`
with resident memory still low. Retired memories keep their charge until the
collector runs, so a refusal caused by them clears after collection, and the
allocator retries it (see "Process memory reclamation" in
`docs/browser-support.md`). Live ceilings do not clear: only smaller
declarations make room for them. V8 charges no ceiling, but it reserves a
fixed 8 GiB of address space for every wasm32 memory, so a Chromium renderer
holds about 125 live plus uncollected memories whatever their maximum.
SpiderMonkey reserves lazily. A ceiling that is invisible on Chrome, Firefox,
and Node can still make Safari fail. Before adding or raising any ceiling,
ask what it costs on the engine that charges it, and check whether the
ceiling can even be reached.

Garbage-collection timing is a platform boundary here, not a mechanism to
lean on. No JavaScript API frees a `WebAssembly.Memory`. On Node the kernel
worker also runs V8's collector by the bytes retired. The allocator's
retirement pace, its collection-pressure hook and its refusal retry all
compensate with timers and deadlines. Keep ownership and correctness
independent of collection; let timing decide only when a waiting allocation
proceeds, and point each timing-based site's WHY comment at that section. The
computer's filesystem metadata and caches live in the kernel's linear memory
(see `docs/architecture.md`, "Filesystem"). Ephemeral rootfs/tmpfs content
also remains resident, but experimental persistent image data uses positioned
host storage and bounded Rust caches; its logical capacity and file lengths
can exceed the kernel's address-space ceiling. Do not equate image capacity
with resident memory or grow a host buffer to the image's logical size. The
kernel ceiling remains 1 GiB under the desktop profile and 768 MiB under the
constrained one. Logical disk exhaustion and host storage quota are `ENOSPC`;
explicit memory-admission refusal is `ENOMEM`. Preserve the actual failure
instead of reporting quota, corruption or stale-generation fallback for every
resource error. Aggregate storage-memory acceptance is still tracked in
`docs/persistence-durability.md`; individual cache limits do not establish it. Host
budgets live in
`host/src/shared/runtime-memory-profile.ts`; when a budget forces a smaller address
space than a caller asked for, report the reduction rather than applying it
silently.

Hold an object only for the garbage collector's sake with `keepReachable`
(`host/src/program/keep-reachable.ts`), never with a variable that is only written.
Production bundles drop such a variable and what it held, while the
development server keeps it. A `FinalizationRegistry` lost this way never
calls back, and an allocation made for its side effect does not happen.

That budget is also visible to the guest, and must stay that way. A process
address space is a bounded Wasm linear memory, so `getrlimit(RLIMIT_AS)`
reports the real per-process ceiling rather than `RLIM_INFINITY` — it is the
only way a program can discover a bound that differs by device (just under
4 GiB on Node, 1 GiB under the browser's desktop profile, 256 MiB under the
constrained one) and by program: one linked with a lower `--max-memory=`
gets no more than that. A 32-bit address at or above 2 GiB reaches
JavaScript as a negative number, so convert every address a program passes
with `checkedWasmGuestPointerOffset`. Software that sizes
one large allocation from a compile-time default is the case that breaks:
TyrQuake's 256 MiB default heap is the entire address space under the
constrained budget, so the Quake demo died at startup on iOS alone. Port such
programs to ask, rather than raising a global budget to fit one of them.

Node.js and browser hosts are peers. A host-runtime behavior change is
incomplete until both hosts have the same platform-observable behavior or the
difference is explicitly justified by a real platform boundary. Do not land
Node-first or browser-later host changes.

Before and after host work, ask: "What does this look like on the other host?"

## Persistent browser realms must not own guest address spaces

Browser main and the page-wide AudioContext outlive individual computers.
Never send them a kernel/process `WebAssembly.Memory`, its shared backing,
or a view into it. A tiny subarray retains the entire backing reservation;
nulling a field, disconnecting a node, and low RSS do not prove reclamation.
Use independent bounded device buffers and copied diagnostic values. Device
relays must preserve the real audio clock, queue capacity, and backpressure.
Only disposable workers may retain guest memory. Normal teardown awaits each
exact retirement fence before terminating its realm. If a fence never
arrives, keep forced termination/containment visible; do not report proven
reclamation or reuse the address space on that basis.

Every asynchronous resource needs an explicit end: retire engine futex waits
before dropping their bookkeeping, release AudioWorklet views/ports and stop
its processor, and cancel device timers. Exit must escape guest exception
handlers; a JavaScript-thrown RuntimeError is catchable by Wasm handlers.
Preserve Rust's exit status and avoid guest deallocators on retired channels.

For ownership, memory-ceiling, audio, framebuffer, graphics-lifecycle, or
computer-teardown changes, run `./run.sh test browser-memory`. See the
[validation contract](validation.md#browser-memory-regression-gate) for its
scope and native Safari follow-up. A clean merge with another graphics branch
does not replace rerunning this gate on the combined tree and its artifacts.

Keep a command's job ID until its owner confirms release or absence. A caller
timeout or failed read does not prove that the process family has exited or
that its workers have detached. If release is refused, retain the ID for
later cleanup rather than losing a bounded job slot. Test a failed call while
the job is live, then its eventual release after completion. See
[the command ownership reflection](../architecture-reflections.md#run-agent-commands-with-ordinary-guest-authority).

`exec` keeps a process ID while replacing its worker and memory. Recheck the
exact old memory registration before committing an asynchronously prepared
replacement, and check that its exec syscall channel is still pending. A
teardown wake can complete the channel before removing the registration.
Cancel stale work before changing Rust state. After replacement,
retire the old image through the program driver, as exit, termination and
destroy do, including failure cleanup. Direct lease release is for allocations
that were never published, not an old image another teardown may also own.

How a program ends is decided in Rust
(`crates/runtime-core/src/program_control/`): the order of steps, how long to
wait for a Worker's fence, and whether its memory counts as exactly released.
A host reports facts through `ProgramDriver` (`host/src/kernel/program-driver.ts`)
and performs the effects it gets back. Do not end a Worker, release a lease or
detach a process beside it. What one engine does differently belongs in that
host's `ProgramPlatform` record (`host/src/kernel/program-runtime.ts`). When you change a rule, extend the test
that runs the computer through every order of events (`tests.rs` there).

If a deferred Worker factory throws before returning its backing handle,
the host has no listener that can receive an ownership fence. Proceed with
forced retirement and keep that backing ineligible for reuse. A constructed
Worker canceled during initialization still has to acknowledge retirement.

Result-bearing kernel operations must refuse a busy gate before retaining
their callback, token, or output buffer. Queueing and then reporting refusal
lets a retry repeat work that the caller believes never ran. An asynchronous
exec continuation retries only this pre-entry contention on a later worker
turn. Keep successful commit and replacement start on the same stack, and
never retry after the consumed-token marker. Test both refused operations
after the queue drains and the order of commit, start, and queued microtasks.

Apply that retry rule to every immediate-result step of a root launch too:
process creation, working-directory setup, and terminal setup. A preceding
`await` lets another launch queue work even if the previous step succeeded.
Keep ordinary errors, such as a missing working directory, visible. Test
concurrent launches with a requested working directory on both hosts.

| Concern | Node.js | Browser |
|---|---|---|
| Host proxy | `host/src/owner/node/computer.ts` | `host/src/owner/browser/computer.ts` |
| Kernel-worker entry | `host/src/kernel/node/kernel-worker.ts` | `host/src/kernel/browser/kernel-worker.ts` |
| What both entries do | shared `host/src/kernel/computer-worker.ts` | shared `host/src/kernel/computer-worker.ts` |
| Worker adapter | `host/src/shared/worker-adapter.ts` | `host/src/shared/browser/worker-adapter.ts` |
| Process-worker runtime | shared `host/src/program/main.ts` | shared `host/src/program/main.ts` |
| Kernel worker | shared `host/src/kernel/driver.ts` | shared `host/src/kernel/driver.ts` |
| Starting programs | shared `host/src/kernel/program-launcher.ts` | shared `host/src/kernel/program-launcher.ts` |
| What an entry runs programs with | shared `host/src/kernel/program-runtime.ts` | shared `host/src/kernel/program-runtime.ts` |
| Ending programs | shared `host/src/kernel/program-driver.ts` | shared `host/src/kernel/program-driver.ts` |
| Events of a program's main Worker | shared `host/src/kernel/program-worker-events.ts` | shared `host/src/kernel/program-worker-events.ts` |
| Launching and ending pthread Workers | shared `host/src/kernel/thread-workers.ts` | shared `host/src/kernel/thread-workers.ts` |
| Kernel-worker lifecycle helpers | shared `host/src/kernel/process-lifecycle.ts` | shared `host/src/kernel/process-lifecycle.ts` |
| Protocol types both entries declare | shared `host/src/owner/messages.ts` | shared `host/src/owner/messages.ts` |

Shared JavaScript adapter code and worker messages live in
`process-lifecycle.ts` and `owner/messages.ts`. The lifecycle module is
parameterised by an explicit `ProcessLifecycleHost` record, so each genuine
platform difference is named there — most importantly
`terminationProvesQuiescence`, which is `true` on Node (an awaited
`worker.terminate()` joins the thread) and `false` in the browser (where
`Worker.terminate()` reports nothing). Nothing reads that field yet: the code
that should branch on it (thread-slot reclaim, exec-rollback lease release,
the browser's memory-retirement bookkeeping) is still duplicated in the two
entries. Move a function into the shared module
only when it is equivalent on both hosts; declare a real difference in the
host record rather than forking the function again.

## Temporary memory and authority

A scratch lease permits one synchronous operation to use temporary kernel
memory. Every access must still prove its owner, allocation capacity, live
memory range and lease validity, including after memory growth. Do not retain
a lease across an `await`. A lease gives out copies only, so what a caller
keeps is its own.

When a lease ends, revoke its authority and remove the registrations of its
pointer tokens. A weak map allows eventual collection; it
does not guarantee prompt cleanup of an expired registration. Reduce
temporary bookkeeping without removing the checks that prevent stale or
out-of-range access. Measure both hosts before claiming a benefit.
See [the ownership reflection](../architecture-reflections.md#end-temporary-authority-explicitly).

When moving a filesystem operation between the host and kernel, inventory
the observable behavior before changing its owner: path and symlink
resolution, permissions, lazy archive formats, integrity checks, retries,
cancellation and inspection. Verify each supported behavior on Node and
browser, and document any missing capability. Directory listing, metadata
and file-content reads are separate operations; testing one proves only
that operation. See [the migration reflection](../architecture-reflections.md#move-ownership-with-its-observable-contract).

## The host filesystem contract is handle-only

**The host never resolves a path. It looks up plain names relative to a
directory handle it previously issued, and never receives a guest path, a
mount prefix, a `..`, or a symlink chain.** Each `*at` import names one
component. `host_lstat_components` names several, chosen by the kernel's own
walk: the host looks each up in the directory the one before it named,
follows no symlink, and stops at the first name that is not a directory. It
reaches exactly what the same no-follow `fstatat` calls would reach one at a
time, so how the path resolves stays the kernel's decision.

The kernel owns the POSIX namespace. It serves `/` and the scratch mounts
itself (`crates/runtime-core/src/rootfs.rs`, `tmpfs.rs`), and the host is only
consulted for a host-backed mount beneath `/` (a Node `extraMounts` directory,
a session-seed tree). For those, `resolve_namespace_path_from`
(`crates/runtime-core/src/syscalls.rs`) resolves the guest path against the
kernel's own metadata, and `crates/runtime-core/src/hostdir.rs` steps a host
directory handle along the canonical result with
`host_openat(dir, component, O_DIRECTORY|O_NOFOLLOW)`, presenting the final
operation a single component.

What this means when you touch host code:

- **Do not add a path-taking host import.** Anything shaped like "resolve the
  rest of this path for me" is the defect this contract removed. A list of
  plain names is not a path when the kernel picks every name, decides from
  its own mount table that one mount serves them all, and uses an answer only
  where it would have asked the host that exact question
  (`crates/runtime-core/src/hostdir.rs`, `Prefetch`).
- **A directory is an ordinary handle.** `host_openat(..., O_DIRECTORY)` issues
  it, `host_readdir` iterates it, `host_close` releases it; there is no
  `closedir`. A host must issue distinct handles for distinct directories (the
  kernel's walk holds several at once), keep directory ids disjoint from file
  ids (one `close` serves both), and answer `fstat`, `fstatfs`, `fpathconf`,
  `fchmod`, and `fsync` on a directory handle as well as a file one.
- **The whole family is optional.** It is reachable only under a mount whose
  root handle the host published through
  `kernel_rootfs_set_foreign_mount_roots`. A host with no host-backed mount
  implements none of it, which is the browser today.
- **The final component is still a name.** `mkdir`, `unlink`, `rename`, `link`
  and `symlink` name an entry that does not exist yet or is about to stop
  existing; `lstat`, `lchown` and an `AT_SYMLINK_NOFOLLOW` `utimensat` name an
  entry the host must not open, because opening a symlink follows it.

The host's other filesystem duty is to be a byte pipe for the kernel-owned
`/`: `host_image_read` serves positioned reads of the boot image the worker
holds, and `host_resolve_resource(request, uri, ...)` resolves bytes the image
only names (lazy files and lazy archives), handing each piece to the kernel.
The kernel stores, checks and serves those bytes from a scratch store the
host provides as plain positioned storage. The host never decodes the image
into a filesystem of its own.
`docs/abi-versioning.md` ("ABI 49") lists the import set.

The kernel decides what an exec or `posix_spawn` runs; the host instantiates
it. `kernel_launch_spawn`, `kernel_launch_exec` and the request `KIND_RUN_PROGRAM` read
what is asked for and run the whole launch. The kernel finds the program,
follows a `#!` script to its interpreter, says whether it can run under this
ABI, commits it and answers the caller. The host compiles, makes the memory and
starts the Worker when `kernel_program_report` says so. Do not add host code
that parses a spawn request or an exec target to make one of those decisions.
`docs/abi-versioning.md` ("Host adapter 89" and "90") lists the exports.

Worker protocols are contracts. Spawn, fork, exec, clone, exit, terminate,
thread exit, crash, syscall trace, PTY, framebuffer, audio, network, VFS, and
service-worker messages must have symmetric request, response, error, and
cleanup behavior. A missing message handler is a platform bug.

Stdio descriptor type is chosen when the process is created. Hosts that launch
without a PTY must create fds 0, 1, and 2 as pipe-backed descriptors so
`isatty()` and terminal ioctls observe non-terminal semantics; hosts that
allocate a PTY must create terminal descriptors and then attach the PTY before
user code runs. Do not create terminal-like stdio and repair it later.

Failure must surface. Wasm traps, worker crashes, failed exec/spawn, missing
binaries, ABI mismatches, service-worker failures, blocked retries, and process
exits must become observable errors, exit statuses, or logs through the normal
host APIs. Silent hangs are contract failures.

Browser restrictions are real platform boundaries, not excuses for different
semantics where parity is possible. Browser-specific code may handle
cross-origin isolation, service workers, OPFS, fetch bridges, canvas, audio,
pointer lock, and unavailable raw sockets, but POSIX-visible behavior should
match Node unless documented otherwise.

Shared files are cross-host changes by default. Changes to
`host/src/kernel/driver.ts`, `host/src/program/main.ts`, VFS behavior,
networking, framebuffer, generated ABI constants, or worker protocol types need
Node and browser consideration even when only one host-specific file changed.

`BrowserComputer` is host/runtime code. Browser demos consume it; they do not own
it. Fix runtime bugs in `host/src`, not inside demo pages, unless the bug is
truly presentation-specific.

## Schedule notifications outside lifecycle transaction starts

Use a fresh, explicit kernel entry to drain native notifications. Copy bytes
while its scratch lease is live, then deliver observers after revocation.
Register the scheduling effect before the initiating operation: a process
lifecycle transaction must remain the final detached effect of that call.
Register that effect before the operation, but use the kernel's non-consuming
readiness check after the operation to decide whether to schedule it. Checking
only before the operation can miss its final write when no later syscall runs.
An idle watch must not open a second kernel entry and scratch lease for every
unrelated operation. The readiness read stays in the current entry and does
not copy records or invoke observers.

Read readiness in an operation helper that receives the live entry
explicitly. Keep the function that constructs the entry free of kernel
export calls. Its job is to create authority, not to use it. The source
audit must check the operation callback and accept forwarding only from
the canonical gate's exact scope, effect registrar, and operation argument.
Keep notification callbacks and their captured state on the active-watch
path; unrelated operations need neither.

Schedule the drain on the next worker turn. Queuing it immediately can make
the filesystem read needed for exec fail because the gate is busy. Clear the
pending-drain flag before observers run so an observer can schedule a new
write. Test both guest exec and writes made from an observer callback.

Treat an open file description's stored path as its opening name, not proof
of its current name. The inode can survive rename, replacement, and unlink.
Validate the native inode before publishing a precise close hint; refresh
watched directories if a still-linked inode's current name is unknown.
An already-unlinked inode has no directory contents to refresh. Keep this
metadata work behind the subscription gate. Test a rename while the file
stays open, a move from outside a watched directory, replacement of the
opening name, and final close after unlink using real completion barriers.
