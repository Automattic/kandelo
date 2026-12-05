# Architecture

This document describes the internal architecture of Kandelo. It is written for both human developers and AI agents working on the codebase.

[Architecture reflections](architecture-reflections.md) explain the design
lessons behind ownership boundaries, host bookkeeping, filesystem migrations
and validation. This document remains the reference for implemented behavior.

The B1 graphics shipment follows the maintainer's D-63 incremental
release scope: selected graphical demos generally work, while known
defects and full validation remain explicit follow-ups. The combined
normal-built shipment checkpoint passed 23 of 24 graphical cases; WebKit
Cage startup failed before rendering and its isolated control reproduced
the failure. The [Cage follow-up](https://github.com/Automattic/kandelo/pull/1678)
attributes that startup failure to the test's ephemeral storage context and
records a separate terminal visibility/resize ordering repair. The original
failures remain release evidence. The implemented ownership and publication
contracts below still apply. This release makes no native-feel or
full-conformance claim.

D-64 combines the Cage/Sway foundation and B1 in one release. Kernel and
host ship against one program 56 / host 4 / GL 17 / fork 21 family;
intermediate branch versions of host 4 had different interfaces and are
not separate release contracts. Both original frozen fixture cohorts
remain unchanged. See the [combined landing
decision](graphics/compatibility-v1.md#combined-landing-decision-d-64-2026-11-08)
for exact shipment evidence, the original startup failure and contributor
credit.

## Overview

Kandelo is a shared, multi-process POSIX kernel that runs as WebAssembly. A single kernel Wasm instance manages all processes. The kernel **must** run in a dedicated worker thread (Web Worker in browsers, `worker_thread` in Node.js) — never on the main thread. Each process also runs in its own worker and communicates with the kernel via a SharedArrayBuffer-based channel.

> **Architecture requirement**: All platform hosts MUST run the kernel in a dedicated worker thread. The main thread should only act as a thin proxy for setup, I/O routing, and UI. Running the kernel on the main thread degrades syscall throughput by 3-4x due to event loop overhead from libuv (Node.js) or rendering (browsers).

```
                    ┌──────────────────┐
                    │   Kernel Worker   │
                    │  (single Wasm)    │
                    │                   │
                    │  ProcessTable     │
                    │  ├─ pid 1         │
                    │  │  synthetic init│
                    │  ├─ pid 100       │
                    │  └─ pid N         │
                    │  Task-ID allocator│
                    │                   │
                    │  Fd tables        │
                    │  Advisory locks   │
                    │  Pipe buffers     │
                    │  Signal queues    │
                    │  Socket state     │
                    │  PTY pairs        │
                    └──────┬───────────┘
                           │ Atomics.waitAsync / notify
              ┌────────────┼────────────┐
              │            │            │
     ┌────────┴──┐  ┌─────┴─────┐  ┌──┴────────┐
     │ Worker 100 │  │ Worker 101 │  │ Worker N   │
     │ pid=100    │  │ pid=101    │  │ pid=N      │
     │ User Wasm  │  │ User Wasm  │  │ User Wasm  │
     │ + musl     │  │ + musl     │  │ + musl     │
     │ + glue     │  │ + glue     │  │ + glue     │
     └────────────┘  └───────────┘  └───────────┘
```

## Experimental process address spaces

The internal shared-memory backend distinguishes a process's guest addresses
from its physical instantiation memory. Ordinary processes keep genuine linear
memory and direct native views. Grouped images use explicit checked byte,
scalar and atomic operations over a page-table root; they expose no substitute
`.buffer` or rewritten global constructors. Fork continuation, reference and
loader metadata use the same image source. A grouped side module loads
through the translated variant installed at the SHA-256 of the bytes
`dlopen` read; without one it is refused before the loader allocates
anything. Executables and side modules both use the SDK producer.

The dedicated kernel Worker registers an image source only through its owned
published replica handle and an exact Rust receipt/generation check. Once an
explicit source provider is installed, missing custody never falls back to a
native or graphics lookup. Kernel process-byte imports, extent validation,
syscall planning and completion use that source. The native snapshot comparator
remains on its direct path; grouped comparisons request an owned read.

Kernel image access outlives any one execution replica. Native channel listeners
pin the exact physical word they armed until the engine promise settles, even
after source revocation or a page-table change. Notification alone proves no
retirement. Unpublished allocation rollback requires exact Rust cancellation;
published or uncertain storage stays charged. Independent device buffers remain
the only transport into persistent page/audio realms.

Grouped anonymous map/unmap/protect/remap/brk dispatch retains one exact pending
request, queues same-image mutations, and acquires Rust preparation only after
the all-replica barrier supplies a stable logical extent. It copies arguments
and bounded kernel records, observes native control-word progress
outside kernel entry, then revalidates the caller, Rust metadata and root/PTE
baseline before synchronous publication. Failed commit restores old entries;
uncertain publication contains storage. Removed PTE references stay charged.
Unpublished cancellation can finish after channel removal without changing a
successor image, and a busy pool keeps cleanup custody. Its completion does
not establish native-observer or Worker retirement. Rust owns budgeted linear
image intervals, heap and reserved controls; protection/unmap preserve holes,
and observed virtual growth does not recreate old unmapped pages. Grouped
fork copies this metadata from its live kernel parent without changing the
ordinary fork wire. Heap queries allocate no preparation, and growth admission
failure preserves the old break. Private-file preparation retains the backing
and OFD lock identity independently of the descriptor. Rust selects a bounded
population interval and sequential read cursor; the host writes only fresh
unpublished pages. Remap tails use that same file and byte offset after
close/unlink. Population errors cancel the original plan before publication.
Final native close effects use a budgeted cold journal drained by the outer
kernel scope, after process/MM borrows end. Anonymous and private-file C probes
exercise the normal SDK and process Worker entries on Node and the three
browsers. Whole-page EOF/SIGBUS and truncation, remaining kernel-dereferenced
I/O, physical fork/thread, shared-object and device effects remain unfinished.
These mechanism checks do not establish POSIX conformance, reclamation or
Node/browser performance acceptance.

The Node/browser process entries share a memory-free prepare/ready exchange
before one backing is transported on the authenticated parent channel. They
validate the versioned artifact, reject an implicit Wasm start, and bind replica
controls before initialization. Both public hosts now accept the explicit
`experimentalMemoryGroup` launch option for bytes or installed VFS paths;
ordinary artifacts retain their ordinary backend. Initial path validation uses
an optional kernel capability bound to a configured group and the exact retained
target. Commit owns the executable descriptor and advances generation before
execution admission reserves its receipt. Grouped-parent `posix_spawn` also
validates the pending child and parent group; it preserves the committed
executable identity. The full app has not yet wired shared-mode configuration. Cancellation before decoding validates only the exact stopped
identity and publishes the receiving realm's own terminal fence without
constructing a guest instance. If shutdown cancels a prepared fork before the
execution envelope has been sent, the host sends the cancellation over the
initialization channel. The worker acknowledges retirement without receiving
guest memory. A stop racing a retirement-marker read cannot authorize a read
from revoked grouped storage.

The desktop-first implementation also admits whole fixed-size tmpfs shared
objects and immutable read leases on ephemeral rootfs files. Exact owned EGL
command streams use staged private process pages; GL reads checked virtual
bytes before the existing queue copies the submitted range. General object
resize/offset semantics, fragmented driver unmapping, CPU BO mappings and
full preview acceptance remain unfinished. See
[shared-memory groups](shared-memory-groups.md).

## Three Layers

### 1. Kernel (Rust → Wasm)

**Location**: `crates/kernel/`

The kernel is written in Rust, compiled to `wasm32-unknown-unknown` with `no_std` (on wasm32). It exports C-compatible functions that the host calls to handle syscalls.

Key source files:

| File | Purpose |
|------|---------|
| `syscalls.rs` | Syscall dispatch — maps syscall numbers to handler functions |
| `fd.rs` | Per-process file descriptor table (fd → OFD index mapping) |
| `ofd.rs` | Open file descriptions (shared state for dup'd/forked fds) |
| `pipe.rs` | Kernel-space pipe ring buffers with cross-process wakeup |
| `pty.rs` | Pseudoterminal pairs with line discipline (canonical/raw mode) |
| `process.rs` | Process struct, HostIO trait, per-process state |
| `process_table.rs` | ProcessTable — maps PIDs to Process structs and owns the machine-wide PID/TID allocator |
| `signal.rs` | Signal subsystem: masks, handlers, RT queuing, delivery |
| `socket.rs` | AF_INET and AF_UNIX socket implementation |
| `fork.rs` | Fork/exec state serialization and deserialization |
| `memory.rs` | Memory management (mmap regions, brk tracking) |
| `terminal.rs` | Termios state and ioctl handling |
| `lock.rs` | Machine-wide advisory file-lock manager and POSIX range semantics |
| `wasm_api.rs` | Wasm export/import boundary (`#[no_mangle] extern "C"`) |

Key kernel exports (called by the host):

```
kernel_create_process() → assigned_pid | -errno
kernel_create_process_with_stdio(stdin_kind, stdout_kind, stderr_kind) → assigned_pid | -errno
kernel_validate_task(pid, tid) → 0 | -errno
kernel_set_current_tid(pid, tid) → 0 | -errno
kernel_fork_process(parent_pid, caller_tid, mode) → assigned_child_pid | -errno
kernel_spawn_process(parent_pid, caller_tid, path_addr, path_len, blob_addr, blob_len) → assigned_child_pid | -errno
kernel_remove_process(pid) → 0
kernel_handle_channel(channel_offset, channel_capacity, pid, retry_token) → result
kernel_blocking_retry_token(pid, tid, syscall_nr) → opaque_token | -errno
kernel_blocking_retry_release(pid, tid, opaque_token) → 0 | -errno
kernel_exec_target_prepare(pid, caller_tid, dirfd, path_ptr, path_len, flags) → opaque_target | -errno
kernel_spawn_exec_target_prepare(parent_pid, child_pid, path_ptr, path_len) → opaque_target | -errno
kernel_exec_target_size(owner_pid, opaque_target) → byte_length | -errno
kernel_exec_target_read(owner_pid, opaque_target, offset_lo, offset_hi, dst_ptr, dst_capacity) → bytes_read | -errno
kernel_exec_target_admit(owner_pid, opaque_target, expected_abi, out_ptr, out_capacity) → record_bytes | -errno
kernel_exec_target_cancel(owner_pid, opaque_target) → 0 | -errno
kernel_exec_commit(pid, caller_tid, opaque_target) → 0 | -errno
kernel_spawn_exec_commit(parent_pid, child_pid, opaque_target) → 0 | -errno
kernel_publish_spawn_child(parent_pid, child_pid) → disposition | -errno
kernel_thread_exit(pid, tid, ran) → 0 | -errno
kernel_commit_process_exit(status) → committed_low_8_bits
kernel_dequeue_signal(pid, tid, out_ptr, out_capacity) → 0 | signum | -errno
kernel_drain_wait_completions(out_ptr, out_len, max_records) → record_count | -errno
kernel_wait_next_timeout_ns() → relative_ns | -1   (earliest park deadline or armed timerfd expiry)
kernel_pick_tcp_listener_target(port, exclude_pid, out_ptr, out_capacity) → 1 | 0 | -errno
kernel_take_process_timer_cleanup(pid, out_ptr, out_capacity) → posix_count | -errno
kernel_ipc_shmat_for_task(pid, tid, shmid, addr, flags) → segment_size | -errno
kernel_ipc_shm_record_mapping_for_task(pid, tid, addr, shmid, size) → 0 | -errno
kernel_ipc_shm_lookup_mapping_for_task(pid, tid, addr) → packed_size_and_shmid | -errno
kernel_ipc_shmdt_addr_for_task(pid, tid, addr) → 0 | -errno
kernel_ipc_shmat_for_process(pid, shmid, addr, flags) → segment_size | -errno
kernel_ipc_shm_record_mapping_for_process(pid, addr, shmid, size) → 0 | -errno
kernel_ipc_shmdt_addr_for_process(pid, addr) → 0 | -errno
kernel_alloc_scratch(size) → kernel_owned_pointer | 0
kernel_transfer_scratch_begin(minimum_capacity) → reservation_token | -errno
kernel_transfer_scratch_pointer(reservation_token) → kernel_owned_pointer | 0
kernel_transfer_scratch_capacity(reservation_token) → reservation_capacity | 0
kernel_transfer_scratch_cancel(reservation_token) → 0 | -errno
kernel_transfer_io_execute(pid, tid, reservation_token, len, syscall, fd, offset, retry_token) → bytes | -errno
kernel_transfer_channel_execute(pid, tid, reservation_token, retry_token) → 0 | -errno
kernel_handle_guest_io(scratch_ptr, capacity, pid, retry_token) → result (private guest-pointer transport)
kernel_entropy_read_step(pid, tid, token, interrupted) → bytes | -errno | ENTROPY_READ_PENDING
kernel_entropy_read_cancel(pid, tid, token) → 0
kernel_get_cwd(pid, buf, capacity) → required_or_written_bytes | -errno
kernel_get_fd_path(pid, fd, buf, capacity) → required_or_written_bytes | -errno
kernel_get_dirfd_path(pid, fd, buf, capacity) → required_or_written_bytes | -errno
kernel_enum_procs(buf, capacity) → complete_snapshot_bytes | -errno
kernel_process_metadata_begin(pid) → transaction_token | -errno
kernel_process_metadata_stage(pid, transaction_token, kind, buf, len) → 0 | -errno
kernel_process_metadata_commit(pid, transaction_token) → 0 | -errno
kernel_process_metadata_cancel(pid, transaction_token) → 0 | -errno
kernel_process_metadata_read(pid, kind, index, buf, capacity) → entry_bytes | -errno
kernel_set_max_addr(pid, addr) → 0
kernel_set_brk_base(pid, addr) → 0
kernel_set_mmap_base(pid, addr) → 0
kernel_set_process_pointer_width(pid, width) → 0 | -errno
kernel_is_fd_nonblock(pid, fd) → 1 | 0 | -1
kernel_epoll_wake_indices(pid, epfd, kind, out_ptr, out_capacity) → count | -errno
kernel_epoll_wait_retry_state(pid, tid, token, deadline_handle) → 1 still blocked | 0 replay | -errno (optional)
kernel_set_wait_queue_enabled(enabled) → previous | -errno
kernel_wait_deadline_open(pid, tid, kind, timeout_ms) → wait_handle | -errno
kernel_wait_deadline_remaining_ns(wait_handle) → nanoseconds | NO_DEADLINE | -errno
kernel_wait_deadline_close(wait_handle) → 1 | 0 | -errno
kernel_wait_retire_process(pid) → dropped_waits
```

The host-facing export list is deliberately small. Ordinary syscalls are not
exported one by one: the guest reaches them through `kernel_handle_channel`,
which dispatches to the Rust handlers as plain function calls. A
`#[unsafe(no_mangle)] pub extern "C"` on a dispatch-only handler would publish
a symbol with no consumer, so those handlers carry no export attribute, and
`abi/snapshot.json` records only the exports something outside the kernel
actually calls. `docs/abi-versioning.md` ("ABI 48") lists what that cut
removed.

Normal guest exit closes descriptors before the process becomes reapable.
When the host instead removes a live process after explicit termination or a
worker failure, `kernel_remove_process` drops its inherited resource references
and closes its last-owned host file, directory-iteration, and network handles.
Failed spawn setup drains the same close lists during rollback. Node.js and
browser hosts use the common removal path, so forced termination does not
retain those backend descriptors after the worker is gone.

Host imports (provided by TypeScript):

```
host_read(fd, buf, len) → bytes_read
host_write(fd, buf, len) → bytes_written
host_openat(dir_handle, name, flags, mode) → handle
host_close(handle) → 0
host_fstatat(dir_handle, name, flags, buf) → 0
host_fstat(handle, buf) → 0
host_image_read(buf, len, offset) → bytes      (the boot image the host holds)
host_fetch_deferred(uri, buf, len, offset, …) → bytes | -errno (a file the image only names)
host_getrandom(buf, len) → bytes
host_connect(addr, port) → handle
host_send(handle, buf, len) → bytes_sent
host_recv(handle, buf, len) → bytes_received
host_net_readiness(handle) → net_readiness fact word
host_proc_read_bytes(pid, guest_addr_u64, dst, len) → 0 | -errno
host_proc_write_bytes(pid, guest_addr_u64, src, len) → 0 | -errno
host_getaddrinfo(host, port, buf, len) → count
```

The filesystem imports are handle-only: each `*at` call resolves one path
component relative to a directory handle the host issued, and the kernel uses
them only for host directories mounted beneath its own `/`
(`crates/runtime-core/src/hostdir.rs`). The listing above is abridged;
`crates/shared/src/lib.rs` and `abi/snapshot.json` hold the full import set.

The shared Node/browser `host_getrandom` adapter allocates an independent
buffer of at most 65,536 bytes, the
[Web Crypto per-call quota](https://www.w3.org/TR/webcrypto/#Crypto-method-getRandomValues).
It publishes one initialized window to the Rust-lent destination and returns
its byte count. The backing buffer, as well as its view, is bounded. Nonempty
requests fail with `ENOSYS` if the cryptographic provider is unavailable; no
weak-randomness fallback is permitted. Each window is copied only after its
provider call succeeds, so a failed fill leaves that window unchanged. Rust
owns syscall progress and preserves bytes from earlier completed windows.

Large `/dev/urandom`, `/dev/random`, and `getrandom()` requests bypass the
request-sized transfer reservation. During normal dispatch Rust selects the
producer, copies any
`readv()` table once (bounded by `IOV_MAX`), and validates each destination
through the nonallocating `host_proc_validate_range` import. It generates and
copies one window at a time into the guest, reusing bounded kernel scratch.
The first batch runs in that same dispatch; after sixteen windows it can
yield to the worker with an opaque task-bound token in the private result
header (`errno = ENTROPY_READ_PENDING as u32`, `return = token`); only admitted
destination metadata and progress survive between turns.
Each continuation checks the original process registration and image generation.
A later error or interruption returns the delivered prefix; before progress it
returns errno. Cancellation, thread exit, exec, and process teardown retire
pending state. The quota is not a device read limit, and 1 MiB has no special
read semantics. The existing seeded image-build source still supplies build
kernels; aligned windows preserve its block consumption.

Other transfers retain their existing single-operation pipe, datagram, and
OFD semantics. Large scalar requests use `kernel_handle_guest_io` with the original guest
address and length in the fixed header. Rust gathers write bytes once into an
admitted `IoBuffer` and retains it with the pinned open file description across
EAGAIN, using the same retry state as `writev`. The host retains only scalar
arguments and a retry token, with no payload-sized JavaScript snapshot or
separate admission/release calls. This transport has a dedicated host handler;
ordinary mailbox plans and scratch dispatch use their fixed channel export.
The kernel specializes the guest-address transport at compile time. Ordinary
`readv` selects entropy inside its existing kernel dispatch and returns its
continuation token directly with that read's result, with no preliminary host
probe or global pending-token lookup. Host continuation lookups run only for
an already-active request or retry. Existing widened-channel reservations for
other syscalls are unchanged. Large scalar payload admission refusal is
`ENOMEM`; no memory
ceiling is raised. Freeing scratch permits heap reuse but cannot shrink Wasm
linear memory.

`host_proc_read_bytes` / `host_proc_write_bytes` take a 64-bit guest address,
so a wasm64 process's pointer above 4 GiB reaches the kernel intact. They are
how the kernel reads the arguments it dereferences itself (see "Opaque syscall
records" below). The kernel imports no host primitive that blocks its own
thread: there is no host sleep, signal-wait, or futex-wait import, because the
single kernel thread multiplexes every process in the machine and a blocking
import would stall all of them.

### 2. Host Runtime (TypeScript)

**Location**: `host/src/`

The host runtime instantiates the kernel and guest modules, manages engine
resources, transports requests and results, and provides platform I/O. Rust
owns guest state and portable runtime decisions. Existing TypeScript paths
for syscall marshalling, blocking retry, and fork sequencing are migration
work. Keep the kernel-host protocol usable by native Wasm engines.

The JavaScript host has two main classes:

**`CentralizedKernelWorker`** (`kernel-worker.ts`): The primary runtime. Creates the kernel Wasm instance, manages process registration, listens for syscall channel activity via `Atomics.waitAsync`, and dispatches to the kernel's `kernel_handle_channel` export. **Must be instantiated in a dedicated worker thread**, not on the main thread.

**`WasmPosixKernel`** (`kernel.ts`): Lower-level kernel wrapper that instantiates the Wasm module and provides the host import functions.

Key host components:

| Component | File | Purpose |
|-----------|------|---------|
| CentralizedKernelWorker | `kernel-worker.ts` | Manages the kernel instance and process channels. Still handles some legacy syscall marshalling and blocking retries |
| SyscallChannel | `channel.ts` | Typed view into SharedArrayBuffer channel region |
| NodePlatformIO | `platform/node.ts` | Node.js handle-only `*at` filesystem calls, networking, clocks, random |
| VirtualPlatformIO | `vfs/vfs.ts` | Host-mount router for directories mounted beneath the kernel's `/` — used by both Node and browser hosts |
| HostFileSystem | `vfs/host-fs.ts` | Backend that proxies to a Node host directory |
| OpfsFileSystem | `vfs/opfs.ts` | Origin Private File System (browser persistence) |
| Image transport | `vfs/vfs-image-transport.ts`, `vfs/rootfs-lazy-archives.ts` | zstd decode of the boot image; host fetch of deferred files the image names |
| NetworkIO backends | `networking/*.ts` | Host-side external TCP/HTTP bridges and local virtual UDP/TCP networking |
| Default mount spec | `vfs/default-mounts.ts` (+ `default-mounts-node.ts`) | Canonical mount layout + per-host resolvers |
| SharedPipeBuffer | `shared-pipe-buffer.ts` | Cross-worker pipe ring buffers via SharedArrayBuffer |
| SharedIpcTable | `shared-ipc-table.ts` | SysV IPC (msg queues, semaphores, shm) |
| NodeWorkerAdapter | `worker-adapter.ts` | Creates Node.js worker_threads |
| BrowserWorkerAdapter | `worker-adapter-browser.ts` | Creates Web Workers |

`NodeWorkerAdapter` prefers the compiled worker entry distributed with the
host package. In a source checkout without `host/dist`, it bundles the
TypeScript entry once per adapter and reuses that temporary module for later
process workers; if bundling is unavailable, it falls back to the `tsx`
loader. Browser worker entries are bundled by the browser build and do not use
this Node-only source fallback.

Kernel module instantiation snapshots the caller's exact intrinsic
`ArrayBuffer`, typed-array, or `DataView` byte window before inspecting it.
Pointer-width detection and `WebAssembly.compile` consume that same detached
snapshot. This prevents an overridden view getter or a later caller mutation
from making the host configure wasm32 imports for a different wasm64 module,
or vice versa.

A `WasmPosixKernel` wrapper owns exactly one instantiated kernel generation.
`init` and `initWithMemory` are mutually exclusive one-shot entry points:
concurrent or post-success calls reject before changing pointer width, memory,
instance, or cached scratch authority. A failed first attempt clears its
partially published state and may be retried. This matters because a
`KernelScratchRegion` is bound to the exact allocator, instance, memory,
pointer, and capacity that created it; replacing the wrapper generation while
retaining an audio or public-API region would make the old allocation appear
valid under unrelated new state.

### Kernel-owned scratch transfers

The host moves syscall payloads through allocations owned by the Rust kernel.
`host/src/kernel-scratch.ts::KernelScratchRegion` carries each allocation's
pointer and declared capacity together. The exported region, lease, and
guarded-data-view names are structural interfaces; their concrete classes are
module-private. A compiler-backed contract inventories every direct or aliased
factory call, so repository runtime code cannot add a callback that merely
claims an arbitrary pointer/capacity pair without a new exact review entry.
Callers can read or write a region only inside a synchronous
`KernelScratchLease`, which checks:

1. safe-integer and non-negative offsets and lengths;
2. lossless wasm32/wasm64 pointer conversion;
3. the requested range against the allocation capacity; and
4. the resulting address against the current kernel `Memory.buffer`.

This contract is ABI 43 on top of PR #1097's merged ABI-42 result,
`c7d039794a43788acfa0b0aea30a700c257f57cb`. The bump is required by actual
incompatible exports and wires: among them, `kernel_handle_channel`,
`kernel_dequeue_signal`, and `kernel_wait_child_poll` gain capacity arguments,
and the signal-delivery record changes size. Centralizing unchanged constants
alone would not require a bump. Exact final-head validation remains a PR
readiness gate and must be recorded with the commit SHA it actually tested.

The capacity check and memory-buffer check answer different questions. The
second proves that an address exists in linear memory. It does not prove that
the allocator assigned all of those bytes to this scratch region. For example,
a 70 KiB write may fit comfortably in a multi-megabyte `Memory` while crossing
the end of a 65 KiB scratch allocation and corrupting the next Rust heap
object.

The central worker owns separate main-syscall and TCP regions for the kernel
lifetime. Sequential operations reuse them cheaply. A lease rejects nested or
promise-returning work, and a guarded data view is revoked when the lease ends,
so a callback or retry cannot observe bytes replaced by another operation.
The lease is revoked before the callback's return value is inspected for a
promise/thenable, so even an adversarial `then` getter cannot perform one last
scratch access. Bulk copies read intrinsic typed-array slots and detach output;
constructors, slot getters, `set`, `fill`, DataView methods, and
`Reflect.apply` are captured at module initialization. Each bulk write receiver
spans exactly the checked allocation range, so a replaced live prototype or
subclass override cannot widen or intercept the write, reenter the lease, or
retain a live kernel view.
Scalar access checks the lease on every operation. The native `DataView` stays
private and may be reused only while `Memory.buffer` has the same identity; a
`memory.grow()` replaces that buffer and forces the complete capacity and
current-memory proof to run again before the view is refreshed.
Each genuine buffer identity is brand-checked once against captured native
`ArrayBuffer`/`SharedArrayBuffer` getters. The successful getter—not its
result—is cached, so repeated shared-memory proofs avoid an exception while
every proof still observes the live post-growth byte length.
Captured native memory and byte-length getters are bound once, so each live
proof avoids constructing an argument array. Export arguments and borrowed
ranges use private records with null prototypes; inherited numeric setters
cannot intercept them. Validation messages are assembled only on failure.

Opaque export-pointer tokens remain registered only for their synchronous
lease. The lease links its existing private pointer records and deletes their
weak-table registrations when it ends, along with its one-shot invalidator.
An expired token is rejected before any export call. Prompt deletion matters
because weak tables otherwise leave dead lease graphs for a later garbage
collection pass; fewer allocations alone do not guarantee a shorter pause.
The lifecycle cleanup changes no syscall wire or kernel ABI.
Async syscall preparation detaches caller data into host-owned arrays; the
final stage, Rust call, and output snapshot happen in one lease without an
`await`. Retry, timeout, stopped-process, and signal completion state carries
only those detached writes; `completeChannel` never rereads reusable scratch
after the lease has ended.

An `EAGAIN` retry must preserve more than the copied bytes. The host freezes an
immutable request snapshot, while Rust pins any exact resource selected by the
first attempt and exposes an opaque positive retry token. That token is bound
to the process, task, and normalized operation; it is not an fd, queue id,
pointer, or allocation address. Reentry reconstructs scratch only from the
snapshot and activates the pinned target instead of rereading the live mailbox
or resolving a numeric descriptor that may have been closed and reused.

Normal completion, cancellation, and exact channel retirement consume a
positive token before deleting the matching host snapshot. Exec, thread exit,
process exit, and forced removal consume their Rust-owned bindings before the
corresponding task or image state disappears. A zero token is an explicit
host-only disposition, not a missing binding. This ordering prevents both
leaked kernel references and a later operation observing scratch bytes or a
descriptor identity from the wrong request.

The generated channel `request_flags` word records whether the call entered
through libc's cancellation-point path and whether that point may currently be
woken. The host captures and clears those bits with the initial mailbox
snapshot and carries them through the asynchronous wait. Cancellation or exact
channel retirement settles that frozen request before the mailbox and its
scratch allocation can be reused; neither path infers authority later from a
replacement channel.

The Rust channel dispatcher carries the same ownership boundary numerically as
`ChannelScratchRegion { start, capacity }`. The host passes the complete
channel capacity to `kernel_handle_channel`; Rust rejects any value other than
the canonical allocation size before decoding the header. Generated pointer
descriptors classify every argument as exactly one of required or nullable.
A null pointer with positive extent is accepted only when that shared
descriptor explicitly permits null. An argument-sized null pointer with zero
extent is instead canonicalized to a non-null, allocator-owned empty range, so
an arbitrary process-space address never crosses into the kernel merely
because its byte count is zero.

Before laying out any descriptor, the host captures every `Deref`-derived
`u32` length, such as a `socklen_t`, from the validated caller range. The same
captured value sizes the destination and stages the length record, independent
of generated descriptor order. A non-null outer buffer with no length pointer
fails before dispatch. Rust then validates descriptor order, eight-byte
alignment, non-overlap, and every complete subrange against the same channel
allocation. Bespoke vector, message, polling, System V IPC, message-queue, and
other manual wire layouts have corresponding Rust validators rather than a
raw channel-pointer escape.

The generic aligned wire does not carry a second unpadded suballocation
capacity for each descriptor. Rust therefore recomputes a dynamic range from
the staged length and cannot independently distinguish a hypothetical
post-staging length change that remains within the same eight-byte alignment
bucket. The host's pre-captured value is the exact-capacity authority, and the
stage, Rust call, and output snapshot occur in one non-reentrant synchronous
lease, so repository runtime code has no interval in which to make that
change. A stronger independent cross-check would require an additional ABI
capacity field or a wire layout without alignment slack; the existing Rust
proof should not be described as reconstructing information the wire does not
encode.

`prctl` is kept out of generic pointer metadata because its second argument is
option-sensitive. `PR_SET_NAME` and `PR_GET_NAME` stage one required, exact
16-byte buffer; every other supported option preserves the low 32-bit scalar
value and stages no scratch pointer. The two option numbers, name-buffer size,
fixed Fcntl lock-record size, and fixed signal-mask size live in shared Rust
ABI modules and are generated into the TypeScript host, so the bespoke
validators cannot drift by repeating protocol literals.

A C-string argument is accepted only when its pointer is inside the exact
channel data allocation and a NUL terminator occurs before the allocation
ends. This allocation bound is not a substitute for a syscall's semantic
limit: pathname consumers still apply the generated `PATH_MAX`, while generic
C-string consumers may validly use more than `PATH_MAX` when the complete
string fits channel scratch.

Vector-message syscalls cross a width boundary. Musl's native `iovec`,
`msghdr`, and `cmsghdr` layouts differ between wasm32 and wasm64, so their
sizes, offsets, and alignments are generated from the shared Rust ABI source.
`msg_iovlen` and `msg_controllen` are the traps worth naming: musl keeps both
32-bit on wasm64 and pads after each, so reading either as a `size_t` folds
unrelated padding into the high half of a count.

**The kernel reads those structures in the caller's memory itself.**
`sendmsg`/`recvmsg` declare their `msghdr` argument
`SyscallArgSize::KernelDereferenced`, so the host copies nothing and passes
the raw guest address; the kernel takes the caller's pointer width from the
process's registration, and `crates/runtime-core/`
`src/msghdr.rs` walks the header, the `msg_iov` table and the CMSG chain
through `host_proc_read_bytes` / `host_proc_write_bytes`. The fixed
kernel-scratch `KernelIovecWire` / `KernelMsghdrWire` / `KernelCmsghdrWire`
records that the host used to stage are retired and no longer appear in
`abi/snapshot.json`; the scatter/gather syscalls walk the caller's own iovec
table the same way.
Socket-address sizing is likewise generated as two distinct contracts.
The 128-byte `sockaddr_storage` bounds every generic input and output staging
region; the 110-byte `sockaddr_un` bounds family-specific AF_UNIX parsing.
Musl layout assertions bind those totals, the two-byte `sun_path` offset, and
the 108-byte path field to both native data models. The Unix socket registry
owns the canonical namespace key, while `SocketInfo` retains the bounded
original name supplied to `bind()`. This distinction matters for a relative
name in a deep current directory: canonicalization may produce a much longer
lookup key, but it must not enlarge the value returned by `getsockname()`.
An exact 108-byte non-NUL pathname can make Linux-compatible `getsockname()`
report 111 bytes after accounting for its appended terminator, which still
fits the generic 128-byte output region.

For `sendmsg`, the kernel decodes the caller's header, enforces `IOV_MAX`
before reading the table, and gathers every iovec in order into one
contiguous kernel-owned buffer bounded by `SSIZE_MAX` — a datagram must go
out in one piece, and the bound is the operation's own limit rather than a
transport's capacity. It then validates the aligned ancillary stream and the
receiver-reconstructibility of every requested `SCM_RIGHTS` description
before retaining any reference or publishing carrier bytes. Socket
descriptions are not reconstructible from a process-local socket snapshot, so
an ancillary batch containing one fails atomically with `EOPNOTSUPP`; Kandelo
does not pretend that a copied socket record is the original endpoint.

Header/table/control snapshots, decoded iovecs and control records, gathered
bytes and blocked vector-I/O requests own ordinary I/O admission credit.
Gather reads each guest range directly into its admitted final destination,
without another iovec-sized temporary allocation. Admission refusal precedes
backing I/O and leaves an existing queued message available for retry.

Nested `sendmsg.msg_name` accepts exactly the same 128-byte input maximum as
`sendto`; it cannot bypass that check by living inside `msghdr`.

For `recvmsg`, the kernel reserves at most 128 name bytes even when the
caller advertises a larger buffer, derives `SCM_RIGHTS` capacity from the
CALLER's `cmsghdr` size — 32 control bytes hold five descriptors for a wasm32
receiver and four for a wasm64 one — receives into one contiguous buffer, and
scatters the result across the caller's iovecs. It publishes `msg_namelen`,
`msg_controllen` and `msg_flags` only for a delivered message, including a
zero-length one: on EAGAIN the host parks a retry and calls again with the
same header, so zeroing `msg_controllen` would leave that retry with no
control capacity.

SCM_RIGHTS output uses a fixed 4 KiB stack window rather than allocating a
control-sized buffer after installing descriptors. It preserves caller-native
headers, little-endian fd values, alignment and zero padding across windows.
Control copyout failure cancels newly received descriptors; later result-header
copyout failure cancels the same installed prefix before returning an error.
A preceding payload/address copyout failure drops queued rights without
installing them. Cancellation releases OFD/backing ownership but is not a guest
`close`: it must not remove the receiver's existing process locks on that file.
An ordinary later close still performs normal POSIX process-lock removal.

Both retain what a retry must not re-read. A blocked `sendmsg` keeps its
in-flight descriptors in `BlockingRetryTarget::Sendmsg` and a retry uses
those, never a control buffer a peer thread may have changed meanwhile.

Guest process memory is a separate owner, not another spelling for kernel
scratch. `CentralizedKernelWorker.registerProcess` rejects the active kernel
`WebAssembly.Memory` object as a process memory before entering any export or
publishing a channel. This identity check keeps later process-memory ranges,
framebuffers, mappings, and worker transport outside the kernel-allocation
model even if an internal caller accidentally passes the wrong memory object.

Scalar reads and writes at most `CH_DATA_SIZE` use the main channel region.
Vector syscalls pass caller-native metadata to Rust, which copies and validates
the table once and performs one operation. Entropy reads use the bounded
cursor described above. Other vectors gather or stage under the I/O budget;
a vector is never split merely to fit scratch. This preserves pipe atomicity,
datagram boundaries, short reads, EOF, and operation-wide file-size limits.

Large scalar I/O uses the guest-address transport described above. Other
widened channel and path operations reserve
`crates/runtime-core/src/transfer.rs::TransferScratch`. Begin creates a fresh,
initialized Rust-owned allocation and returns a positive token. The
host reads the token's pointer and explicit capacity together, proves the
current-memory range, and copies under one synchronous lease. Execute changes
the reservation from `Reserved` to `Executing` before releasing the mutex and
entering exactly one kernel operation. A normal return, including an errno,
changes it to `Ready`; cancellation then drops the allocation. No pointer-only
execute path exists.

Canonical CWD and open-file-description path snapshots use the same allocation
owner with a deliberately different `Reserved`-state lifetime. The host first
tries its ordinary main region. `ERANGE` triggers a zero-capacity required-size
query, followed by an exact `TransferScratch` reservation when necessary.
`kernel_get_cwd`, `kernel_get_fd_path`, or `kernel_get_dirfd_path` then writes
the complete result while that token remains `Reserved`; the host detaches the
bytes, revokes the region, and cancels the token before leaving the same
synchronous kernel entry. No promise, callback, or second reservation can
overlap that snapshot. A positive short capacity writes nothing and returns
`ERANGE`; zero capacity never dereferences its pointer. The directory-only
export additionally returns `ENOTDIR` for a non-directory descriptor, so
relative `execveat` and shared-mapping lookup cannot join a path against an
ordinary file.

These returned canonical paths are not capped by `PATH_MAX`. That limit
constrains one caller-supplied pathname, not the absolute spelling produced by
resolving a short relative name from an already-deep CWD. Treating the
canonical output as a 4,096-byte object would either produce a false failure
or, worse, publish a prefix that names a different executable or mapping
backing. Host admission therefore requires all three complete-copy exports in
ABI 43 and retains only detached bytes across the later spawn, exec, or
mapping callback.

A host-import trap can prevent Rust from leaving `Executing`. Cancellation
must not free or reuse a region whose callback may have observed only a prefix,
so this state poisons the complete kernel generation. `KernelEntryGate`
serializes every export entry, revokes its lexical scope before running
detached callbacks, and discards queued ingress after a fatal latch. This is a
lifetime guarantee: later work cannot overwrite the reservation or publish a
channel completion against an uncertain Rust transition.

Shared-mapping publication preserves that same fatal signal before its
ordinary host rollback. A branded export failure must reach generation
containment without restoring guest bytes or adjusting published mapping
references; an ordinary host publication error still unwinds those changes.

Process-launch continuations are different from one synchronous kernel entry.
Compiling a child module, allocating process memory, or constructing a Worker
can yield to the host event loop. When a fork, `vfork`, `posix_spawn`, `exec`,
or pthread `clone` continuation resumes, an unrelated HTTP bridge or process
query may temporarily own the entry gate. Result-bearing lifecycle calls retry
only `KernelReentrantEntryError` on a later host turn. They do not translate
temporary serialization contention into a guest-visible launch failure, and
they do not retry ordinary lifecycle or Worker errors. Browser and Node hosts
share this rule. Generation-sensitive `exec` and pthread `clone` retries also
revalidate the exact host process generation before each PID-only kernel
operation, so an `exec` that reuses the PID cannot receive a stale
continuation's address-space or thread mutation. Child-launch paths use
monotonic task IDs or the expected process memory as their equivalent guard.

Host-owned process reaping follows the same immediate-entry rule after exact
generation detachment. A busy gate refuses before retaining a reap callback;
both hosts await a later-turn retry before recording job detachment. Rust
still verifies parent ownership and exited state, so a guest parent's wait
status remains available to that parent.

A prepared exec rechecks the old worker's exact memory registration and
still-pending exec syscall channel inside the commit entry. A cooperative
teardown can complete the channel while the registration still exists.
If that image was removed, replaced, or interrupted during asynchronous
preparation, the host cancels its target and returns `ESRCH` before Rust
commits. It preserves any transition already belonging to a successor.
Once replacement is registered, the discarded image's lease retires through
the same exact-generation ledger used by exit, termination, and destroy.
Overlapping cleanup paths therefore consume the lease once without removing
or reaping the replacement's persistent process ID.

NodeKernelHost and BrowserKernel expose an optional
`onProcessGenerationEvent` observer selected before initialization. Without an
observer, initialization leaves generation observation disabled and emits no
extra lifecycle messages. Subscribed observations contain copied, frozen scalar
data only. `realmId` distinguishes actual kernel-worker creations within one
host instance; `executionId` is the authenticated externref broker's process-
image ID within that realm. Neither is Rust's exec counter or memory allocator
identity, and neither authorizes cleanup. Old worker messages cannot acquire a
replacement realm's identity.

Admission, semantic exit and committed retirement are separate events. A
retirement event records the real lease disposition, registration disposition,
actual main/thread acknowledgments and any failure after the lease commit.
Cooperative guest-memory retirement requires `leaseDisposition: "quiescent"`,
acknowledged main/thread fences, `postCommitFailed: false`, and the exact admitted
identity. Forced or unobserved disposition and missing acknowledgments remain
distinct. The shared detach ledger publishes its completed tombstone before the
one-shot observation; callback failures cannot replay release. Observer throws
or rejected promises do not participate in lifecycle decisions.

These observations prove neither native worker closure nor garbage collection.
They cannot reconstruct an unpublished failed start or an observation lost on a
closed channel. Consumers must subscribe before launch, retain missing evidence
as missing, and independently check normal diagnostics and cleanup.

Each host process registration also captures Rust's full unsigned 64-bit exec
generation through `kernel_get_process_exec_generation`, using exactly eight
bytes of leased kernel scratch under the canonical entry. The host publishes
the complete registration only after that entry ends. Its generation field is
immutable; exec replaces the record, while fork and vfork read the child's own
generation. Thread-channel attachment compares the current Rust generation
against that record before changing channel or thread maps. A mismatch during
the exec commit window refuses attachment and retains the existing allocated-
task rollback. A missing getter or invalid result refuses registration without
publishing partial state. This identity check does not itself grant authority
to retire an old image or acknowledge physical graphics cleanup.

The login program disables password echo and flushes earlier input before
showing its password prompt. Input sent in response to that prompt therefore
is not discarded by a later terminal-mode change.

Positioned host-backed I/O uses required `host_pread` and `host_pwrite`
imports. Signed 64-bit offsets remain exact across TypeScript routing and are
split and reconstructed losslessly at the Wasm boundary; one positioned
operation leaves the shared open-file-description cursor unchanged. A backend
that cannot represent an offset exactly returns `EOVERFLOW` instead of
rounding it or emulating it with seek/read-or-write/seek.

Host-backed `O_APPEND` uses a separate exact-outcome contract. Rust passes the
complete payload and optional `RLIMIT_FSIZE` ceiling to `host_append`; the
backend owns EOF selection, clipping, mutation, and ending-position
observation as one serialized operation. `host_append_position` consumes the
matching one-shot ending offset, and Rust validates the written prefix and
derived start before publishing the cursor. Backends that cannot prove that
pair return `EOPNOTSUPP` before mutation. They do not infer ownership from a
later `stat`.

For `sendfile`, `copy_file_range`, and `splice` into such an append
destination, the source is staged without publishing its cursor or consuming
pipe bytes. Only the prefix reported by the append is committed. An append
rejection, file-size clip, or short write therefore cannot consume source data
that the destination did not publish.

A `posix_spawn` request is not staged through the host at all: the kernel
copies the caller's blob straight out of the caller's memory inside
`kernel_spawn_process`, bounded by the 8,417,320-byte whole-request ceiling.

Rust-lent host-import destinations are deliberately separate. Rust supplies a
pointer and capacity valid for that synchronous import, so
`checkedWasmImportMemoryRange` normalizes the raw wasm32/wasm64 import value
and `WasmPosixKernel.writeKernelBytes` checks that range and the producer's
intrinsic byte span without claiming it came from the scratch allocator.
A process-to-kernel read copies directly into this authenticated allocation
within the synchronous import. It retains neither an intermediate full-range
JavaScript snapshot nor a process-memory view after that call. The destination
still rechecks allocation capacity, memory identity and generation before its
one-use publication, including after memory growth during process lookup.
Full process snapshots for shared-mapping reconciliation use a Rust-owned
allocation whose length remains zero until that import reports exact full-copy
success. Only then does Rust expose its initialized bytes. Errors discard the
unpublished allocation, including any partially written prefix; unexpected
positive import results are errors. This avoids initializing a buffer before
the trusted host fills it, while retaining the same boundary synchronization,
alias ordering and snapshot comparisons. Other mapping backends retain the
safe initialized-slice implementation.

For file mappings, the Wasm backend first compares the live process range
against the existing initialized Rust snapshot through the synchronous
`host_proc_compare_bytes` import. The host validates both complete ranges,
rechecks the exact kernel Memory and generation after process lookup, and
keeps all read-only native authority inside that call. Exactly zero means
equal, one means different, and two means the optional comparator is
unavailable; unavailability never establishes equality. Shared-file
publication retains an equal snapshot without allocating a new full range;
changed bytes and unavailable comparisons use bounded page reads, advancing
the baseline only for completed merges. Callers requiring an independent
owned process snapshot retain their separately checked full-copy path.
Errors never publish a partial owned snapshot. The fixed read-only Wasm
helper imports the two existing memories,
allocates no linear memory, writes nothing, and never retains an Instance
or exported function beyond the synchronous borrow. Only compiled modules
and frozen scalar constructor descriptors are cached. Trusted constructor
sites record actual address width, sharing and maximum; unknown externally
supplied memory descriptors retain the owned-copy path. SIMD is preferred
when supported, with a scalar Wasm variant and finally owned-copy fallback.
Native instance churn, browser-memory and application performance validation
are required before accepting this experimental implementation. The normal
host build checks all32 fixed generated variants against their WAT template
and generator using the declared WABT tools. Regenerate with
`scripts/dev-shell.sh npm --prefix host run generate:snapshot-comparator`;
`check:snapshot-comparator` verifies without updating the checked-in bytes.
Each comparison is one observation: every mapping still participates
in the authoritative backing-refresh phase, including stale readers,
descriptor writes and earlier aliases of a later publisher, and a later
guest store remains detectable against the retained baseline. Changed
mappings pay an additional comparison. The one place an observation is
carried forward is the completion boundary of a syscall, described under
[Shared mapping coherence](#shared-mapping-coherence): there a comparison
the entry boundary already made is skipped when the kernel can prove it
would find the same answer.
Process memory,
framebuffers, and explicit shared-memory mappings keep their own ownership
models. A TypeScript-compiler-backed JavaScript/TypeScript repository audit
follows kernel-memory ownership through aliases, parameters, and returns and
reports raw views, writes, escapes, and allocator/reservation calls. Its exact
multiset allowlist names every necessary exception with a reason and fails if
an occurrence is added, duplicated, or removed. This keeps framebuffer,
process-memory, and shared-memory paths explicit without conflating their
ownership with kernel scratch. Because untyped JavaScript can erase a receiver
type, the audit also treats a zero-argument `.getMemory()` call in JavaScript
source as a potential reintroduction of the former raw kernel-memory accessor
and follows its result into aliases, helper parameters, views, and writes.
Same-named non-kernel APIs need an exact reviewed allowance. This narrow
backstop is not a claim of sound general JavaScript taint analysis.

The audit summarizes recursive device graphs only when every descendant
carries concrete non-kernel memory, buffer, view, or instance ownership. The
summary retains those owner tags without repeatedly cloning the whole graph.
Kernel evidence, allocator or reservation callables, constructors, and scratch
authority keep their detailed paths: any of those could produce a kernel
capability later. New kernel taint still merges through its exact field path
and prevents this summary. Allocator invocation and allocator return authority
are separate states. Calling a raw allocator returns a pointer, while a
callback that returns an allocator keeps that callable visible even through
higher-order wrappers and casts. Numeric pointer formatting therefore requires
no scratch-call exception. The audit retains its complete source inventory,
fixed-depth conservative fallback, and exact exception multiset.

The Rust dispatcher has a separate source-contract test for raw process
addresses. It rejects the former raw-channel-pointer macro, matches every
remaining `process_address!` use against its exact reviewed syscall context,
and also checks the total use count. Those sites represent guest virtual
addresses for memory-management, clone, futex, and related operations; they
are not authority to dereference kernel scratch. A new site, a removed site
paired with an unrelated replacement, or a reintroduced bare channel pointer
therefore requires an explicit review instead of passing a count-only
allowlist.

The former low-level `WasmPosixKernel.getMemory/getInstance` and
`CentralizedKernelWorker.getKernel/getKernelInstance` accessors are no longer
part of the supported host API. The public wrappers expose bounded queries
such as kernel-memory page count, not mutable `WebAssembly.Memory`, a raw
`WebAssembly.Instance`, or its export namespace. A module-private capability
gives only the dedicated kernel worker the exact gate and memory it owns; it is
not re-exported to embedders. This is an intentional host-API incompatibility:
downstream consumers of the former raw accessors must migrate to an
ownership-specific bounded operation. The compiler-backed audit retains the
old method spellings as fail-closed regression seeds so reintroducing an
unreviewed raw accessor becomes a contract failure.

Current host-adapter admission requires `kernel_set_cwd`,
`kernel_get_cwd`, `kernel_get_fd_path`, `kernel_get_dirfd_path`,
`kernel_process_metadata_begin`, `kernel_process_metadata_stage`,
`kernel_process_metadata_commit`, and `kernel_process_metadata_cancel`.
Initial cwd and process argv/environment therefore cannot silently fall back
to an older pointer-only aggregate setter, clear-then-push sequence, or no-op
after the runtime has negotiated the capacity-owned scratch contract. One
positive metadata token stages a complete argv/environment pair in Rust-owned
vectors while the live pair remains unchanged. The host supplies both vectors
or neither; it rejects a partial replacement before entering the kernel so the
aggregate `ARG_MAX` proof can never omit preserved live bytes. A failed stage
makes the token uncommittable, and the host cancels every uncommitted token in
a `finally` path. Commit performs no fallible allocation or host import while
it swaps both vectors, so observers see either the old pair or the complete
replacement, never a staged prefix. Relative spawn/exec and mapping resolution
likewise cannot fall back to a fixed or truncating canonical-path query.

System V control operations use the same capacity-bearing main region, but
their wire sizes also depend on the caller. The required structure-size exports
select musl's target structure from the process pointer width:

| Structure | wasm32 time64 | wasm64 LP64 |
|---|---:|---:|
| `msqid_ds` | 96 bytes | 120 bytes |
| `semid_ds` | 72 bytes | 88 bytes |
| `shmid_ds` | 88 bytes | 112 bytes |

The kernel reads and writes these structures in the caller's memory itself,
through `host_proc_read_bytes` / `host_proc_write_bytes`, and takes the caller's
pointer width from the process's registered width (see "Opaque syscall
records"). The kernel Wasm's own width is not a valid substitute because one
kernel may serve both guest widths.

The arguments are declared `SyscallArgSize::KernelDereferenced`, which is what
makes that possible: the host copies nothing and passes the raw guest address
through. No static size rule could describe them, because `msgctl`'s buffer is
an input for `IPC_SET` and an output for `IPC_STAT`, and `semctl`'s fourth
argument is a `union semun` whose GETALL/SETALL form is an `unsigned short`
array sized by the set's own `nsems` — a fact that appears nowhere in the
syscall arguments.

There is still no `IPC_STAT` sizing fallback for semaphore arrays, and the
reason is unchanged: a process may have permission to write a semaphore set
without permission to read its metadata, so sizing the array through IPC_STAT
would impose a read permission POSIX does not require. The kernel
sizes the array from the set's own `nsems` under the requested command's own
permission check instead. The four ABI 43 sizing exports
(`kernel_msqid_ds_bytes`, `kernel_semid_ds_bytes`, `kernel_shmid_ds_bytes`,
`kernel_semctl_array_bytes`) answered a question the host no longer asks and
are gone, as is `kernel_mq_descriptor_msgsize`.

Other caller-native records use the generated
`SyscallArgSize::ProcessLayout` descriptor. The guest's record encoder copies
exactly the size its own data model selects from that descriptor, and the
kernel parses it using the process's registered pointer width:

| Record | wasm32 | wasm64 |
|---|---:|---:|
| `stack_t` | 12 bytes | 24 bytes |
| kernel-facing `itimerval` | 16 bytes | 32 bytes |
| `mq_attr` | 32 bytes | 64 bytes |
| `sigevent` | 64 bytes | 64 bytes |
| `statfs` | 88 bytes | 120 bytes |
| `sysinfo` | 312 bytes | 368 bytes |
| `siginfo_t` for `rt_sigqueueinfo` | 128 bytes | 128 bytes |

The timer distinction is intentional: wasm32 musl translates its public
time64 `itimerval` to four native `long` values before entering the kernel.
Rust parses or serializes each complete caller-native record into a
capacity-bounded scratch slice and initializes padding and reserved bytes.
The kernel Wasm's own pointer width is never used to infer the process layout.
The generated fixed-size descriptors separately carry `stat` (112 bytes) and
`sched_param` (48 bytes); those two records do not use width selection.

`setsockopt` carries the same independent caller-width fact for native IPv4
multicast group records. `group_req` is 132 bytes with its group at offset 4
on wasm32 and 136 bytes with the group at offset 8 on wasm64.
`group_source_req` is 260/264 bytes with its source address at offset 132/136.
The kernel selects these generated layouts from the calling process's
registered pointer width, which is only ever 4 or 8; the sixth channel slot
is the caller's (always-zero) argument and is not read as a width. `optlen` is merely a
caller byte extent, and padding is caller data; neither may be used to guess
the process data model. The public five-argument `kernel_setsockopt` export
keeps its signature and uses the kernel's native width for direct calls, while
the channel path uses the calling process's width.

Process enumeration uses a separate complete-output rule on the fixed main
region. `kernel_enum_procs` first computes the entire snapshot with checked
arithmetic: one four-byte count, one exact packed 36-byte header per live
process, and the variable `comm` and command-line bytes. The packed header is
not a native `repr(C)` structure (which would be 40 bytes after alignment);
`wasm_posix_shared::process_snapshot_wire` owns every offset and generates the
TypeScript consumer plus ABI snapshot evidence. If the complete total exceeds
the supplied capacity Rust returns `ENOSPC` before touching the destination.
On success Rust preflights each complete header-plus-payload record and creates
only the exact required output slice. The host rejects an over-reported byte
count or any malformed count, truncated record, unsafe numeric field, or
trailing byte before returning a process list. Total Wasm memory beyond the
supplied allocation is irrelevant, and neither a short buffer nor a malformed
later record exposes a partial list.

### Kernel heap lifetime

The Rust kernel uses a reclaiming `dlmalloc` heap inside its own Wasm linear
memory. Closing a pipe, reaping a process, replacing an image, or dropping
temporary fork serialization state therefore returns that allocation to the
kernel heap for reuse. This is required for ordinary long-running workloads:
a monotonic allocator would make total historical syscall activity determine
whether a later allocation succeeds.

WebAssembly linear memory cannot shrink. Freeing a kernel allocation makes its
chunk reusable, but the kernel's visible page count remains at its high-water
mark. `NodeKernelHost.getKernelMemoryPages()` and
`BrowserKernel.getKernelMemoryPages()` expose that page count for diagnostics
and lifetime tests; it is not guest process memory. The allocator is protected
by an internal lock even though the architecture serializes kernel dispatch in
one dedicated worker, preserving allocator integrity if dispatch concurrency
changes later.

### Advisory file locks

Advisory lock state and semantics live entirely in the Rust kernel. The
machine-wide `ProcessTable` owns one `AdvisoryLockManager`; neither a process
nor the TypeScript host owns a second lock table. The manager starts empty and
retains one high-water `Vec<LockRecord>` sorted by file identity and range.
Binary search selects the contiguous records for a file before range scanning,
so lookup is `O(log n + k)` for `k` records on that file rather than a scan of
unrelated files. The vector grows geometrically, never shrinks, and is bounded
at 4096 normalized records so adversarial lock churn cannot retain unbounded
kernel heap capacity.

Each host-backed regular file is identified by the exact `(st_dev, st_ino)`
returned by `host_fstat` on its live open handle. The open file description
caches that identity; remembered pathnames and pathname hashes are never lock
identity. `VirtualPlatformIO` qualifies device IDs by backend object and
backend-local device, so mounting the same backend object twice preserves
aliases while different backend objects cannot collide. Node obtains device
and inode values from bigint-native stat calls. In-kernel memfds, procfs
regular objects, and read-only synthetic regular files use explicit tagged
kernel-object identities; none derive identity from a pathname hash.

Process locks use the PID owner required by POSIX. OFD locks and `flock()` use
a kernel-global, monotonically allocated open-file-description ID: independent
opens differ, while `dup`, `fork`, and `exec` preserve the ID. `flock()` keeps
Linux-observable OFD-style lifetime in its own namespace, independent of POSIX
and OFD byte-range records. Process locks are not inherited by `fork`; they
survive `exec` under the same PID, except that closing a `FD_CLOEXEC`
descriptor applies the normal close rule. A close removes all process locks
held by that PID on the file; an OFD lock remains until the last machine-wide
reference to its open file description closes. Range
normalization, replacement, splitting, coalescing, conflict selection, and
capacity checks all happen in Rust. Conflicts are reported as `EAGAIN` before
capacity is considered; a mutation that would exceed the record limit or
cannot reserve its final capacity returns `ENOLCK` without partial state.

For a supported `SCM_RIGHTS` description, the queue entry retains the source
description's `OfdId`, `FileId`, and a live reconstructible backing reference.
Transfer validation is repeated before retain and before receiver
installation; stale, non-owning, structurally incomplete, socket, epoll, and
other process-owned descriptions fail with `EOPNOTSUPP` instead of becoming a
lossy snapshot. In particular, a batch containing a socket fails before its
carrier data or rights become visible. Supporting socket transfer requires one
authoritative machine-wide socket backing and is not approximated here with a
copied process-local record.

A valid queued reference participates in final-reference checks even after the
sender closes its descriptor. Successful receipt transfers that retained
reference into the receiver without changing lock ownership; a discarded
message or failed receiver fd allocation releases it and removes
OFD/`flock()` records only if it was the true final reference. Destructors
enqueue fixed cleanup metadata into pre-reserved, high-water storage, and
cleanup runs after pipe-table borrows end. The host schedules the syscall but
never stores or examines lock state. Each process keeps its descriptor and OFD
table shell, but mutable offset, status flags, and async owner live in an
exactly owned `Rc<Cell>` state shared across fork, vfork, spawn, and supported
`SCM_RIGHTS`. A queued descriptor keeps that same state live, so receipt sees
mutations made after send rather than a frozen scalar snapshot.

On an AF_UNIX stream, retained rights are associated with absolute byte ranges
in the stream rather than a separate first-in/first-out side queue. A receive
cannot observe a descriptor before it reaches that record's carrier bytes, and
`MSG_WAITALL` stops at an ancillary boundary instead of consuming bytes beyond
the rights it can return. Ordinary `read()` discards rights only when it
consumes their carrier range. `MSG_PEEK` fallibly duplicates the retained
references without consuming either bytes or rights, so a short control buffer
can report `MSG_CTRUNC` repeatedly and a later full receive still obtains the
descriptors.

An AF_UNIX datagram stores payload, source address, and retained rights in one
queue entry. Publication is atomic: a full queue or failed descriptor retain
publishes neither bytes nor rights. Zero-length datagrams remain real messages,
so `recvmsg()` with no iovecs can consume one and receive its control records;
ordinary `read(fd, ..., 0)` remains a no-op and cannot consume it. Addressed
and connected same-process AF_UNIX datagram sends use this same ownership
path. Cross-process AF_UNIX datagram routing remains unsupported as documented
in the networking section.

ABI 40 removes the required `host_fcntl_lock` import and the public
`SharedLockTable` host-package export. This is an intentional host API break:
embedders must not register or manipulate lock storage. The unchanged guest
`fcntl`, OFD-lock, and `flock` syscall surfaces now reach the Rust manager
directly, which also lets a native Wasm host use the same implementation
without a lock-specific JavaScript binding.

Host advisory-lock marshalling retains an owned 32-byte request snapshot:
blocking retries must not observe later guest writes or memory growth. Only
successful `F_GETLK`, `F_GETLK64` and `F_OFD_GETLK` calls copy a result back;
setters consume input only. Signal termination and caught-signal dequeue
precede result publication and retry scheduling.

One lease-bound scratch view writes the request and reads its result. The
wrapper checks lease ownership on every access and refreshes its private
native view after kernel memory growth. It is created within each request's
lease and revoked with that lease; it is never cached on a channel or shared
between requests. A second result wrapper would duplicate allocation without
adding a memory-growth or lifetime check.

### Cooperative process-runtime interrupts

A process module may import
`env.__wasm_posix_vm_interrupt_after(timed_out_ptr, vm_interrupt_ptr, seconds)`
to request a cooperative runtime deadline. This import is intended for
language runtimes that already poll an interrupt flag at VM safepoints; it is
not a substitute for POSIX signal delivery or a general program-specific
kernel hook.

The process worker forwards each arm or cancellation request to its host's
dedicated kernel worker. The kernel worker owns the JavaScript timer because a
process worker executing a CPU-bound Wasm loop cannot service its own event
loop. At the monotonic deadline the host sets each flag byte with an atomic
store in the process's shared memory. Timer entries retain the exact
process-generation object as well as the PID, so exec or exit cannot redirect
a stale callback into a replacement process image. Deadlines beyond
JavaScript's signed 32-bit timer range are scheduled in bounded chunks.

The imported function and its pointer-width-specific signature are part of
the guest/host ABI. A package that starts importing it must raise its kernel
ABI floor in the same ABI reconciliation that versions and snapshots the new
surface.

Host-runtime failure diagnostics are kept separate from guest file descriptor
2. Worker traps, protocol failures, failed process or thread transitions, and
GL emulation the host could not apply to a guest draw (the draw still runs
with WebGL's behavior; `host/src/webgl/diagnostics.ts`) produce typed
`host_diagnostic` messages; `NodeKernelHost` and `BrowserKernel`
expose them through `onHostDiagnostic`. An ordinary process exit, including a
nonzero exit used as POSIX control flow, is reported only through its exit
status and is not a host warning. Node records actual host diagnostics on the
embedding process's console, while the browser live-demo consumer records them
in dmesg. Neither path appends host diagnostics to the program's stderr byte
stream, so test harnesses and applications observe only bytes the guest
actually wrote.

### 3. Glue Layer (C)

**Location**: `libc/glue/`

Compiled into every user program. Three main files:

| File | Purpose |
|------|---------|
| `channel_syscall.c` | Channel-based syscall dispatcher. Writes syscall number + args to SharedArrayBuffer, notifies kernel via `Atomics.store` + `Atomics.notify`, waits for response via `Atomics.wait`. Also handles fork (`wasm-fork-instrument` save/restore), clone (thread setup), exec, and signal delivery. |
| `compiler_rt.c` | Compiler runtime: soft-float (`__floatditf`, `__fixunstfdi`, etc.) and 64-bit builtins needed by musl on wasm32. |
| `dlopen.c` | Dynamic loading glue for `dlopen`/`dlsym` via host. |

## Syscall Channel Protocol

Each process has a dedicated channel region in its SharedArrayBuffer memory. The channel is placed in a host-reserved control slab immediately before the guest-managed brk/mmap region, not at the maximum memory address. This lets a process start with a small shared `WebAssembly.Memory` while keeping the channel address stable as guest brk/mmap activity grows memory on demand.

JavaScript-generated channel requests share `waitForChannelCompletion` in
`host/src/channel-completion-wait.ts`. It borrows the caller's status view,
re-enters the native wait after notifications while the status remains pending,
and preserves native failures. Each caller still owns request publication,
result interpretation, signal handling and exit behavior. These waits retain
their unbounded policy; libc's separate bounded wait and heap safepoint remain
unchanged. This shared routine supplies no execution hold or proof of unchanged
process memory and does not omit shared-mapping synchronization.

### Channel Layout

```
Offset  Size   Field
0       4      status (Atomics.wait/notify target)
4       4      syscall_number
8       48     arguments (6 × i64)
56      8      return_value (i64)
64      4      errno_value (i32)
68      4      request_flags (u32; cancellation and signal-delivery authority)
72      65536  data_buffer (for path strings, read/write buffers, etc.)
```

Total: 65,608 bytes (header 72 bytes + data buffer 65,536 bytes).

Both wasm32 and wasm64 write six 64-bit argument slots. On wasm32, musl's
public variadic `syscall()` entry point still reads 32-bit `long` arguments,
because that is the C calling convention its callers use. The non-variadic
`__syscallN` and cancellation-point `__syscall_cp` paths widen values to 64
bits before calling the glue layer so offsets and lengths are not truncated.
Both paths overwrite `request_flags` before publishing the atomic status.
Plain calls write zero; cancellation-point calls use generated flag constants.
The host captures and clears the field with the request snapshot.

Bits 0 and 1 of `request_flags` identify cancellation points and authorize a
cancellation wake, respectively. A wake is valid only when both bits are set.
Bit 2, `REQUEST_FLAG_DEFER_SIGNAL_DELIVERY`, identifies a completion consumed
by process-worker JavaScript instead of libc's post-syscall signal trampoline.
The kernel leaves caught signals pending on those completions. Fork, clone,
continuation allocation/cleanup, and staged-loader VFS/memory requests set the
bit and clear it before returning control to guest code. Libc then uses an
ordinary side-effect-free `getpid` syscall as the signal-delivery checkpoint
after the owning import returns. Ordinary guest syscalls clear the flags word.
Bit 3, `REQUEST_FLAG_OPAQUE_RECORD`, says the data buffer begins with a
self-describing syscall record (next section) rather than raw scratch.

The flags word is guest-written, so the host validates it as untrusted input.
An unknown bit, the cancellation-wake bit without the cancellation-point bit,
or bit 3 on a syscall that must keep raw arguments
(`crates/shared/src/host_raw_syscalls.rs`) is a malformed request: the host
completes that one request with `EINVAL` and dispatches nothing. It is never a
reason to stop the kernel worker, because every process shares it.

### Status Values

| Value | Name | Meaning |
|-------|------|---------|
| 0 | IDLE | Channel is idle |
| 1 | PENDING | Process has written a syscall, kernel should handle it |
| 2 | COMPLETE | Kernel has written the result, process can read it |
| 3 | ERROR | Kernel has written an error result |
| 4 | TEARDOWN | The thread's image is being abandoned; the glue traps instead of returning |

`TEARDOWN` is not a syscall outcome. The host publishes it, with an
`Atomics.notify`, to unwind a guest thread parked in the channel wait without
letting it resume an image that is being replaced or rolled back (an
abandoned `execve`, a fork-replay teardown, a `posix_spawn` rollback). The glue
traps as soon as it observes the value and never reads `return_value` or
`errno_value`.

A blocked syscall is not a status value either: the kernel answers it with
`EAGAIN` and the host parks the channel (see "Blocking Syscalls and Retry").

### Syscall Flow

```
Process Worker                          Kernel Worker (host)
─────────────                          ────────────────────
1. Write syscall_number + args + request_flags
   to channel
2. Atomics.store(status, SYSCALL_READY)
3. Atomics.notify(status)
4. Atomics.wait(status, SYSCALL_READY)
   ─── blocks ───                      5. Atomics.waitAsync detects change
                                        6. Read channel: syscall + args;
                                           capture and clear request_flags
                                        7. Call kernel_handle_channel(offset,
                                                                      capacity, pid,
                                                                      retry_token=0)
                                           (kernel_handle_channel_record(offset,
                                           capacity, pid) for a request with
                                           REQUEST_FLAG_OPAQUE_RECORD)
                                        8. Kernel reads args from process memory
                                        9. Kernel executes syscall logic
                                       10. Kernel writes return_value + errno
                                       11. Atomics.store(status, RESULT_READY)
                                       12. Atomics.notify(status)
13. Atomics.wait returns
14. Read return_value + errno
15. Return to caller
```

Step 4 is a bounded wait on JavaScriptCore, a workaround for a suspected
engine behavior (not a confirmed WebKit defect). When it times out with the
request still pending, the glue calls the host import
`kernel.kernel_heap_safepoint`, which allocates from JavaScript so the
worker's VM can finish a garbage collection that is suspected to have been
handed to the blocked thread, and waits again on the same request. The host
answers V8 and SpiderMonkey with an unbounded wait, so there the step is a
single wait. The program observes the same result either way. See
[the browser boundary](browser-support.md#javascriptcore-garbage-collection-and-blocked-workers).

Steps 10–15 normally include caught-signal publication and libc handler
dispatch. A request marked `REQUEST_FLAG_DEFER_SIGNAL_DELIVERY` deliberately
omits that publication because JavaScript owns its completion and has no
signal-handler trampoline. The next explicit guest checkpoint performs the
same delivery only after the host import has returned; this avoids both signal
loss and a reentrant host-to-Wasm callback.

### Opaque syscall records

The host does not interpret a syscall's pointer arguments. For every
non-blocking syscall, the guest's own libc glue (`libc/glue/channel_syscall.c`)
marshals the call into one bounded, self-describing record at the start of the
data buffer and sets `REQUEST_FLAG_OPAQUE_RECORD`. The record format is defined
once, in `crates/shared/src/channel_record.rs` (record ABI v1): a fixed header
(magic, record ABI, syscall number, span count, the record's total length, the
six scalar argument words) followed by span descriptors, each naming an
argument index, a direction (in, out, in/out) and a byte range inside the
record. The length is the one field the host reads: it copies exactly that
many bytes into kernel scratch and back, because moving the whole 64 KiB data
buffer each way made every record syscall several times its own cost. The
kernel decodes only those bytes and validates every rewritten argument against
the record (plus zeroed fixed `select` slots), never the whole scratch
allocation, since the bytes past the record belong to earlier requests. The glue learns each
syscall's pointer layout from `bits/kandelo_syscall_marshal.h`, which
`cargo xtask dump-abi` generates from
`wasm_posix_shared::host_abi::SYSCALL_ARG_DESCRIPTORS` and the ioctl contract,
so C and Rust read one table. Bespoke families whose layout depends on another
argument (`ioctl` by request, `fcntl` locks, `prctl` names, `epoll_wait`'s
event array, `select`/`pselect6`) are marshalled by small hand-written cases
in the same file.

The host hands a flagged request to `kernel_handle_channel_record` instead of
`kernel_handle_channel`. Both run `handle_owned_channel_allocation`; the entry
point tells it which transport the guest chose, and only the record transport
decodes a record, with the bounds-checked decoder in
`crates/runtime-core/src/channel_record_decode.rs`. It lays each span back
into the scratch layout the existing validators accept, dispatches, and copies
out/in-out spans back to the caller's addresses. Nothing falls back to
guessing: a missing record, a record that does not decode, a record whose
syscall number differs from the header's, and a record for a host-raw syscall
each complete the request with `EINVAL` without dispatching anything. The raw
transport never looks for a record. Its data buffer holds whatever the host
staged (a `write` payload, a path) or whatever an earlier request left in the
reused kernel scratch, and either can begin with the record magic; deciding
from those bytes would let ordinary user data choose which syscall runs.

Two classes of call stay on the raw-argument path, and
`crates/shared/src/host_raw_syscalls.rs` is the authoritative list:
syscalls the host itself intercepts (fork, exec, thread creation, and similar
lifecycle calls) and syscalls that can block and are retried by the host
(`read`, `poll`, `sigsuspend`, `pause`, `getaddrinfo` while a backend's
asynchronous DNS lookup is pending, ...), whose retry snapshot is built from
the raw arguments.

Some arguments cannot be described by a static size rule at all: a
`struct msghdr` that leads to an iovec table and a CMSG chain, the
scatter/gather iovec table of `writev`/`readv`/`preadv`/`pwritev`, and the
SysV IPC and POSIX message-queue buffers whose direction and size depend on
the command. Those arguments are declared
`SyscallArgSize::KernelDereferenced`. The record carries only the caller's raw
guest address in its scalar slot, and the kernel reads and writes the caller's
memory itself through `host_proc_read_bytes` / `host_proc_write_bytes`
(`crates/runtime-core/src/guest_ptr.rs`, `msghdr.rs`, `ipc_wire.rs`), in the
caller's data model.

**The caller's data model is per-process kernel state.** One kernel instance
serves wasm32 and wasm64 processes at once, so the kernel cannot use its own
compilation target to size a caller-native structure. `Process` carries
`pointer_width`. The host sets it with `kernel_set_process_pointer_width`
whenever it registers an address space it instantiated (process creation and
the image an `exec` installs), a `fork` child inherits it through the fork
state record, and the dispatcher reads it once per syscall. No channel
argument slot carries it: slot 5 belongs to the caller, which is what gives
`preadv2`/`pwritev2` their `flags` argument (`RWF_NOWAIT` is implemented;
every other `RWF_*` bit is refused with `EOPNOTSUPP`).

### Blocking Syscalls and Retry

Some syscalls (read from an empty pipe, accept on a socket, or poll with a
timeout) cannot complete immediately. The process worker remains blocked in
`Atomics.wait` while the host parks and wakes its pending channel through
`Atomics.waitAsync`.

The retry boundary also owns caught-signal delivery. Once Rust dequeues a
caught signal into `CH_SIG`, that channel is the signal record's sole owner
until libc runs the handler and clears it. If the syscall would otherwise
remain blocked, the host captures and releases its exact retry authority, then
completes the channel with `EINTR` before it can park again. Public nonblocking
`EAGAIN` outcomes remain `EAGAIN`. After the handler, libc resubmits only its
reviewed zero-progress `SA_RESTART` allowlist, including `accept`, `accept4`,
and `ppoll`. POSIX does not give `ppoll` the `pselect`
restart-versus-`EINTR` exception, so it remains on that list; Kandelo
deliberately selects `EINTR` for `pselect`, whose `SA_RESTART` outcome POSIX
makes implementation-defined. Other timeout-bearing operations remain out
when a new submission would reset their deadline. The shared
`CentralizedKernelWorker` state machine provides the same behavior in Node.js
and browser hosts.

A syscall can also end its own process. When a write raises `SIGPIPE` or
`SIGXFSZ`, Rust applies the signal's default action before the syscall
returns. That includes a blocked pipe write retried after the last reader
closed. The process is then already an `Exited` zombie when the host reads
the result. Every host path that runs such a syscall checks for that signal
death first and finishes the termination before it enters the kernel again:
the generic channel path and its retry replay, vectored and large transfers,
and `sendmsg`. `kernel_dequeue_signal` is defined only for live tasks and
rejects an exited one with `ESRCH`, and the host treats that rejection as a
fatal protocol failure. A path that skips the check therefore turns one
process's `SIGPIPE` into the death of the whole kernel instance. A pending
signal that a wait's mask unblocks (`ppoll`, `pselect`, `epoll_pwait`) takes
a different route: the host's dequeue applies the default action itself and
returns 0, and the check that follows every dequeue finishes the
termination.

For a signal-mask-swapping `ppoll` or `pselect`, each TID owns a LIFO stack of
wait contexts. Each context records both the caller's saved mask and the
replacement mask. An active frame accepts repeated kernel attempts. Once a
signal interrupts it, reuse additionally requires the current caught-handler
depth to have fallen below the handler depth recorded by that frame. A wait
entered by a catcher is therefore distinct from the interrupted outer wait
even if the catcher explicitly restores the replacement mask and reuses
identical syscall arguments. The signal record restores the mask current at
delivery, so a restarted `ppoll` keeps its replacement mask continuously
installed between attempts. Terminal success restores the top context in the
normal syscall path; final `EINTR` uses the existing exact-task host-wait
cancellation after the catcher returns. That cancellation also finalizes
`sigsuspend` and `pause` after their catcher.

The Wasm setjmp runtime records caught-handler depth in every jump environment.
Both `longjmp` and `siglongjmp` first retire every abandoned handler and its
paired wait context through the existing `rt_sigreturn` and exact-task
cancellation operations. `siglongjmp` then applies the jump environment's
saved mask when requested; an application using `longjmp` from a catcher must
restore its signal mask as POSIX requires. An ordinary jump outside a catcher
has no handler context to retire. A finite restarted `ppoll`
keeps its absolute deadline in the libc call frame rather than host channel
state. Nested calls and later same-argument calls therefore have independent
deadlines, while catcher time is still charged to the interrupted call. The
internal timestamp request defers caught-signal publication so a signal
already pending at ppoll entry still interrupts ppoll itself.

For a represented retry, the initial call uses token zero. Before returning
`EAGAIN`, Rust pins any exact target required by that operation. The host
detaches the complete request, queries the authoritative token, and either
completes a nonblocking call or parks the immutable snapshot. A later wake
rebuilds scratch from that snapshot and calls the kernel with the same token;
it does not reread caller memory or follow a reused fd. Terminal completion or
cancellation consumes the token before the host drops its snapshot.

This mechanism is critical: asynchronous scheduling never owns a live scratch
view, while Rust retains the resource identity and lifetime needed by the next
synchronous entry.

Rust serializes readiness and lifecycle changes through one packed wake-event
stream. `crates/shared::wakeup_event_wire` owns its five-byte record layout and
every reason bit; generated bindings give the shared Node/browser host the
same offsets and values. The host owns a complete copied batch before acting
on any event, because process stop/continue handling can synchronously reenter
kernel operations that reuse scratch. The same generated ABI surface owns the
`poll` and `epoll` event bits and `fd_set` sizing used by host-side readiness
marshalling, so the host does not restate those values.

For pipe-readable and pipe-writable records, the host first retries `poll()`
and `ppoll()` channels whose captured kernel pipe index matches the event,
with or without a temporary signal mask. The broad fallback, which runs on
the next worker turn, covers wait classes without an exact pipe identity,
including `select()` and `pselect6()`. Host-originated pipe bridge
notifications use the same target-before-fallback order in the shared
Node.js/browser runtime.

No readiness wake is delayed because the waiter swapped its signal mask.
POSIX requires `pselect()` and `ppoll()` to install the mask and wait as one
atomic step, so a signal the mask unblocks that is pending or generated while
the call is blocked interrupts it with `EINTR`. It does not require a signal
generated after a descriptor became ready to win over that descriptor: the
call may return the ready descriptor and restore the caller's mask, and the
signal then stays pending until the caller unblocks it. The kernel keeps the
temporary mask installed for as long as the wait is parked, and generating a
signal retries parked waits immediately, so no signal can be lost between the
swap and the wait. The host used to hold masked waits back for 50 ms after
each readiness event so that a peer's "write, then kill" would be observed as
`EINTR`; that ordering is unspecified, and the delay cost an interactive shell
waiting in a masked `pselect6()` up to 50 ms per keystroke.

Finite `poll()`/`ppoll()` and `select()`/`pselect6()` waits retain one absolute
deadline from their first attempt. Targeted readiness events, broad wakeups,
and safety retries use the remaining duration instead of restarting the
caller's timeout. Except for descriptor-free `select()` used only as a sleep,
expiry performs one zero-time kernel pass. That pass makes the final readiness
decision, clears readiness outputs, and restores any temporary `ppoll()` or
`pselect6()` signal mask. The host rebuilds the pass from its immutable request
snapshot; it does not overwrite the caller's original timeout or arguments.

Both select syscalls copy only the word-rounded `nfds` extent of each guest
bitmap. The public libc `fd_set` stays at 1024 bits. Host-adapter version 8
admits wider, eight-byte-aligned kernel slots, using the existing token-owned
channel reservation when the full layout exceeds the fixed mailbox. A wide
retry retains only the supplied bitmap bytes under the host's shared retry
bitmap budget. Closing a descriptor leaves subsequent checks against the
current descriptor table. A failed check publishes no bitmap changes.

`F_SETLKW` uses the same parking mechanism with a narrower wake contract. A
conflict returns the internal retry result, and the host parks only that lock
request. Unlock, conversion, close, exit, and other Rust-side changes that may
unblock a waiter publish an advisory-lock event through the kernel wake stream;
the host only reschedules parked `F_SETLKW` channels and never reads lock state.
A short retry timer remains a scheduling safety net. `ENOLCK` is a completed
guest-visible failure, not a retry result. Native runtimes can consume the same
generic wake event without implementing advisory-lock storage.

**Epoll parks in the kernel.** Rust pins the epoll description, keeps the
monotonic deadline and optional mask, and writes events in the caller's memory.
The host delivers its timer and publishes the completion. See the
[epoll contract](epoll.md).

**Host-retried finite waits keep one kernel-owned deadline across retries.** Each retry re-enters the handler (`handleBlockingRetry`, `handleSelect`, `handlePselect6`) from scratch, so a handler that recomputed `deadline = now + timeout` on every wake would never time out on a busy system — broad wakes arrive every ~10 ms and each one used to push the deadline out again. The deadline is kernel state on `CLOCK_MONOTONIC` (`crates/runtime-core/src/wait_queue.rs`): the first time a call is known to block, the host opens a wait with `kernel_wait_deadline_open(pid, tid, kind, timeout_ms)` and keeps only the returned handle on the channel (`ChannelInfo.waitHandle`); every re-entry asks `kernel_wait_deadline_remaining_ns`, and `clearReadinessWait` closes the handle when the call completes or is abandoned. A handle is an execution generation and is never reused, so a timer armed before an `exec` cannot complete a request issued after it. Because the clock is monotonic, a wall-clock step (an NTP correction, a DST change, a user setting the date) no longer moves pending timeouts. A call that finds its descriptor ready, fails, or is non-blocking never opens a deadline. The host still owns the park itself — the timer and the wake routing — and refuses to boot a kernel that lacks the deadline exports rather than falling back to wall-clock arithmetic.

**epoll interests and delivery state belong to open file descriptions.**
Instances live in the kernel-global backing table. Interests use Linux's
`(registered fd, OFD identity)` key and carry notification candidates and
one-shot disablement. Backing mutations publish candidates independently of
the host wake buffer; delivery rechecks actual readiness, consumes edges and
one-shot state, and rotates bounded batches. Nested epoll peeks do not consume
child events; ctl rejects cycles and excessive nesting. A final target OFD
release removes its interests. A caller that closed its target alias can
still observe that description while a sibling process holds it.

A parked wait owns the exact epoll description and a unique kernel token,
so fd reuse and late retirement after exec cannot redirect or cancel another
wait. The shared Node/browser host retains only this token, the signal scope
and the deadline; it keeps no interest-list mirror. A reverse source index
routes mutations to bounded, coalesced candidate queues, and nested callbacks
follow only affected parent relationships. Indexed callbacks reaching a
sleeping instance issue the existing coalesced broad wake, including concurrent
registration into an empty set. Parking no longer clones/resolves the interest
list for pipe/accept hints. Sampling-dependent providers retain the existing
bounded yielding retry. Host network notification counters,
signal queue generations, and the independent PCM consumer clock retain
activity that happens between attempts. See the [epoll matrix](epoll.md) for
interfaces, event bits, ownership details and explicit compatibility limits.

The epoll safety timer can ask `kernel_epoll_wait_retry_state(pid, tid, token,
deadline_handle)` whether that exact retained invocation is still blocked.
Only the value `1` permits rearming the unchanged timer without replaying the
syscall. The query checks the live task, pending signals, exact lease and finite
deadline, and evaluates supported local readiness without consuming events,
edge candidates, one-shot state, the batch cursor or the temporary signal mask.
Unknown sources, readiness errors, expired deadlines and stale identities force
the normal retry. The host also requires the original process registration,
request and mailbox scalars, and refuses this shortcut for pending cancellation
or stopped/resuming tasks. A missing optional probe export uses normal replay.
Targeted and broad notifications retain their existing full retry path.

This is an internal observation of an already-blocked call, not another guest
syscall boundary or a result publication. The initial call and every actual
completion retain full shared-mapping and imported-buffer synchronization.
Sibling tasks and other processes still publish at their own real boundaries;
the probe assumes neither writer quiescence nor a dirty-store epoch. The host
still owns the park and its 10 ms safety timer. Moving epoll into the kernel-owned
wait queue requires complete source, lifecycle and copyout integration; this
probe does not claim that migration or an application performance gain.

**Timer and eventfd readiness reach host-owned waits through the kernel
timer and the broad retry.** A timerfd expiry and an eventfd write change
readiness with no pipe or listener token for a targeted wake, and the epoll,
`poll`/`select` and blocking `read` retries the host owns would otherwise
see them only at their 10 ms (epoll, read) or up to 50 ms (`poll`,
`select`) safety retry. Linux wakes those waiters from the timer callback
and from `eventfd_write`, so Kandelo does the same at the real deadline:

- `kernel_wait_next_timeout_ns` answers the earliest of the kernel-owned
  park deadlines and every armed timerfd's next expiry, each measured on the
  timer's own clock (`CLOCK_MONOTONIC`, `CLOCK_REALTIME`, absolute or
  relative), so the host's single kernel timer fires at the deadline.
  Arming a timerfd queues `TYPE_WAIT_COMPLETE`, which makes the host collect
  completions and re-read that answer, so a waiter that blocked before
  another thread armed the timer is still woken on time.
- `kernel_drain_wait_completions` accounts every due timerfd (expiration
  count, epoll candidates) exactly as a read or poll of it would, and
  queues one untargeted `IDX_FENCE_READY` readable record. The host's timer
  callback collects completions, then drains wake records, so the broad
  retry re-runs the blocked waits at the deadline. When completions were
  collected after a wake batch was already drained, the record would wait
  for some later syscall; `kernel_wait_next_timeout_ns` therefore answers
  `0` once for an undrained expiry record, and the host re-enters at once.
  It answers once, not until the record drains, so a host that does not
  drain wake records on that timer degrades to the old safety retry rather
  than spinning.
- An eventfd write queues the same untargeted record from inside the
  syscall, whose own completion drains it. A read queues it only when a
  writer can be waiting: one was refused `EAGAIN` since the last read, or
  the counter was saturated and therefore not writable for a poller.

No clock is read per syscall: armed timers are examined only when the host
collects completions or asks for the next deadline. A clock the host cannot
read leaves that one timer unscheduled (its read or poll reports the error)
without stopping the other deadlines. The remaining latency is the host
timer's granularity, about a millisecond on Node and in browsers, not
Linux's timer slack. Browsers also clamp a timer that is re-armed from its
own callback to 4 ms once five such callbacks are nested (the HTML timer
nesting rule), so successive expiries of a periodic timerfd shorter than
4 ms are delivered about 4 ms apart in a browser; the expiration count read
from the descriptor stays exact.

## Multi-Process Model

### Task identity allocation

The Rust `ProcessTable` is the sole authority for every process ID (PID) and
pthread thread ID (TID) in a kernel instance. One monotonically increasing,
positive signed task-ID sequence serves top-level process creation, `fork()`,
non-forking `posix_spawn()`, and thread-style `clone()`. It starts at 100 and
never reuses an identity, even after a process is reaped or a thread exits. If
the sequence assigns `i32::MAX`, that allocation succeeds; the next allocation
fails with `EAGAIN` instead of wrapping.

This ownership is enforced inside the Rust type boundary, not only by call-site
convention. Each allocation produces an opaque, non-cloneable `AllocatedTaskId`
that production process or thread construction must consume. Process IDs,
thread IDs, and thread membership are read-only outside that path. Raw numeric
constructors exist only for isolated `cfg(test)` fixtures, and fork
deserialization fills a child record whose identity `ProcessTable` has already
allocated rather than accepting a second PID source.

PID 1 is outside that sequence. The kernel creates it as a synthetic root-owned
init reservation with no user Wasm worker, so PID-addressed existence and
permission checks have a real kernel target. The first user process is therefore
PID 100, not PID 1. This synthetic record is not a user-space init program and
runs no wait loop. It is, however, the parent that orphaned processes are
reparented to, and the kernel reaps those children on its behalf (see
"Orphan adoption" below).

Callers never choose an ID or advance a watermark. The host helper
`CentralizedKernelWorker.createProcess(...)` asks the Rust kernel to create a
top-level process and returns the assigned PID. `registerProcess(pid, ...)`
only attaches host memory, syscall channels, and worker metadata to an existing
running or stopped kernel process; it rejects unknown, exited, and synthetic
PID 1 records and cannot create or reserve one. Adding a syscall channel calls
the read-only `kernel_validate_task(pid, tid)`, which accepts only that
process's main task or one of its kernel-allocated threads before the host
records the channel. For a cloned pthread, the callback receives a one-shot
transport proof bound to the exact clone result; `attachThreadChannel` derives
the PID and TID from that proof, rejects replay and duplicate mailbox ownership,
and never accepts a caller-selected numeric identity. Validation does not
install dispatch authority. Immediately before each mailbox call, the host
calls `kernel_set_current_tid(pid, tid)`;
`kernel_handle_channel` consumes and clears that exact pair on every returning
path, including the kernel-side exit transaction. Returning is required here
because a trapped WebAssembly export skips the compiler's shadow-stack
epilogue; repeatedly trapping the reusable kernel would permanently consume
stack. The process worker's separate `kernel_exit` import traps after the
mailbox completes, so guest `_exit` remains non-returning without leaking the
kernel's stack. Transport misrouting or earlier validation therefore cannot
authorize a later dispatch.
The same holds when `SYS_EXIT` or `SYS_EXIT_GROUP` itself arrives through
`kernel_handle_channel`: the dispatcher commits the exit through the same
transition `kernel_commit_process_exit` uses and answers 0, and whether the
exited thread may run again is the host's decision. Node and the browser
intercept both syscalls before the channel. Those two dispatcher arms used to
call `kernel_exit`, which ends in a trap, so an exit forwarded to the channel
trapped the kernel after committing and skipped the dispatcher's retry-state
cleanup. A source guard in `crates/kernel/src/lib.rs`
(`channel_dispatch_never_calls_a_diverging_function`) keeps the dispatcher
from calling a `-> !` function again.
During the ABI 42 transition, the host also accepts the deliberate post-commit
exit trap from an older ABI 42 kernel, then applies the same authoritative
`Exited` state check. The compatibility path does not treat a trap alone as
successful exit.
Signal dequeue, child-wait polling, write-limit preparation, and guest SysV
shared-memory attachment also carry the exact live caller TID explicitly.
Rust owns each attachment's address, segment id, size, and lifetime; the shared
host retains versioned snapshots only to reconcile bytes between distinct
process memories. Fork-child materialization and lifecycle cleanup use
separately named process-level SysV exports.
Fork and spawn carry the channel's caller TID to the kernel, which validates it
as a live task belonging to the parent. That value selects caller-specific
state; it is never a candidate child identity. Clone validates the bound caller
against the same live task records before allocating its new thread ID. Fork,
spawn, and clone callbacks likewise receive identities that the Rust kernel has
already allocated.
`exec()` preserves the calling process identity.

A task-binding rejection while the Process is live is a fatal host/kernel
protocol failure: the host marks the process crashed and terminates its Workers
without returning a synthetic guest error. Rust must accept that signal-death
transition before the host records the process as reaped or wakes its parent;
a missing or rejected transition remains a loud protocol failure. Neither a
normal return nor a legacy compatibility trap from the kernel exit transaction
is sufficient by itself: the host verifies the Process is actually `Exited`
before publishing a clean exit.
During process exit, Node and browser may briefly retain exact channel objects
until Worker termination completes.
Once Rust has made that Process Exited, the host retires pending sibling
mailboxes with the private cooperative-exit signal and a raw interruption,
never by dispatching their old syscall into Rust. Host timers, engine futex
waiters and request capabilities are retired before that publication. A later
`exit_group`/`exit` completes only its transport handshake; it cannot replace
the original Rust exit status or repeat parent notification. Late clone
continuations must still own their original request and a live process, and
cannot publish after terminal admission. Computing workers without a pending
boundary still require bounded forced retirement; cooperative wake is not
proof that every worker stopped. Final teardown removes all PID-prefixed
thread channel, fork-context, and clear-TID metadata.

### fork()

Fork uses the in-tree `wasm-fork-instrument` tool to snapshot the Wasm call stack (details in [fork-instrumentation.md](fork-instrumentation.md)):
Before compilation or worker launch, Node and browser hosts validate the
embedded ABI version, linked-frame contract, control exports, and ABI 43
`FORK_CAP_ACTIVATION_STATE_SAFE` claim. Pthread and side-module entry points
apply the same policy.

1. User calls `fork()` → musl → `kernel_fork(FORK)`; the process adapter
   validates the ABI-owned mode.
2. The host's `kernel_fork(mode)` override begins one process continuation
   transaction. It captures activation catalogs and module state, maps each
   participating activation's root continuation chunk, and calls
   `wpk_fork_unwind_begin(root + chunk_header_size)`. The tool-injected export
   sets state to UNWINDING and snapshots every mutable scalar global (including
   `__tls_base` and `__stack_pointer`) into that activation's fixed prefix.
3. The return-to-caller chain unwinds. After each fork-path call returns in the
   unwinding state, the caller asks the host to reserve a complete node before
   its first frame write; its postamble commits the node only after all
   activation-owned scalar state has been saved. Live references are interned
   into one process recipe graph and the frame stores only its reference-vector
   ordinal. The host maps additional page-rounded chunks when necessary. No
   accepted frame names a module-instance reference-table slot.
4. Once `_start` returns (top-of-stack), the host sends `SYS_FORK` through the
   channel for the captured ordinary-fork mode.
5. Kernel's `kernel_fork_process(parent_pid, caller_tid, mode)` validates the caller,
   allocates the child PID from the global task-ID sequence, and copies process
   metadata and the fd/OFD tables. The child receives the calling task's blocked
   signal mask, while inherited stateful descriptors retain references to their
   existing kernel-global backings.
6. Host copies the parent's linear memory, including continuation mappings, to
   a new `WebAssembly.Memory` and spawns a child worker. Kernel mmap metadata is
   inherited with the process state. The worker creates a fresh Wasm instance:
   mutable globals, tables, exception references, and Store-owned references
   are not copied and are not evidence that replay state survived.
7. The child validates the copied KFRV/KFMS arena, instantiates every required
   main/side activation, materializes static roots, typed GC objects, opaque
   owner tokens, and complete exceptions, then restores reference globals,
   table contents/length, and segment lifetime. Only after those owners are
   ready does it call `wpk_fork_rewind_begin(buf)` to restore scalar globals.
   Typed object allocation also installs the child's own weak constructor
   provenance, so a later nested fork encodes child-local objects rather than
   depending on identities retained from the original parent.
   The host then calls `setupChannelBase(...)` (which reads the now-correct
   `__tls_base`) and invokes the selected main or pthread resume root.
8. Each instrumented function's preamble requests and validates the next committed frame, then re-enters the call site where the parent was interrupted. Eventually it reaches the `kernel_fork` call site in the leaf function, which returns 0. Libc then refreshes the copied pthread TID from the kernel through `set_tid_address` before returning to user code.
9. `wpk_fork_rewind_end` resets state; parent and child independently unmap their continuation chunks; fork returns 0 in child and the child PID in the parent.

ABI 43 also lets libc call `kernel_fork(VFORK)`, which remains the same exact
mode through unwind/replay and reaches `SYS_VFORK`, the kernel export, and the
child Worker initialization record. After admission and kernel child creation,
that mode branches away from ordinary step 6: the host retains an exact alias
to the parent's existing `Shared WebAssembly.Memory` and launches a separate
child Worker without constructing or copying a child process Memory. The child
receives its own syscall channel, host-reserved replay workspace, Wasm
instance, loader, and continuation controller. Only the calling parent thread
stays parked in the asynchronous fork import; sibling pthreads continue to
run.

The kernel marks the vfork child's independent Process record. A nested
vfork and pthread clone fail with `EAGAIN`: a second borrower of the parked
parent's memory would need stacked lifetimes the host does not provide.
Ordinary fork and spawn are allowed. A vfork child's fork copies the borrowed
memory like any fork. The child captures its continuation with its own
mappings and publishes the root in its borrowed control slot, below its own
channel, because the process anchor still belongs to the parked parent. It
takes no archive lock, since the parent's reader already pins the snapshot.
The grandchild adopts that root as a thread fork does. Failed exec preserves
the marker and returns to the child. Successful exec commit, `_exit()`, and exact
signal/trap teardown quiesce the borrowing Worker, release its alias and
workspace, and resume the exact parked caller once. An ambiguous forced Worker
termination cannot prove that shared-memory access stopped, so the host
contains the complete address-space owner group rather than resuming the
parent unsafely. Ordinary fork continues to use only the ordinary mode and the
independent-memory path above.

After vfork capture seals, its process Worker reports two exact workspace
requirements in host-intercepted syscall arguments: all active activation
prefixes after alignment and the reference/exception codec scratch high-water.
The centralized host accepts one four-page control slot and returns `EAGAIN`
before allocating the kernel child when the 61,440-byte prefix region or
65,536-byte scratch page would be exceeded. This preflight is connected, but
the workspace belongs to host-reserved control storage rather than a second
process address space.

Step 6 is materially different from native virtual-memory fork. Native
kernels normally map the parent's pages into the child with copy-on-write
ownership, so unchanged pages are not copied. Browser WebAssembly exposes no
equivalent operation for cloning a `WebAssembly.Memory`. Kandelo must allocate
a fresh memory and copy the parent's complete current address space before an
ordinary fork child runs. An ordinary fork child that immediately calls
`exec()` therefore pays for both the discarded fork copy and the replacement
program memory. Kandelo's
non-forking `posix_spawn()` path avoids that copy when the caller can describe
the requested child entirely with spawn actions and attributes.

The copy has two modes, selected with the `forkCopy` option of
`NodeKernelHost` and `BrowserKernel` and passed to the kernel worker's
`ProcessMemoryAllocator`. Both modes give the child the same bytes; they
trade memory for fork latency:

- `"sparse"` (the default) skips each 64 KiB page that is all zero in the
  parent. The child's Memory is new, so those pages are already zero, and
  the operating system does not commit them until the child writes them.
  A large, mostly empty address space, such as each php-fpm child of a
  WordPress machine, therefore holds much less memory. Checking every page
  makes fork slower: one Node benchmark measured `fork_ms` and `clone_ms`
  about 5-7% slower than dense.
- `"dense"` writes every byte, which is faster but commits every page of the
  child at once. Choose it when fork latency matters more than memory, for
  example fork-heavy builds (`configure`, `make`) on Node.

Sparse copying is correct only because the destination is new. Any future
reuse or pooling of process memory must zero the destination first or use
the dense copy; otherwise a child would keep the previous owner's bytes
wherever its parent's page is zero.

Kandelo releases its references to an exited or replaced process generation
only after the exact Worker, channel, thread, and framebuffer ownership fences
complete. JavaScript engines still decide when the unreachable shared backing
returns physical memory to the host. A burst of large fork/exec children can
therefore allocate faster than a browser reclaims retired generations even
when ownership teardown is correct. Temporary package compatibility
exceptions and their removal criteria belong in the active migration plan;
they do not redefine ordinary `fork()` semantics.

If the root continuation mapping cannot be allocated, `kernel_fork` returns the
negative mmap errno before unwind starts. If a later node allocation fails,
the owning module enters `ABORT_UNWINDING`: the live failing activation
restarts at its call site, committed inner nodes replay to the original fork
import, and the host releases the partial chain before returning the negative
errno. A negative `SYS_FORK` result after step 4 instead uses the complete
parent rewind. These resource failures create no child and leave the parent in
`NORMAL`, able to continue or retry `fork()`.

ABI 43 reconstructs reference locals/parameters/carryovers, concrete and
abstract GC objects, mutable reference globals, and complete exception state.
Statically tagged scalar `Catch`/`CatchRef` arms keep their exact selector and
maximum live operand tuple in activation-owned bytes; rewind rethrows the tag
so the original clause creates a fresh instance-local exnref.
Reference/vector payloads, `CatchAll`/`CatchAllRef`, JSTag ingress, and modern
C++ cleanup exnrefs use the complete-exception recipe and likewise re-enter the
original Wasm handler without parent-instance scratch. See
[fork-instrumentation.md](fork-instrumentation.md) for the ownership formats
and cleanup ordering.

A fork reached inside instrumented dlopened side modules uses one process-wide
event journal plus one linked continuation per active module. Unwind records
the exact leaf-to-root activation/function order; fresh-child replay consumes
the reverse order. This supports nested main-to-side-to-side stacks without
assuming that the main activation is present at the leaf. Versioned
fork-instrument capability metadata lets
marker-present artifacts prove their role, and ABI 43 additionally requires
`FORK_CAP_ACTIVATION_STATE_SAFE` before launch. ABI 16 defines the historical
five-export fallback, while ABI 18 and later require role claims and reject
stale call-graph artifacts. The ABI 36 epoch combines that contract with
side-module replay state and concurrent pthread-fork arbitration. Dlopen replay
records both the parent's memory base and exact table base, including null gaps
left by failed loads, then re-instantiates each side module's static element
initialization at that exact base in the child. The process table journal then
applies later loader and guest `table.set`/`fill`/`copy`/`init`/`grow` effects
through typed recipes after every referenced activation catalog is present.
TLS-bearing side modules additionally record their live,
positive `__tls_base`. A child restores the pointer-width-correct mutable
global without calling `__wasm_init_tls`, because copied memory already holds
the parent's live TLS bytes and reinitialization would reset C++ unwinder state
and application `thread_local` values. The recorded base is the loading
thread's block. Every other thread's Worker materializes the module with a
block of its own (`threadLocalStorage: "fresh"` in `host/src/dylink.ts`): it
maps the block through the kernel (`mmap`, so the kernel owns the address
space and its accounting), runs the module's `__wasm_init_tls` on it, and
keeps it Worker-local, never in the archive. The Worker unmaps it at
`dlclose` (or when it reconciles a peer's `dlclose`) and before its thread
exits, through the thread's own channel; which blocks a thread owns is
recorded in that Worker, not in the kernel (a known gap: Rust does not yet
own their lifetime). A fork child replays the archived base, and the fork
arena then restores the forking thread's own `__tls_base`, so the child
keeps that thread's values; the child's loader then adopts that block as
its own (`adoptForkingThreadTls`), so the child's `dlclose` unmaps it and a
`dlsym` of a thread-local symbol names the forking thread's object. The
export-info flag that marks a thread-local export is LLVM's
`WASM_SYMBOL_TLS` (0x100). Covered for modules the main thread loads and for one a pthread loads
(below). C++ exceptions and longjmp use one
canonical pointer-width tag identity across the main image and all side
modules; a main-exported tag wins over the host-created fallback.

ABI 43 libc drives dynamic initialization as a non-reentrant transaction.
`__wasm_dlopen_prepare` validates and owns a private transaction without
entering guest code. Each `__wasm_dlopen_next` advances host-only compilation
and instantiation of the `DT_NEEDED` closure as needed. Instrumentation has
removed the native start section and converted active segments plus the
original start function into an explicit bootstrap, so
`new WebAssembly.Instance(...)` cannot run that guest path inside `next`.
The call publishes one canonical initializer table entry and returns; libc
then calls that entry as ordinary Wasm before requesting the next stage. A
constructor that calls `fork()` thus has a normal instrumentable Wasm call
chain rather than a suspended host import beneath it. Before reachability
analysis, the instrumenter turns the
historical two-, four-, and five-argument private `__wasm_dlopen` function
imports into in-place local adapters that prepare the transaction and
tail-call an ordinary Wasm driver for their initializers. This retains all
aliases of the old function without retaining the reentrant host boundary.
The two-argument form retains its original
`dlopen:<buffer-address>:<byte-length>` identity. ABI 43 artifact and launch
validation require both the legacy import and the completed artifact's native
start section to be absent. Valid source modules may contain a start section;
instrumentation transfers it to `wpk_fork_module_bootstrap` before admission.
The lower-level `DynamicLinker.dlopenSync()` driver remains available to
standalone embedders, but it is not a process import.

The kernel cannot replace the process-local half of this protocol. It can own
path authorization, loader scheduling, and replay policy, but the kernel
Worker cannot inject Store-local functions, exception tags, or GC identities
into the process Worker's tables. Core Wasm cannot instantiate arbitrary
runtime module bytes itself, and those JavaScript references are not
structured-clonable between Workers. A kernel syscall would therefore need a
request/yield/resume protocol that still delegates instantiation and catalog
registration to the process Worker; it would relocate, rather than remove, the
boundary. In particular, using the generic syscall import instead of a named
loader import would not itself change reentrancy. The contract is that every
process-local host operation returns before guest initialization begins.

The process worker can issue VFS and mapping requests while a staged loader
import is active, but those JavaScript-owned channel completions cannot invoke
libc's signal trampoline. They set
`REQUEST_FLAG_DEFER_SIGNAL_DELIVERY`, leaving any caught signal in the kernel,
and libc performs an ordinary checkpoint after every `prepare`/`next` return
and after `dlclose`. Constructors still begin only after both the import and
checkpoint return, so signal delivery and dynamic initialization add no
host-to-Wasm reentrancy.

Live pthread replicas resolve function-pointer imports from the current module
closure, including the module's own exports. Their newly instantiated GOT cells
may start at zero until those exports are published. This is distinct from a
fork snapshot: saved import values and table positions must match exactly, and
an inconsistent saved function pointer remains an error.

The dlopen replay list and its atomic pthread-fork lock live in a transient,
host-private control record. The same host build writes and reads that record
during one process lifetime; guest code and persisted artifacts never
interpret it. Changing that record's size is therefore not a guest ABI change,
while the public ABI snapshot/classifier remains authoritative.

Pthread workers have separate Wasm instances, tables, and exception tags, so
no JavaScript reference is structured-cloned from the process worker. Each
pthread owns a local dynamic-linker replica. Under the process archive lock it
compares a shared generation, instantiates missing side modules at their exact
bases, registers fresh function/exception catalogs, and applies the typed table
journal. The same mechanism supports `dlopen`/`dlsym` from a pthread and fork
from a pthread after dynamic loading, both tested on both backends
(`host/test/grouped-side-modules.test.ts`, `pthread_dlopen_serves_every_thread`:
a pthread loads and calls a module and exits, then the main thread and a
second pthread call it with their own thread-local blocks and the main
thread closes it); the fork child reconstructs only the calling thread but
receives the process module/table recipe state. The
generation fast path avoids reparsing or reinstantiating unchanged state.

Fork and non-forking spawn copy each process's descriptor-table shell while
retaining one exact mutable OFD state object. Offset, status flags, and async
owner therefore remain shared across the copies. Directory host iterators are
process-local because their handles and pending records cannot be owned by two
processes safely; a shared position generation makes a stale iterator close,
reopen, and replay at the authoritative cookie before its next read. Stateful
objects additionally retain their kernel-global backings: eventfd counters,
timerfd timers, signalfd masks, memfd contents and cursors, procfs snapshots,
pipes, sockets, PTYs, terminal devices, and listener queues.

Descriptor-backing arenas retain ordinary I/O credit for their actual slot
capacity, including free slots. A new value is published only after fallible
arena preparation; eventfd, timerfd, signalfd, memfd, epoll, procfs, synthetic
regular-file and PCM creation propagate refusal through their prepared
descriptor. PCM backing admission precedes the exclusive transport claim.
An arena slot remains occupied while a shared mapping pins its value after the
final descriptor closes, and cannot alias a newly created object until final
unpin. Payload credit follows that same lifetime, independently of retained
arena capacity.

Memfd payloads use admitted buffers. Growth through write, positioned write,
truncate and mapped-file writeback prepares capacity before changing bytes or
content generation. Append commits its cursor only after successful mutation;
refusal preserves bytes, size, cursor and generation. In-place overwrite needs
no new payload allocation. Empty writes do not extend a seek-created hole or
advance the append cursor, and truncate-to-zero releases payload storage while
preserving the file cursor. These are volatile RAM backings, not OPFS capacity.

PTY readiness is kernel-owned. Master input becoming readable (including
canonical EOF), slave output becoming available, canonical/raw mode changes,
and final endpoint closes set a coalesced notification.
`kernel_take_pty_readiness_changed()` consumes that notification under the
kernel entry gate when retry queues contain parked waiters. Otherwise the
kernel retains it, avoiding an extra export call on syscalls with no waiter.
The shared host drains it alongside the packed wake stream
and reschedules blocked read, poll, select, and epoll retries. PTY queues have
no pipe slot identity, so this notification uses the existing broad readiness
retry path without impersonating a pipe event. Every parked waiter, including
a `ppoll()` or `pselect()` with a temporary signal mask, retries as soon as the
entry scope is revoked. Finite deadlines remain owned by the normal retry
implementation. Host PTY
input schedules its reader wake independently of output callback attachment.

Terminal resize storage and signal routing belong to the shared process table.
`TIOCSWINSZ` compares all four window-size fields and signals live members of
that terminal's foreground process group in its controlling session only when
the value changes. The master setter need not belong to that group. An
unclaimed terminal stores the size without inventing a controlling session.
Host rows/columns resize uses the same routing, retaining its cell-change-only
notification policy. Delivery selects each recipient's actual task and wakes
parked terminal/readiness retries to observe pending signals without adding
input bytes. Source regressions cover routing, masks, no-ops and kernel parks;
normal compiled guest and real Foot/Bash validation remain pending.

### exec()

Every result-bearing target operation runs immediately or refuses a busy
kernel gate without queueing work. After an asynchronous fetch, compilation,
or memory allocation, the shared Node/browser launcher retries this temporary
contention on a later worker turn. A refusal does not allocate or consume a
token and does not retain a read destination. Successful commit and replacement
start still run on the same stack; a consumed token is never retried.

Executing `/proc/self/fd/N` retains the actual open file description through
the same path as `execveat(AT_EMPTY_PATH)`, rather than resolving the text
reported by `readlink`. Unlinking or replacing the old pathname does not select
another program. Positioned observations preserve the shared file offset;
live execute permissions, nofollow and final source revalidation still apply.
Foreign-process descriptor execution is refused. This does not add general
procfd open or directory traversal, nor change the documented `/dev/fd` gap.

Kernel-host adapter 4 adds `kernel_spawn_exec_target_prepare_handle` for a
trusted runtime tool whose bytes have no guest pathname. The shared host
wrapper snapshots nonshared bytes only after an immediate entry is admitted.
Rust consumes the anonymous readonly, non-set-ID handle exactly once, binds
it to a pending child's initial generation and retains it as an ordinary
prepared target. It is not `attachProgram`: full observations, artifact/fork
admission, compilation and normal spawn commit must precede worker launch.
Once a child has committed an image, it cannot use this initial-tool entry
again, even if its pending publication has not finished. Program ABI 55 and
its supported digest are unchanged.

The host's handoff marker runs only after scratch pointers, arguments and
entry ownership have been checked. It runs under serialized host exclusion
before any scoped export permission is granted. Pre-handoff failure discards
the unclaimed host image; an exception after handoff must not close a handle
that Rust may already have consumed. A refused busy entry registers no image.

Anonymous host program bytes report their own readonly/nosuid storage view
(`f_type = 0x4b505247`), not the guest root filesystem or an unimplemented
host `fstatfs`. That stable view lets source authority be rechecked at commit.
This launch primitive is implemented; the automatic preparation controller,
private workspace, helper-family completion and cache publication are not yet
connected to ordinary execution.

Top-level `programPath` launches also retain their exact executable through
this pipeline, on Node and browser. The host creates the process and installs
its requested credentials and working directory before lookup. Rust's normal
target preparation, bounded reads and admission select the program or its
single shebang interpreter. The host compiles only those observed bytes.
`kernel_initial_exec_commit` consumes a process-owned target only for an
unregistered first generation: no previous executable, syscall channel or
pending guest spawn may exist. It rechecks execute permission in the current
credentials and uses ordinary final content revalidation and exec cleanup.
Commit captures secure-exec state and invokes the actual launch action before
yielding; a failed launch retires its new process and owned-job registration.

This does not replace the by-reference `programBytes` launch path. Anonymous
host-supplied programs still do not copy their whole contents into kernel
memory. The compiler service and automatic source/image binding remain
separate, unfinished work.

1. A process calls `execve()` or `execveat()`. The centralized kernel worker
   reads the pathname arguments and derives a `diagnosticPath`. For
   `AT_EMPTY_PATH` and relative `execveat()`, path getters may help produce that
   display string. The host may pass it to `preparePath()` as a lazy VFS
   materialization hint. Both uses are diagnostic-only: neither the string, a
   path getter, nor a host program map authorizes the executable.
2. While the old image is live, the same kernel-worker entry calls
   `kernel_exec_target_prepare(pid, caller_tid, dirfd, path, flags)`. Rust
   validates the exact caller and `execveat()` lookup rules, resolves the
   executable from authoritative process/VFS state, checks execute capability,
   and returns an owner-bound one-shot token retaining the exact open file
   description (OFD), bytes, and security metadata.
3. The host queries `kernel_exec_target_size` and copies the retained target
   through bounded `kernel_exec_target_read` calls into only the explicitly
   lent destination. A precommit failure calls `kernel_exec_target_cancel`
   exactly once. Whether the target is a `#!` script, and which interpreter
   and single optional argument it names, is decided by the kernel
   (`kernel_exec_target_admit`) from the bytes the retained target
   committed to; the host parses no program bytes for it. For a shebang, the script token is
   canceled, `argv` is rewritten once from the kernel's answer, and a
   separately prepared interpreter becomes the sole final target; script
   set-ID state is never applied. An interpreter the kernel decodes as itself
   a script fails `ENOEXEC` (one level of `#!`, where Linux allows several).
4. For a program, the same answer judges the exact bytes the kernel retained
   against the ABI-epoch artifact policy (a WebAssembly module, no legacy
   Asyncify, the expected ABI marker); a refusal is `ENOEXEC`. The host then
   runs the one check the kernel does not yet own, the fork-instrumentation
   contract (`describeWasmArtifactPolicyFailures`), obtains the module for
   those same bytes from the kernel worker's compiled module cache (see
   [Compiled module sharing](#compiled-module-sharing)), validates the 4 MiB
   combined argv/environment
   representation and generated vector caps, and completes replacement
   `WebAssembly.Memory` allocation/layout preflight before the irreversible
   transition. Each metadata string must also fit the current 64 KiB transfer.
   Any failure here cancels the token and returns to the old image.
5. Still before commit, the host publishes and flushes writable tracked
   mappings. A failed flush leaves the old mapping trackers and SysV
   attachments in place. Tracked shared mappings retain a lifetime-stable host
   handle independent of the guest fd, so closing that fd does not prevent
   writeback.
6. The asynchronous host callback receives target-derived data but no token or
   commit closure, and returns a bounded replacement-memory launch plan. The
   shared launcher then invokes
   `kernel_exec_commit(pid, caller_tid, opaque_target)` synchronously through
   the same centralized entry and starts the returned postcommit action before
   yielding. Rust consumes the token,
   revalidates the final retained target's exact handle, byte length, bytes,
   metadata, and execute capability, then atomically commits the in-place
   process transition. On the kernel's own filesystems an unchanged file
   version proves the bytes, because every write retires the version, so
   they are not read again. A bound shared-memory pair uses its source and
   image content generations the same way. Files on host filesystems have
   neither and are re-read and, for a pair's source, re-hashed. The process's pointer width is replaced there, from the
   committed bytes, so an exec may switch between wasm32 and wasm64 and the
   host never re-registers it. Rust also derives psync admission from those
   bytes and reserves any required state before retiring the old image.
   Commit closes CLOEXEC fds and directory
   streams, resets image-specific state including the program break, and
   preserves the exact
   kernel objects behind surviving descriptors without pathname re-resolution.
   The diagnostic-only path and caller-provided bytes are never commit
   authority.
7. After commit, the host retires the old process and sibling-thread workers,
   detaches old SysV mappings, installs the preflighted replacement memory, and
   starts the replacement Worker. Failure to construct or initialize that
   Worker is fatal because the committed old image cannot return. The host
   parses the replacement's `__heap_base` and registers it so `brk(0)` starts
   above the new data and stack layout. `alarm()`/`ITIMER_REAL` survives, while
   `timer_create()` timers are deleted. The remaining descriptor, signal, and
   mapping gaps are tracked in [posix-status.md](posix-status.md).
8. The new program starts from `_start` with the given argv/envp. The process
   worker holds one immutable UTF-8 snapshot for the complete launch. The CRT
   first queries every entry length with zero destination capacity, verifies
   the generated count, per-entry, and caller-width aggregate limits, and then
   obtains an exact-lifetime anonymous mapping through the ordinary syscall
   channel. Each second call carries that entry's exact capacity and must
   either copy the complete unchanged bytes or return `ERANGE`; allocation
   failure, an invalid guest pointer/range, or a query/copy mismatch traps
   before `_start_c` publishes any argv or environment pointer. The mapping
   remains live because libc's `argv` and `environ` retain those pointers.
   This is guest-process memory, not kernel scratch, and it avoids reserving a
   4 MiB worst-case static buffer in every program.

The `__heap_base` registration in step 7 is required: without it,
`MemoryManager` falls back to a hardcoded 16MB `INITIAL_BRK`, which can land
*inside* the stack region of programs whose data section pushes `__heap_base`
above 16MB (mariadbd's `__heap_base ≈ 16.32MB`). Heap allocations there collide
with shadow-stack frames during C++ static initialization, corrupting memory
and hanging in `__wasm_call_ctors`.

### posix_spawn() (non-forking)

POSIX `posix_spawn` is normally fork+exec done atomically. Our kernel
ships a custom syscall (`SYS_SPAWN = 500`, host-intercepted in
`host/src/kernel-worker.ts`) that builds the child directly — no fork,
no `wpk_fork_*` rewind, no exec replay. This is the fast path popen,
`system`, shell pipelines, nginx-FastCGI, and any direct posix_spawn
caller now take.

1. Glue (`libc/musl-overlay/src/process/wasm32posix/posix_spawn.c`) marshals
   argv + envp + file actions + spawn attrs into a contiguous blob and
   issues `__syscall6(SYS_SPAWN, path, path_len, blob, blob_len,
   &pid_out, 0)`. Wire format documented in
   `docs/plans/2026-05-04-non-forking-posix-spawn-design.md` Section 1.
2. Host (`handleSpawn` in `kernel-worker.ts`) passes the caller's path and
   blob addresses and lengths, unread, to
   `kernel_spawn_process(parent_pid, caller_tid, path_addr, path_len,
   blob_addr, blob_len)`. The kernel copies both out of the caller's memory
   once (`spawn::read_request`), so the host never copies or interprets the
   spawn wire format, and validates argv + envp against the same 4 MiB
   `ARG_MAX` contract as `execve`, counted at the caller's pointer width, plus
   the separate 64 KiB per-entry process-metadata transport limit (an
   implementation ceiling, not `ARG_MAX`). Before anything changes it refuses
   a target a launch could not run (`exec_target::probe_spawn_target`): the
   path from the caller's CWD with execute permission, a WebAssembly or `#!`
   header, and one `#!` level whose interpreter must itself be a program.
   That keeps a failed `posix_spawnp` PATH probe from creating a child or
   running its file actions; it retains nothing and is never launch
   authority. A target whose bytes are still being fetched returns `EAGAIN`
   with nothing changed, and the host retries once the fetch settles. The
   explicit 8,417,320-byte whole-blob ceiling also bounds file-action data
   that `ARG_MAX` does not count. The advertised 4 MiB `ARG_MAX`,
   4,096-byte `PATH_MAX`, and 1,024-entry `IOV_MAX` live in
   `crates/shared/src/lib.rs::platform_limits` and generate the Rust,
   TypeScript, and musl consumers. The same platform module owns the defensive
   4,096-entry process-startup caps; the spawn parser aliases them rather than
   repeating the values. The separate authoritative spawn wire
   contract generates the four-byte string-offset width; every offset in the
   40-byte header and 28-byte action record; the `OPEN`, `CLOSE`, `DUP2`,
   `CHDIR`, and `FCHDIR` opcodes; musl's complete transported spawn-attribute
   byte; the shared argv and environment entry caps; 1,024 actions; and the
   complete ceiling. Transporting an attribute bit does not claim its
   behavior is implemented: the kernel currently interprets `RESETIDS`,
   `SETPGROUP`, `SETSIGDEF`, `SETSIGMASK`, and `SETSID`; `SETSCHEDPARAM`,
   `SETSCHEDULER`, and `USEVFORK` remain unimplemented. The
   argv/environment count caps defend the admitted process representation and
   are not additional POSIX `ARG_MAX` promises. The action count remains a
   spawn-parser limit.
3. The kernel parses the blob (`crates/runtime-core/src/spawn.rs::parse_blob`
   — the trust boundary; bails with EINVAL on any malformed offset),
   validates `caller_tid` as a live task belonging to the parent, and calls
   `ProcessTable::spawn_child_for_caller`. The host reads the child's argv
   and environment back with `kernel_process_metadata_read`.
4. `spawn_child_for_caller` allocates the child PID from the same global task-ID sequence
   used by top-level creation, fork, and clone, then consumes that opaque
   allocation token to build the child Process plus selective inheritance from the
   parent (the complete real/effective/saved uid/gid and supplementary-group
   record, pgid/sid/cwd/umask/rlimits, the calling task's blocked
   signal mask, fd_table + ofd_table +
   sockets via the `bump_inherited_resource_refcounts` helper that
   fork also uses), applies attrs in POSIX order (RESETIDS → SETSID →
   SETPGROUP → SETSIGMASK → SETSIGDEF), so `POSIX_SPAWN_RESETIDS` changes only
   effective IDs to the inherited real IDs and `POSIX_SPAWN_SETSIGMASK`
   replaces the inherited caller mask, then applies file actions once in
   forward order. Failure on any action rolls back via `remove_process`.
5. In the resulting child CWD, descriptor, and credential state, the host asks
   Rust to prepare an exact executable target. The host reads those retained
   bytes, the kernel admits them exactly as for `execve`
   (`kernel_exec_target_admit`), and the host compiles them through the
   content-addressed module cache. The opaque child-bound token is
   committed with `kernel_spawn_exec_commit`, which evaluates set-ID and
   trusted-mount/nosuid policy and closes remaining `FD_CLOEXEC` descriptors.
   Any prepare, read, policy, compile, or commit failure cancels the exact
   target and removes the pending child and its host mirrors without replaying
   file actions or mutating the parent.
6. Only after exact commit does the host's `onSpawn` callback (Node:
   `host/src/node-kernel-worker-entry.ts::handlePosixSpawn`; Browser:
   `host/src/browser-kernel-worker-entry.ts::handlePosixSpawn`)
   receive the target-derived bytes and module and instantiate a fresh Worker
   for the child. Until that callback succeeds, the kernel marks the child as
   an unpublished spawn transaction: it remains signalable and retains real
   exit status, but sibling `waitpid()` calls cannot select or reap it.
   Completion calls the parent-bound `kernel_publish_spawn_child` exactly once
   in the same serialized kernel entry that publishes the spawn result, then
   wakes queued waiters. A child that died during asynchronous target work is
   therefore returned successfully to `posix_spawn()` and becomes a waitable
   zombie only after its PID is published. Ordinary failure removes the hidden
   child and wakes parked waiters to observe `ECHILD`. Existing target commit
   cannot provide this seam because it runs before Worker launch, while
   `kernel_remove_process` is failure-only; neither can atomically change wait
   visibility and return the final disposition after host launch.
   If the parent exits before publication, Rust returns `ECHILD` while retaining
   exact ownership of the hidden child so the same rollback seam removes it
   once; an absent child instead returns `ESRCH` and is never removed again.
   The detached completion enters the serialized kernel directly rather than
   through the parent's mailbox registration, so parent Worker teardown cannot
   drop that final removal. Parent memory is written only after the completion
   separately proves that the exact channel registration is still active.
   The host registers the Worker's memory and channels against the Process the
   kernel already inserted; registration does not create or select the child
   identity. The kernel returns the allocated pid via `pid_out_ptr` only after
   this launch and publication succeed. A parented `proc_event` spawn
   notification remains a separate observer effect.

PATH search lives in libc (`posix_spawnp.c`); the kernel never sees
PATH-relative names.

The implementation is regression-guarded by a per-process counter:
`kernel_get_fork_count(pid)` returns the number of times that pid has
called `kernel_fork_process`. The vitest harness snapshots this monotonic
counter after each guest child-creation event, while the parent still exists,
and asserts every sample is 0. Any non-zero value means the path silently fell
back to fork. Sampling before parent exit is required because the host reaps a
completed top-level process after consuming its exit status.

**Browser parity:**

* `BrowserKernel.getForkCount(pid)` mirrors `NodeKernelHost.getForkCount`
  — round-trips a `get_fork_count` message to the kernel-worker entry,
  which calls `kernel_get_fork_count`. Exposed via the public
  `BrowserKernel` API.
* `BrowserKernel.spawn(...)` accepts an `onStarted(pid)` option for
  capturing the spawned pid before awaiting exit (same shape as
  `NodeKernelHost.spawn`).
* End-to-end Playwright coverage lives in
  `apps/browser-demos/test/demos.spec.ts` ("simple: spawn-smoke uses
  non-forking SYS_SPAWN on browser host"). The simple browser page
  registers `/usr/bin/hello` as a lazy file pointing at `hello.wasm`
  via `BrowserKernel.registerLazyFiles`, then spawns spawn-smoke. The
  test asserts stdout contains `OK` + `Hello from`, exit code 0, and
  `data-fork-count=0` on the page (guardrail mirroring the Node
  vitest assertion).
* The structural source-text test (`host/test/spawn-host-parity.test.ts`)
  remains as a fast-CI tripwire for someone removing one of the
  parallel wires.

### Host-owned top-level process lifecycle

Top-level launches yield during program compilation and memory setup. Each
operation that needs an immediate kernel result retries temporary entry
contention, including process creation, initial working-directory setup,
and terminal setup. A refused operation queues no work. Real errors, such
as a missing working directory, still fail the launch before its guest runs.

Processes launched directly by the Node or browser host, rather than by a guest
parent, are registered as children of the host-parent `ppid=0` sentinel. Their
exit status is consumed by the host's spawn result or exit promise, so there is
no guest process that can call `waitpid()` for them. After the process and
thread workers have terminated and their syscall channels are deactivated, the
host asks Rust to reap the exited `(parent=0, child=pid)` entry. Rust verifies
both the parent relationship and exited state before releasing the executable
process record and wait status. If the process is a group leader with live
members, Rust retains only its resource-free `Limbo` group identity until the
group empties.

This cleanup is intentionally narrower than hiding zombies or reaping every
process during host teardown. A process with a guest parent does not satisfy the
`ppid=0` check and remains an exited zombie until that parent consumes its
status through `wait()`/`waitpid()`.

Children of the virtual init (pid 1) are the one other case: init ignores
SIGCHLD, so the kernel reaps them as they exit, as a Linux init does. They
are the kernel-started Kandelo exchange agent and every orphan adopted as
described next.

The lifecycle exports (`kernel_exec_commit`, `kernel_spawn_exec_commit`,
the exit, signal-exit, thread-exit, removal, reap and blocking-retry release
exports) validate their request and commit it in one synchronous call
(`crates/kernel/src/lifecycle.rs`). Production GL and DRI run synchronously
in the kernel worker, and device cleanup reports its real outcome from
inside the commit (see "DRM/KMS" below), so no lifecycle transition waits on
host work. A process whose prepared exec target has an uncertain native
close is contained instead: every lifecycle request and terminating signal
returns `EBUSY` or stays queued until that target's custody resolves.

Prepared-target cancel proves final regular-file OFD and cross-process
handle ownership before attempting a final host close once. Success creates
exact preclosed custody for normal OFD retirement without a second native
close. An ambiguous error retains the sealed target and OFD; it cannot be
read, retained, committed, retried by raw fd, discarded through process
teardown or mistaken for an absent target. Other executable-release sites
still have ordinary error-retention gaps; this is not a general close
transaction implementation.

### Orphan adoption

POSIX requires that when a process terminates, each of its children,
including children that are already zombies, gets an
implementation-defined system process as its new parent. Kandelo uses
synthetic init, PID 1. Without this, a program that daemonizes with the
usual double fork would leave its grandchild with a parent that no longer
exists. Nothing could ever wait for that grandchild, so once it exited it
would stay a zombie for the life of the machine.

Reparenting is kernel behavior that happens at the Exited transition, not
when the host notices the exit. A process becomes Exited wherever a syscall
or a default signal action ends it, and those code paths hold only that one
`Process`. Recording the exit therefore also queues its PID. The kernel
applies the queue through the whole process table at the boundary of the
outermost kernel scope (the `GklGuard`), both on entry and before the kernel
call returns, once no reference into a single process is still in use. For
each queued exit, in one table transaction, Rust:

1. Gives every child to init (`ppid = 1`). A `posix_spawn` child whose
   result is still unpublished stays with its exact parent, because the
   host's spawn rollback must still find it there.
2. Sends SIGHUP and then SIGCONT to every member of a process group that
   the exit left orphaned while one of its members is stopped. An orphaned
   group is one in which no member's parent is in a different group of the
   same session. Init and the `ppid=0` host-parent sentinel never count as
   such a parent. As in Linux's `exit_notify()`, the groups of the
   reparented children are checked first, then the exiting process's own
   group. A member that the default SIGHUP action terminates queues its own
   exit, which the same pass applies.
3. Reaps, for init, each adopted zombie whose exit the host has already
   published (see below).

An exit that an unguarded export produces is applied when the next guarded
scope begins. Every guest observation of a parent (`getppid()`, `wait()`,
`/proc`) is a guarded syscall, so no guest can see the dead parent.

Only reaping waits for the host. The host discovers a death by finding the
zombie record, then retires the process's Workers, so init must not reap a
zombie before the host has seen it. Every host exit path (normal `exit`,
signal death, Worker crash, exec-handoff death, and a spawn child that exits
before its spawn result is published) goes through one host function, and
that function first calls `kernel_publish_process_exit(pid)`. The call
acknowledges the exit. If init is already `pid`'s parent, init reaps `pid`
now; the host's parent lookup then finds no process, so no SIGCHLD is sent
and no wait is woken. The former parent of an adopted child is never
signalled. The call also returns how many processes applied exits have hung
up since the previous acknowledgement. When that is positive, the host
applies the same follow-up as a guest group `kill()`: it resumes the
continued members, retries their blocked syscalls, and retires any member
that the default SIGHUP action terminated.

Reaping on init's behalf uses the same Rust removal and host-cleanup path as a
`waitpid()` reap, including the resource-free `Limbo` record kept for a
group leader that still has group members. That `Limbo` record is not a
process, so `kernel_get_parent_pid` reports `ESRCH` for it, as
`kernel_get_process_state`, both process-exit queries and
`kernel_take_process_timer_cleanup` do. Otherwise a host could mistake a
reaped leader for a live process and miss its exit notification while
another group member remains alive. The leader's timers ended with the
reaped process; the host retires its own timer handles for that pid when
the take reports `ESRCH`. Only the first acknowledgement of an exit has
effects; a repeat, such as the second arrival for a spawn child that exited
before its spawn result was published, changes nothing. Removing a process
record for any other reason (for example forced teardown) also reparents
that process's remaining children to init.

Host launches follow the same rule. A process launched directly by the host
has the `ppid=0` sentinel as its parent, but its own children are ordinary
orphans when it exits. They are reparented to init rather than to the host,
and the host's `ppid=0` reap still covers only the launched process itself.

`kernel_publish_process_exit` is declared
`optional_until(..., 53, 54)`. An ABI-53 kernel built before this change
lacks both the export and the reparenting; a new host loads it and keeps
the previous behavior rather than failing to boot.

Linux's `PR_SET_CHILD_SUBREAPER` is not implemented. Orphans always go to
init, never to the nearest subreaper ancestor, and `prctl()` fails that
option and `PR_GET_CHILD_SUBREAPER` with `EINVAL`, as Linux did before 3.4.
A supervisor therefore learns that it will not adopt its descendants,
rather than believing it will. The dinit supervisor calls
`PR_SET_CHILD_SUBREAPER` only when built for `__linux__`, which Kandelo
never defines, so its build does not depend on the missing feature.

POSIX has two more orphaned-group rules that Kandelo does not apply yet. A
member of an orphaned group is not stopped by a default-action SIGTSTP,
SIGTTIN, or SIGTTOU, and its background terminal reads and writes fail
with `EIO`. `docs/posix-status.md` lists this gap under `exit()`.

### Owned command families (jobs)

A host can launch a top-level process as an *owned job*: one identifier that
names that process and every descendant it creates. `host/src/owned-jobs.ts`
holds the record, and both kernel workers wire it the same way. `fork`,
`vfork` and `posix_spawn` add the child to the family before the child's
worker launches, so ownership cannot be lost in the gap. `exec`, reparenting
and `setsid` do not remove it.

The record carries a bounded tail of the family's combined stdout and stderr
(256 KiB), the root's exit status, and 64 jobs per kernel at most. Cancelling a
job sends `SIGKILL` to every live member and retries across launch and exec
gaps. `terminationObserved` turns true only after every member has exited, its
process worker has detached, and the remaining family records have been reaped
through the host-owned reap path above. A guest parent inside the family keeps
normal `wait()`/`waitpid()` semantics while the job runs.

A failed fork or spawn launch remains in its owned family until Rust has
removed the child and the host has detached its Worker resources. Launch
rejection alone is not proof of exit. Pending-child completion runs even if
the parent's syscall channel has retired, so cleanup cannot be dropped when
the parent exits during asynchronous Worker creation. Both host adapters
update the job ledger from the completed rollback notification.

A record outlives its family so the host can still read the tail and the exit
status after the command ends. A spawn that fails before its root launches
keeps no record: the start is refused, and the identifier stays free.
Releasing a job forgets the record and frees both the slot and the identifier.
A release is refused while any member is still live, because forgetting a
running family would discard the guarantee that every member really
terminated. The 64-job limit therefore bounds the families a host holds at
once, not the families it may run over a session: a host that runs thousands
of commands releases each one when it is done reading it.

Owned jobs are a host primitive, not a browser feature. `BrowserKernel` and
`NodeKernelHost` both accept `spawnFromVfs(..., { ownedJob })` and both expose
`readOwnedJob(id, offset, limit, cancel)` and `releaseOwnedJob(id)`. The WebMCP
`kandelo_run_command` tool is one consumer; see `docs/webmcp.md`.

### Host PTY output

Node and browser workers attach the host's PTY output forwarding before an
ordinary or grouped process starts. When a child inherits a PTY slave across
fork, its writes reach the same master as the parent's writes. The kernel
owns the descriptor and PTY buffers, and the host forwards bytes from the
master.

### Activity terminal ownership

Browser activity launches allocate a fresh logical PTY and attach the normal
configured login/shell with an owned-job identifier before it can fork.
The shared Node/browser `OwnedJobs` ledger already follows fork, exec and
reparenting; a zero timeout now expresses an interactive family with no
scheduled deadline. Cancellation still drains the entire family, observes
all exits and exact worker detachments, reaps the family and requires explicit
record release. If the original owned login/shell exits, the logical PTY
remains ended instead of restarting an unowned login outside that family.
Replacing an activity closes that dedicated terminal only
after those fences; other terminals remain separate. Raw terminal input is
not a process-control API, so graphical games are cancelled through ownership
rather than simulated Ctrl+C input. No guest ABI or syscall changed.

### clone() (threads)

1. User calls `clone(CLONE_VM | CLONE_THREAD, ...)` → kernel returns clone request
2. Host asks the kernel to reserve one dynamic pthread control slot in the same process address space
3. Host grows the process `WebAssembly.Memory` only far enough to cover that slot
4. Host spawns a new worker that shares the parent's `WebAssembly.Memory`
5. Thread worker runs `centralizedThreadWorkerMain`, calls `__wasm_thread_init` to set up TLS
6. Thread starts executing the given function pointer with the given argument

Threads share memory with the parent (CLONE_VM) but have their own channel, fork-save scratch page, and TLS/control page.

Rust allocates the exact TID before the detached host Worker launch. Every
late launch outcome keeps cleanup authority for that allocation, including
after teardown completed the caller's mailbox or exec replaced its image.
Cleanup enters a fresh canonical kernel scope without requiring the old
mailbox to remain pending. Publishing a clone result separately requires
the same frozen request, channel object, registration, Memory and Rust exec
generation; Rust commits exec before the replacement host registration.

A successful callback that attached its thread transfers ownership to the
host Worker registry, including a job-control-deferred Worker. If the parent
result becomes stale afterward, the host keeps that thread's channel until
ordinary generation teardown and cooperative exit release it. Revoking the
channel here would prevent the Worker's memory-quiescence acknowledgement.
Only unlaunched, rejected or unattached allocations use clone rollback.

Rollback removes only the exact attached channel and TID. It clears a
parent-TID word only while that word still names the allocation, preserving
replacement task state. A terminal creator-gate refusal has a private error
identity and is classified only after rollback succeeds. A still-pending
caller receives failure; genuine Worker failures remain diagnostic and
uncertain rollback remains fatal. Node and browser share this path without
a guest ABI or channel-wire change. Cross-engine lifecycle and memory
acceptance remains required for the combined graphics candidate.

Maintainer decision D-59 approves an exec/exit-only boundary for inherited
native Wayland connections after multithreaded fork: reject their use and
cleanup loudly rather than traversing a peer's interrupted native graph.
The parent connection and exact kernel resource ownership must remain
intact. Detector and regression work is pending; ordinary Wayland cleanup,
single-threaded/fresh-child graphics and the remaining acceptance criteria
are not waived. See the current shipping decisions in
[`graphics/compatibility-v1.md`](graphics/compatibility-v1.md).

### Compiled module sharing

Every program a process runs is a `WebAssembly.Module` compiled by the
dedicated kernel worker and posted to the process worker (and, for threads,
to each thread worker). V8 and JavaScriptCore keep one copy of a module's
machine code however many workers it is posted to, while each separate
compilation of the same bytes makes another copy (measurements below;
SpiderMonkey was not measured). Compiled code is the dominant browser
cost for large guests — SpiderMonkey caps all JIT and Wasm code at 2 GiB per
content process — so the kernel worker shares a compiled copy across launches
with the same executable identity.

`WasmModuleCache` (`host/src/wasm-module-cache.ts`) is that compiler. One
instance belongs to each `CentralizedKernelWorker` (`kernelWorker.wasmModules`)
on both hosts:

| Launch | Module source |
|---|---|
| Host `spawn`/`spawnFromVfs` (top-level) | `programModule(bytes)`; a `CompileError` answers the request with `ENOEXEC` |
| `posix_spawn` final target | `programModule(bytes)` |
| `execve`/`execveat` | `programModule(bytes)` |
| `fork`/`vfork` | the parent's module; a fork never compiles |
| `clone` | `threadModule(programBytes, patchWasmForThread)` |

**Identity comes from the prepared executable.** The optional
`kernel_exec_target_content_identity` export describes the complete read.
For a verified archive member, the kernel derives a portable key from the
archive SHA-256, decoder method, compressed data offset and length, and
decoded length. The key uses a versioned domain and is independent of the
URL, inode, and filesystem format. A raw Zstandard asset starts at offset
zero. The kernel returns a key only when all observed bytes came from the
same authenticated extent. Compiling the same bytes from an unrelated
source may yield a separate cache entry.

Ordinary kernel-owned files use their file version scoped to the kernel
instance. Hard links share the underlying file's version. Writes and
truncations retire the version. A verified standalone lazy file keeps the
same version when its bytes are fetched and stored. An executable without
a kernel identity gets a local ID for its admitted byte buffer. Separate file
copies or separately supplied buffers can compile separately, even with equal bytes.
The running process keeps its module and template ID so fork works after the
last name is unlinked. The cache keys the program and thread variants
separately using the same executable identity. When the thread patch leaves
the bytes unchanged, the thread module is the program module itself.

**Admission is never skipped.** Exec and spawn read the current target on
each launch. The cache reuses compilation and recognizes verified archive
extents and unchanged file versions.
The ABI marker and artifact-policy checks still run on every launch's bytes
before the lookup, exec permission and set-ID policy are still decided by the
kernel's prepared target, and the process worker still re-runs the artifact
policy and fork-instrumentation validation on the module it is given. A
compile failure is reported to every caller waiting on it and is never
cached.

Within one artifact-policy check, the import declarations, export names,
and custom-section names are read once for the checks that use them. The
program-extension and fork-contract checks share one successful decode of
the detailed fork artifact facts. The same Worker can use the decoded
function signatures when routing the admitted main module's imports. It
also carries the ABI-marker absence from admission to the legacy warning
after instantiation. ABI mismatches are rejected before instantiation.
The Worker uses these facts for that invocation's owned bytes.
See [the fork-child measurements](measurements/2026-11-26-wasm-admission-facts.md).

**Lifetime.** The cache's own index holds each module through a `WeakRef`.
Strong references belong to the users: each process record's
`programModule`, the per-process thread module, and launch continuations in
flight. A module is therefore shareable exactly while some live process
or pending launch holds it and becomes collectable with its last user. Two
launches with the same executable identity share one in-flight compilation.

On top of that a bounded retention window keeps recently used modules
strongly referenced, each for 30 seconds after its most recent use, in two
pools evicted least recently used first. A use is a launch, or the end of a
process running the module: both hosts report each process exit and each
exec replacement to `WasmModuleCache.released`, so the window measures idle
time and a program that runs longer than 30 seconds is still retained after
it ends.

| Pool | Holds | Bound |
|---|---|---|
| small | modules of at most 16 MiB | 16 MiB of Wasm bytes in total |
| large | modules over 16 MiB (the guest `ldc2` at 26 MB, Waybar at 51 MB, Quickshell at 75 MB, the guest `clang` at 110 MB) launched at least twice within the window | 128 MiB of Wasm bytes in total |

A module evicts only modules from its own pool, so one large program never
pushes out the short programs a shell reuses, and many small programs never
fill the large budget. A large module joins its pool at its second launch of
the same executable identity (one archive extent, or one unchanged VFS file
version); a launch without kernel provenance has an identity of its own and
never repeats. Until then the cache remembers only its key, so a big
application run once does not hold engine code after it exits. Once it has
joined, each later launch or exit re-admits it, even when its window closed
while a long run was still using it. The cache remembers at most 64 keys
of each kind. A module over 128 MiB is never retained past its last user.

The small pool exists because weak references alone lose short-lived
programs to the garbage collector between runs: a shell running coreutils
`ls` 20 times compiled coreutils 10–13 times with weak references only, and
once with the window (Node 24, measured).

The large pool exists for big programs a build runs again and again, such as
a compiler driven by `make` or `dub`. With weak references alone the garbage
collector drops such a module soon after each run, so every launch compiles
it again. Measured on 2026-11-26 with Playwright's Chromium, Firefox and
WebKit, one page per engine: the guest C compiler (`wasm32posix-cc` running
the 110 MB guest `clang`) compiled a small C file six times back to back and
twice more after 20 seconds idle.

| Engine | Per launch, weak references only | Per launch, large pool (third launch on) | Engine compiles, weak only / large pool |
|---|---|---|---|
| Chromium | 1,140–1,195 ms | 645–683 ms | 12 / 5 |
| Firefox | 879–1,594 ms | 826–969 ms | 10 / 4 |
| WebKit | 2,549–2,938 ms | 2,434–2,522 ms | 9 / 3 |

The engine compile counts cover the whole page, including `ldc2` runs before
the C compiles. The guest `ldc2` (26 MB) gained little in the same runs: its
module mostly survived between back-to-back launches anyway. With `clang`
retained, the 128 MiB budget has no room for `ldc2` as well, so the least
recently used of the two is evicted. These are single runs per engine on one
Apple silicon Mac.

Its cost is the retained engine code of at most 128 MiB of Wasm for 30
seconds after the last use, next to SpiderMonkey's 2 GiB code arena. That
is engine code memory, not the `WebAssembly.Memory` and `SharedArrayBuffer`
ceilings that `host/src/runtime-memory-profile.ts` budgets. The timer never
keeps a Node kernel worker alive.

A larger large-pool budget is a possible follow-up. 128 MiB cannot hold
`clang` (110 MB) and `ldc2` (26 MB) together, so a build that alternates
between them evicts one at each switch. A larger budget would keep both at
the cost of more retained engine code. Changing the default needs its own
measurement, including engine memory on WebKit.

**Cost.** A verified archive launch hashes only the small identity record
for cache and fork-template lookup. The kernel still verifies the archive
and its reads. The host can use a file version or assign a buffer ID
without scanning the program bytes. Process and thread workers receive the
original program's template ID from that lookup.

An 11 MB synthetic module posted to 8 workers that each instantiated it
and ran every function grew the process by about 140 MB on Node 24, 365 MB
in Chromium and 820–906 MB in WebKit; when each worker compiled the same
bytes itself, the growth was about 335 MB, 540 MB and 1,070 MB.

`NodeKernelHost.getWasmModuleCacheStats()` and
`BrowserKernel.getWasmModuleCacheStats()` return the cache's counters
(compilations, reuse, digest time, retained bytes, and the thread-module
compilations and reuse counted separately) for diagnostics.
`apps/browser-demos/test/wasm-module-cache-threads.spec.ts` uses them to check
in a real browser that three processes running the same threaded program
compile one thread module between them.

## Memory Layout

Opt-in shared-memory groups belong to Rust's `ProcessTable` and `MemoryGroups`, separately from POSIX process groups. The kernel owns admission and budgets, backing resource leases, physical page custody, image roots and replica scratch, shared objects, mapping transactions, barriers and exact retirement. Prepared construction can roll back; live, stopping or quarantined Workers prevent reuse. Old exec-image custody remains distinct from its successor. SDK private-memory growth sends its unsigned page delta through the admitted syscall channel. The kernel's existing storage owner allocates and zeroes frames, retains image custody and publishes the new virtual extent; the SDK does not allocate physical pages.

Shared-object collection during a mapping operation is opportunistic. If a participant holds the notification queue or an exact native observation still pins an orphan, the kernel retains its physical pages and accounting for a later sweep. This retryable condition cannot turn a successful mapping into a fatal operation, including after mapping publication. Invalid storage state remains an error.

Host-adapter 38 supplies raw bounded reads, writes, copies, growth and atomics over a kernel-issued backing resource. These imports bridge separate Wasm memories: the kernel's own pointers cannot directly address the group's `WebAssembly.Memory`. TypeScript retains the actual Memory, Worker and native Promise objects, transports kernel-issued descriptors and reports genuine completion. It does not choose physical pages, reconstruct mapping effects or decide when storage can be reused. Graphics mappings retain their Rust BO/object ownership; host device staging is independent. Program ABI 56 is unchanged. The public Node/browser launch API selects this backend only through explicit opt-in. See [shared-memory groups](shared-memory-groups.md) for the trust boundary, scope and validation requirements.

Host-adapter 33 retains grouped syscall completions in the actual
`ProcessTable`. Rust captures and consumes request flags, permits dispatch,
retains full-width results and prepared signals, and selects publication,
stop holds, native queue observations, interruption, terminal unwind and
discard. A prepared admission can bind its native channel before Worker
construction; it cannot dispatch until Rust starts the task. Completion holds
prevent control/image reuse independently of native pins. Actual thread exit,
process exit and exec commit grant the corresponding terminal authority.
The host binds real objects, copies detached outputs, executes requested
platform effects and reports exact observation settlement. An acknowledgement
releases the completion hold; it proves neither Worker stop nor page reuse.

Each process has a WebAssembly linear memory (shared, up to 1GB by default). The host does not instantiate that memory at the maximum size. It creates the memory large enough for the wasm import minimum plus the main-thread control pages, then grows it after successful guest allocation syscalls or after dynamically reserving a pthread control slot.

```
Address           Region
0x00000000        Wasm data segment (globals, static data)
0x00110000        Global base (--global-base=1114112)
__heap_base       First linker-free byte exported by the program
control_base      Host-owned low control slab
                  - main page 0: fork-save/scratch
                  - main page 1: syscall channel primary page
                  - main page 2: syscall channel spill page
control_end       End of host-owned control slab
brk_base          Initial brk; brk(0) returns this address
mmap_base         First automatic mmap address; normally equals brk_base
...               Guest-managed brk/mmap address space, with dynamic
                  host-reserved pthread slots interleaved as needed
                  - slot page 0: TLS/control
                  - slot page 1: fork-save/scratch
                  - slot page 2: syscall channel primary page
                  - slot page 3: syscall channel spill page
...
MAX_PAGES         End of memory (1GB default)
```

For current binaries, `control_base` is page-aligned from the larger of the imported-memory minimum and the program's `__heap_base`. The host installs only the main control pages before `_start` can run, then calls `kernel_set_brk_base(pid, control_end)` and `kernel_set_mmap_base(pid, control_end)`. `__heap_base` is therefore treated as "first byte available to the host layout" rather than the value returned by guest `brk(0)`.

The Rust ABI declaration in `crates/shared/src/lib.rs` is the source of truth for this layout and is mirrored into `abi/snapshot.json` plus generated TypeScript constants. The main control area uses three Wasm pages: fork-save/scratch, syscall channel primary, and syscall channel spill. Each pthread slot is four Wasm pages addressed from the slot start: TLS/control, per-thread fork-save/scratch, syscall channel primary, and syscall channel spill. Pthread workers share the process `WebAssembly.Memory`; the host gives each worker a distinct dynamically reserved slot and returns the slot to that process's allocator after thread exit.

On ABI 56 the host reads `__tls_size` and `__tls_align` from the executable.
TLS that fits uses the first page. Larger or over-aligned TLS receives an
aligned range after the four pages in the same reservation. The worker
receives the explicit TLS address and length before `__wasm_init_tls` runs.
The full reservation follows the thread's lifetime. Fork reserves the
calling thread's range at the same address in the child and keeps its live
TLS bytes. Separate TLS reservations for all pthreads are scheduled for the
[next program ABI](abi-versioning.md#required-changes-for-the-next-program-abi).

Processes may export `__wasm_posix_thread_slots` to declare their maximum concurrent pthread count. A value of `-1` uses the host default, `0` allows no pthreads, and a positive value sets the exact per-process limit. The kernel worker creation options expose `defaultThreadSlots` for the `-1`/missing-export case. The built-in default is 1024: an intentionally arbitrary high limit meant to avoid pthread availability problems for most programs now that slots are reserved on demand. Hosts can lower or raise it with `defaultThreadSlots` when they need a different resource policy. This limit is a resource-control guard, not a static memory reservation.

`mmap` remains coherent because the kernel has one per-process address-space model for brk, mmap, and host-reserved dynamic control ranges. Automatic `mmap` starts at the process's `mmap_base`, not at the legacy fixed 64MB floor. A usable non-fixed address hint is preferred after rounding it down to the 64KB Wasm page boundary; an occupied or invalid hint falls back to the ordinary first-fit search. `brk` growth succeeds only when the adjacent range is free; if an mmap region or host-reserved pthread slot occupies the next pages, `brk` fails by returning the old break. `MAP_FIXED`, `munmap`, and `mremap` growth are rejected when they would overlap the reserved prefix, legacy host-control range, or a host-reserved pthread slot. `munmap` rounds its length up to a Wasm page before updating both kernel mappings and host-owned bindings. The host grows the process `WebAssembly.Memory` after successful brk/mmap/mremap syscalls and after dynamic pthread-slot reservations so returned guest addresses are backed before user code touches them.

For the earlier allocator tradeoffs and deferred linker/compaction proposals,
see the [May 2026 design record](history/2026-05-30-process-memory-allocation.md).

### Shared mapping coherence

Rust assigns anonymous shared mappings an object ID when they are created.
Fragments carry their offset in that object, so a split or move preserves
the identity of each surviving byte. Fork copies those identities from the
live parent without adding fields to the fork record. Private memory has an
address-space identity that vfork borrows and exec replaces. Grouped mappings
use the owning image's virtual mapping metadata for the same lookup.

For shared regular files, Rust records device, inode and file offset.
Kernel-owned inode namespaces assign new inode numbers or an allocation
generation when a slot can be reused. For host-mounted regular files the
host must keep the identity reported by stat valid while Rust retains the
backing reference. Node satisfies this through the live native file handle,
which keeps an unlinked inode allocated. The kernel owns the reference
lifetime and the host owns the filesystem guarantee. No identity is carried
between kernel sessions.

SysV segment identities include a generation. `IPC_RMID` hides the key
immediately, while the segment's bytes and public ID remain live until the
last attachment detaches. An authorized caller can attach by ID while the
segment is retained, matching Linux.
When an address-range edit splits an attachment, each surviving mirror range
keeps its offset into the segment. The VM syscall implementation in
`runtime-core` publishes writes before changing the address range and commits
the mirror update after the change succeeds. The Wasm adapter supplies the
byte transfers. `shmdt` removes the attachment's remaining ranges and
releases its segment reference once, so it leaves replacement mappings alone.
Growing a SysV fragment with `mremap` returns `EOPNOTSUPP`. The coherence
mirror represents the fixed segment bytes and cannot extend the backing.

`/proc/kandelo/shared_mapping_failures` retains the first eight failed
publication, refresh or fork-inheritance operations, plus total and dropped
counts. Records
identify the phase, process, mapping range, retained backing handle, signed
errno and I/O credit at refusal. Recording uses fixed numerical state and
never retains a resource, allocates memory or changes the original result.
The ordinary procfs read renders the report only when requested. These
failures are distinct from acknowledged writeback loss; a refused snapshot
allocation alone does not establish that file data was lost. Fork records
identify whether refusal happened while preparing retained child state,
rollback bytes, mapping metadata or process-memory writes. A handle of -1
means that no file authority belongs to that record; cohort-only metadata
records have no mapping range. Diagnostics preserve the original error and
never change the inheritance transaction's publication or rollback order.

Peer refresh stages replacement snapshots and guard metadata against the
bounded temporary I/O allowance. A guard borrows its exact old snapshot,
admits any retained growth, and preserves rollback credit in both the live
and temporary classes. All source reads and replacement admissions finish
before the first guest-memory write. Only a completed mapping refresh
publishes its new snapshot, content version and clean stamp; a later failure
restores uncommitted replacements without allocating or consuming another
mapping's rollback headroom. Empty refresh selections acquire no credit and
walk no mapping table. Ordinary owned reads retain their live-I/O policy.

Different processes have different WebAssembly memories, so a pointer store in
one process cannot immediately mutate another process's linear memory. Kandelo
coordinates anonymous `MAP_SHARED`, SysV SHM attachments, and regular-file
`MAP_SHARED` mappings at guest-to-kernel syscall boundaries. For each mapping,
the owner of the bytes compares process memory with the snapshot that process
last observed, merges only changed byte runs into one authoritative backing,
and then imports peer updates into every stale alias in the calling process.
For files the kernel owns, the comparison happens when the mapping can be
observed rather than at every boundary of its own process; see below.
Fork force-publishes the parent before the child inherits the same backing;
`exec`, exit, crash, `munmap`, `mremap`, and `MAP_FIXED` update backing
ownership explicitly.

A fork's child snapshots and mapping nodes retain ordinary live I/O credit.
The child-original bytes needed only to undo a failed commit, and their
transaction vector, use bounded temporary I/O instead. All original reads and
child admissions precede process-memory writes. Failed preparation publishes
no child mappings; a later write refusal restores previously written ranges
before the transaction releases its temporary custody. These two owners must
stay distinct: a child that fits its retained allowance must not be refused
solely because rollback bytes compete for the same live credit.

Who keeps a mapping coherent follows who owns its bytes. The host keeps
anonymous regions and files on host-mounted directories
(`host/src/kernel-worker.ts`). The kernel keeps SysV segments and every file
it owns — the rootfs, the tmpfs scratch mounts including `/dev/shm`, and
memfds — in `SharedMappingTable` (`crates/runtime-core/src/memory.rs`),
which the host drives through `kernel_shared_mapping_*` entry points at the
same points it publishes its own mappings: after `mmap`, at `msync`,
`munmap`, `mremap` and `mprotect`, at the syscall boundaries of a process
that holds such a mapping, across `fork`, and at `exec` and teardown. A
kernel-owned file needs neither a retained host handle nor a per-syscall
cache policy: the kernel pins the inode for its mappings, observes
descriptor writes through a content generation its filesystem advances on
every write and truncation, and writes each publication through to the file.
Pending file-mapping writeback tracks dirty bytes within each cached page,
not just a dirty-page flag. Successful short-write prefixes retire immediately;
retry writes only the remaining dirty runs, preserving later descriptor writes
to other bytes. Generation reconciliation refreshes clean bytes without losing
pending stores and discards stores invalidated by truncation. A mapping's
comparison snapshot advances as its changed bytes enter the shared backing,
even when subsequent writeback fails, so retry cannot replay an already
accepted prefix over a newer descriptor write. Dirty-byte tracking nodes use
fallible shared I/O admission before cache mutation.

Unreleased storage-memory work also admits file-cache page payloads and
cache nodes through that shared budget, reclaims only clean pages on
admission pressure, and prepares replacement pages before publishing a
refresh. If publication cannot admit its next page while a kernel-owned
write-through backing retains dirty pages, it first persists that already
accepted prefix, releases the resulting clean cache, and retries the same
immutable source page once against its advanced comparison snapshot. This
avoids needing a whole mapping of dirty cache in addition to its retained
snapshots. Ordinary publication adds no per-page flush. A failed pressure
writeback retains dirty custody and records the writeback loss; the
unaccepted tail still returns its original admission failure. A retry
cannot replay an accepted prefix over a later descriptor write. Failure invalidation walks resident cache entries without
allocating a logical-page cohort. File publication reads process memory
through fixed page scratch and streams changed runs, retaining accepted
progress if a later page read fails. The optional native comparison borrows
the retained snapshot to recognize an unchanged range. A differing range
still uses page scratch: requiring a second mapping-sized live copy can
refuse publication even though the mapping itself was already admitted. These changes are not in checkpoint
1.13. The subsequent chunk admits retained mapping snapshots,
anonymous backing bytes, fork rollback/replacement payloads and mapping
registry nodes. File mapping preparation runs before VM allocation in the
Rust dispatcher; host registration consumes the prepared snapshot/nodes.
Middle-unmap splits reserve their right-hand snapshot/node before VM
mutation and commit without allocation, using the current comparison bytes.
Remap prepares authoritative bytes before VM mutation and retains the old
tracker until the new process write succeeds. No new host import or kernel
export is needed. The snapshot/preflight prefix passes an actual guest's
8 GiB sparse-window/oversized-map refusal and strict recovery case under a
64 MiB kernel ceiling on Node and all three browser engines.
Subsequent source moves host-driven `munmap` publication before
VM mutation, preserving the old mapping on publication error. Teardown scans
unpublished bytes with fixed scratch after failed publication and records
their loss before dropping the mapping; a failed import alone is not called
a lost store. This detects failure, not guaranteed durability for an unsynced
store under exhausted resources. Checkpoint 1.14 also admits backing-registry
nodes and identity strings before retaining handles. Process mapping tables
include their teardown guard at registration; adapter memory extents are
queried as scalars instead of copied into a map. SysV version nodes have
explicit admission and last-attachment release. Prepared file mappings bind
to the exact process, address and source handle before host registration.
Failed nonfixed process-memory growth rolls back the VM reservation and
preparation before returning `ENOMEM`; an unproven rollback fails the kernel
generation. The rebuilt ABI 51 checkpoint passes the sparse-window/refusal
and strict-recovery regression on Node and all three browser engines.
Broader application acceptance and aggregate storage-memory measurements
remain open; no whole-memory bound is claimed.
A normal guest regression also holds a 512 KiB shared mapping into an 8 GiB
sparse file while streaming 8 MiB of distinct writeback data and filling a
long-name namespace to `ENOMEM`. Reclaim, mutation retry and strict fresh-worker
recovery pass on Node and Chromium, Firefox and WebKit, within a 64 MiB kernel
ceiling. This demonstrates that combined workload, not every simultaneous
resource limit or an aggregate host/engine memory bound.
Successful rootfs/tmpfs truncation and truncating opens, and memfd truncation,
also notify the mapping table before subsequent growth can hide a smaller EOF.
These notifications run after filesystem/backing borrows end and invalidate
pending bytes without allocating teardown or page-selection cohorts.

The other direction, mapped stores reaching descriptor I/O, needs a fence.
A process's stores sit in its own linear memory until something publishes
them, so before any syscall reads or writes a kernel-owned file's content
the kernel *pulls* every writable mapping of that file: it compares each
process's bytes with its snapshot and merges the changed runs into the
file, without writing any process's memory. The pull is publish-only on
purpose. The pulled process may be running on another thread, and writing
its memory back could overwrite a store it made between the read and the
write. One classifier, `descriptor_fence_for` in
`crates/runtime-core/src/memory.rs`, lists the syscalls that touch file
content (`read`/`pread`/`readv`/`preadv`, `write`/`pwrite`/`writev`/`pwritev`,
`sendfile`, `splice` and `copy_file_range` on both descriptors, `ftruncate`,
`fallocate`). `kernel_handle_channel` runs the fence before dispatch and
before any `&mut Process` borrow, for the raw and record transports alike,
and so also before the `pread` that fills a `MAP_PRIVATE` copy. `fsync`,
`fdatasync` and `truncate` fence inside their exports because the host calls
those exports directly too. Operations that name the file by path rather
than descriptor (`truncate`, an `O_TRUNC` open, an exec or spawn target, and
the host's `kernel_rootfs_read_file`, `kernel_rootfs_inspect_read_file`,
`kernel_rootfs_write_file` and filesystem exports) fence every mapped file
instead of resolving the path before dispatch; nothing is done when no
kernel-owned file is mapped. `host/test/descriptor-fence-contract.test.ts`
keeps the classifier's list in step with the host's own list for
host-mounted files. A publication the file refuses fails the descriptor
operation with `EIO`, as the host's `flushSharedBackingForFd` does. Without
the fence a sole writer's store was invisible to `read()` until `msync`,
`munmap`, `exec` or exit, and a later `pwrite` or `ftruncate` could be
overwritten by that store when it was finally published.

Only the process whose syscall is being handled has its memory written,
and then only where the file changed under it. A new mapping joining a
file pulls the existing mappings (it used to publish *and* refresh each of
them, writing the whole range back into processes that might be running),
and a refresh at a process's own boundary writes only the byte runs where
the file differs from the bytes that process last published or imported
(runs closer than 32 bytes are joined into one write). A whole-range write
could otherwise overwrite a store a sibling thread made, after the
comparison read it, to bytes no peer had changed.

Each pull also records *when* it saw a mapping's bytes, so a later pull
can prove a comparison redundant (`CleanStamp` in
`crates/runtime-core/src/memory.rs`). The host keeps a mutation epoch per
process memory and changes it whenever guest code may run on that memory
or the host writes it: a published or materialized syscall completion, a
registered process, an attached thread channel, a kernel-published wait
completion, and every `host_proc_write_bytes`. The required kernel-host
import `host_proc_quiescent_epoch(pid) -> i64` answers that epoch only
while every thread channel of the process sits at `CH_PENDING` and no
vfork child borrows its memory, and -1 otherwise. A thread at `CH_PENDING`
runs only the syscall glue's wait loop, which stores nothing inside a
mapping, and a new thread's channel is zeroed (idle) and attached before
its Worker is created, so a process that reports an epoch has no guest
code running. A pull that read a mapping at epoch `e`, and finds the
process quiescent at the same `e` with no kernel write into the range
since (`KernelProcessWriteLog`), would read the same bytes again, so the
comparison is skipped. Host writes into guest memory are covered: a
completion's output bytes, and anything a host-handled syscall stores
directly into guest buffers, land before the completion is materialized,
which changes the epoch even while a stopped process's completion stays
parked; refreshes of host-owned shared mappings and DRI buffer bindings
write only those mappings' own address ranges, and an address range
belongs to one mapping at a time (`MAP_FIXED` replaces by unmapping first).
A kernel built with the `shared-mapping-proof-verify` cargo feature
compares anyway, traps on a contradicted proof, and counts confirmed
proofs in the diagnostic export `kernel_shared_mapping_proofs_verified`.

When a kernel-owned file refuses a mapping's bytes (for example a full
tmpfs), the loss is real data the program believed it stored, so it is
never quiet. The dirty pages stay on the backing for a later attempt, the
loss is recorded in `/proc/kandelo/writeback_losses`, and it is reported to
the program the way Linux reports a writeback error (errseq): once to every
open file description of the file that existed when it happened, from its
next `fsync`, `fdatasync` or `close`, and once to every mapping of the file,
from its next `msync` (`writeback_loss::note_file_writeback_error`,
`SharedMappingTable::take_writeback_error`). A description opened later does
not see it. The mapping layer's other two inconsistencies, releasing a file
pin that no backing held and a publication pass reaching a live process
without its memory length, can only come from Kandelo's own bookkeeping,
never from a file or a program, so they are fatal kernel faults
(`writeback_loss::shared_mapping_fault`): continuing would free a file under
a live mapping, leak it, or silently skip a process's `MAP_SHARED`
coherence. Mappings of host-mounted files are kept by the host
(`host/src/kernel-worker.ts`) and report a failed writeback the same way, on
Node and in the browser: the host marks every mapping of the file (its next
`msync` answers `EIO` once) and calls `kernel_report_host_mapping_writeback_error`,
which records the loss and marks the file's open descriptions, identified by
`host_fstat` device and inode as for locks
(`writeback_loss::note_host_file_writeback_error`). A descriptor whose own
syscall already fails with `EIO` because of that writeback is not told twice.

A failed kernel-owned synchronization is not successful boundary completion.
Entry failure prevents syscall dispatch and follows the existing recoverable
`EIO` completion path. If synchronization fails after completion output bytes
were applied, those effects remain visible and the channel reports `EIO`;
there is no rollback or syscall replay. Raw error completion makes one contained
synchronization retry, whose ordinary failure is caught before publication.

Host-file mappings add a backend-qualified stable identity and retain the
original fd's host handle for the mapping lifetime. Identity is derived and
revalidated through that live handle, never by reopening its remembered path.
Node uses native device/inode identity; VFS backends scope device/inode identity
to the handle's backend object, so hard links and the same backend mounted at
more than one path alias correctly without colliding with a different backend.
OPFS assigns session-scoped inode tokens in its worker and uses
`FileSystemHandle.isSameEntry()` to unify simultaneous opens. The token remains
attached to a live file object across rename and unlink, while unlink followed
by recreation receives a different token. OPFS stat transport carries device
and inode as integer `u64` values rather than JavaScript `number`/float64.
Dirty mapped data is published before
direct file reads or writes and before a private mapping takes its snapshot;
successful direct writes, truncation, allocation, splice, and copy operations
invalidate or refresh mapped cache pages. `msync`, replacement, unmap, exec,
and process teardown persist dirty pages through the stable handle, including
after the original guest fd is closed or its pathname is unlinked or renamed.

Kernel-owned file mappings are *pulled lazily*. A compositor maps each
client's `wl_shm` pool `PROT_READ|PROT_WRITE`, and comparing every
writable mapping at both boundaries of every syscall cost labwc and sway
with one 4 MiB SFWBar pool about 3,000 whole-pool comparisons a second
during pointer motion, every one equal (6.5 ms of kernel-worker time per
frame after an earlier completion-only skip). A process's own copy is
therefore not compared at its own boundaries any more; it is compared
when something can observe it (`sync_file_at_completion` in
`crates/runtime-core/src/memory.rs`):

- at the *completion* of a syscall of another process that maps the same
  file, which then imports what it published before it resumes. This is
  where every cross-process happens-before edge ends: a process learns of
  a peer's store only through the kernel (a pipe or socket byte, a signal,
  an exit status, a lock, a file write), every such chain begins with a
  syscall the writer made after storing (its `CH_PENDING` store is
  sequentially consistent, so a read of its memory that sees it parked
  sees the store), and ends at the syscall of the reader that consumes
  it. A writer that never makes another syscall is still observed, at the
  reader's next completion. Nothing is needed at an entry: the reader has
  learned nothing new there;
- before the kernel reads or writes the file's content through a
  descriptor (the fence above), when a new mapping joins the file, and at
  `msync`, `munmap`, `mremap`, `MAP_FIXED`, fork, the exec preflight, exit
  (the exit syscall publishes the process's file mappings before its
  memory goes away) and teardown;
- at its own completion only when it holds a second mapping of the same
  file, or when the mapping is about to be refreshed, so that its pending
  stores (including a syscall's output into the mapping) win their bytes.

A pull of a process the host proves has not run since its previous pull
is skipped (the `CleanStamp` proof above), so an idle client costs a busy
compositor nothing, and a client's pool is compared at most once for each
time the client ran guest code. A kernel built with the
`shared-mapping-proof-verify` feature keeps comparing and traps if any
proof is contradicted; it is the evidence that every epoch event is
accounted for, run over the mapping tests and a desktop session. The host
passes `force = 3` (`ENTRY`) to `kernel_shared_mapping_sync_process` at an
entry, which does SysV work only, and `0` (`COMPLETION`) at a completion;
the retired `2` is read as a completion. Host-owned mappings (anonymous
`MAP_SHARED`, host-mounted files) and SysV attachments keep comparing at
both boundaries.

This is syscall-boundary coherence, not shared physical memory. A process that
only performs direct loads/stores does not import peer changes until one of its
syscalls completes; for kernel-owned files its own stores reach a peer at the
peer's next completion without a syscall of its own, and for host-owned
mappings and SysV attachments only at its next syscall. Raw futex waits and
wakes use process-local keys, including inside shared-memory groups. Lock-free
C11 atomics on memory shared across processes require coherent shared pages
inside a shared-memory group. In-kernel memfd shared mappings converge the same
way, backed by the memfd's kernel pages. File mappings on any backend that
cannot provide stable identity return `ENOTSUP`; `MAP_PRIVATE` is unaffected.
File bytes past the current EOF are zero-filled or discarded on refresh/writeback rather than
raising Linux's `SIGBUS`, and writes made outside Kandelo's file syscall paths
are not detected. Large wasm32 snapshot comparisons use safe eight-byte chunks and an exact
byte tail; native and smaller comparisons retain slice equality. Host changed-run
merging can skip equal aligned words, but still publishes only individually
changed bytes. These comparisons do not add dirty-store tracking or omit any
publication boundary, alias or final writer. The boundary scans are on the
syscall hot path; no application performance claim is made without before/after
Node and browser benchmarks.

Libc routes process-shared semaphores, mutexes, conditions, rwlocks,
barriers and spin locks through `kandelo.psync.v1` in both memory models.
Group members use those same kernel transitions even when their Wasm
atomics are coherent. Process-private objects use musl's user-space paths.
Raw futex waits and wakes stay within the caller's process. Outside a
group, lock-free C11 atomics cannot synchronize across processes.

The kernel associates each state entry with its backing object and byte
offset. For files the key includes the device, inode and generation.
Anonymous mappings preserve an object id across fragments and forks,
and SysV attachments use the segment id and generation. A private
fallback is keyed to the address space, including a vfork loan. Grouped
addresses are resolved through the member's mapping metadata. Each
acquire and release crosses the ordinary memory boundary. The releaser's
stores are visible when the acquirer returns, including when completion
pulls bytes lazily from a releaser's kernel-owned file mapping.

The table admits entries fallibly up to a fixed limit. State ends on
explicit destruction or at the end of its backing object's lifetime.
Named semaphores register their temporary inode before publication.
Open handles remain usable after unlink, and state ends on final inode
release. A host-mounted file entry retains the host's session identity
until explicit destruction or machine stop. After restart an initialized
file recreates fresh state from libc's supplied initialization attributes.

Semaphore posts, mutex unlocks and spin unlocks hand state directly to
the oldest eligible waiter. A condition waiter with a shared mutex
moves to its mutex queue on signal, broadcast, timeout or cancellation
and returns only after reacquiring the mutex. For a shared condition
paired with a private mutex in one process, libc reads a kernel
notification sequence before unlocking. The kernel checks the sequence
and parks in one operation. Libc reacquires the private mutex before
returning or acting on cancellation. Rwlocks prefer queued writers to new
readers, and the last barrier arrival releases the round. Robust mutexes
are owned by kernel TID. Each task heads an intrusive list of the
robust mutexes it owns. Lock, unlock and handoff modify that list with
a fixed number of table lookups and no allocation. Thread exit, process exit and exec
walk the list and trigger owner-death handoffs. A stalled mutex stays
held after its owner leaves.

Parks use the normal wait queue and publish through the exact PID, TID and
park generation on both hosts. A parked syscall is a blocked task state.
It does not establish a grouped Worker's execution stop. The existing
retirement protocol still requires the exact Worker fence or a supported
native join before reusing that Worker's storage. Exit and exec retire the
old image's parks, so later handoffs cannot complete retired channels.

Every spawn or exec computes a fresh layout from the target binary's memory
import and `__heap_base`; the brk, mmap, control-channel, allocator, and kernel
metadata state is per-process and is reset when ownership changes. Each
generation receives a newly constructed, exactly sized
`WebAssembly.Memory`. Retired process memories are never zeroed and handed to a
later process: shared Wasm memory cannot shrink, engines retain native backing
stores differently, and `Worker.terminate()` is not a portable ownership
fence.

Each allocator record also owns one opaque execution-admission metadata handle,
shared by its explicit alias leases. An exact lease can reserve at most one
writer admission at a time; reservation and exposure advance its admission
epoch before Memory escapes. Cancellation is allowed only before exposure, and
consuming a lease invalidates its outstanding reservation. Tokens retain only
a weak reference to that exact lease, while retained owner handles contain no
Memory, view, lease or allocator-record reference. Fresh allocations have
distinct owners even when a PID survives exec. Bare `lease.memory` access and
injected construction callbacks conservatively mark the owner unknown; forced
termination poisons all aliases. These flags are sticky. Exposure counts are
cumulative diagnostic admissions, not live-writer counts. This metadata does
not prove writer coverage, quiescence or a clean mapping, and does not enable
scan elision. Production worker/host-writer admission and trusted completion
waits still need a source-bound ownership protocol before any such activation.

Normal exit and exec wait for an exact `memory_quiescent` message from every
process Worker and pthread Worker before dropping host aliases. A deferred
pthread launch has a distinct absence proof: its exact handle is permanently
sealed before any Worker construction attempt. Both hosts may then reclaim its
slot without inventing either `memory_quiescent` or `exec_retired`. The attempt
bit is monotonic and set before factory entry; a constructor exception, null
backing handle, timeout or `terminate()` result never proves absence. Thread
ownership records retain this proof separately from message fences; optional
generation diagnostics count `absentThreads` separately from
`acknowledgedThreads` and report `acknowledged-or-absent` when appropriate.
Batch retirement accepts those exact proofs while a missing proof keeps serial
containment and forced lease retirement. Main-Worker message fences remain actual ACKs. Forced
termination drops the kernel realm's aliases but never makes the backing
eligible for reuse. Whole-host destroy synchronously closes process/pthread
Worker creation admission, waits for every already-admitted async creator to
finish or roll back, then terminates every nested process and pthread Worker.
It finally terminates the containing kernel Worker even if that bounded
graceful detach attempt fails or times out. That realm boundary is the final
release fallback; a false graceful result never asks the main thread to keep a
partially detached kernel Worker alive.

Browser destroy carries the closed creator gate's terminal cancellation into
pending disposable memory allocations. Fork rollback still removes the exact
uncommitted child and inherited host handles before accepting that disposition.
Constructor errors, copied cancellation text and failed allocation-worker
termination retain their failure identity and remain diagnostic.

Every main generation prepares its own exact-handle absence proof before
publication or deferred start. Cold exit, exec and destroy paths may accept that
sealed never-attempted proof instead of waiting for a message from a realm that
never existed. It permanently cancels future starts; a constructor attempt,
unknown handle, timeout or successful native termination cannot create it.
Neither message fence is settled synthetically. Optional retirement diagnostics
retain `mainFence: missing` and report `mainAbsent: true` separately, so absence
cannot be mistaken for guest return. Rollback and final retirement keep the
captured generation even when its numeric PID has an exec replacement.

Main-worker message authority requires both the exact current Worker realm and
the payload's bound PID. Memory/exec fences additionally require an absent
thread discriminator. Browser error/exit messages and interrupt-timer dispatch
use the same PID predicate as Node. Native Worker error/exit events carry no
message PID and retain their separate exact-realm authority. The shared timer
handler already rejected foreign PIDs before scheduling; the entry predicate
adds parity without claiming a former scheduling violation. These checks cannot
manufacture a missing acknowledgement or prove its cause.

An asynchronously launched fork owns its newly allocated Rust child and
pre-publication descriptor mirrors until its host callback transfers custody.
Cleanup uses a fresh kernel entry even if the caller's original mailbox has
completed or its image has changed. A private creator-gate refusal is expected
only after the exact child image and its unpublished mirrors are retired;
matching error text is not proof, and uncertain cleanup remains fatal. A
replacement child registration or image is never removed by numeric PID alone.
The original caller receives a result only while its exact registration,
Memory, pending request and Rust exec generation still agree. A transferred
child retains its independent lifetime when that caller has already woken.
Both host adapters publish job-family custody only after creator admission.
These ownership checks run on fork launch/completion, not unrelated syscalls.

A pthread Worker is terminated when its `memory_quiescent` arrives, except on
JavaScriptCore browsers: there the exited thread's Worker stays idle, holding
its instances, and is terminated with its process (exit, exec, forced
termination or destroy). JavaScriptCore crashes when process memory grows
while another thread destroys an instance of it
([`JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN`](../tests/runtime-workarounds/JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN/entry.md)).
The thread's slot and channel are reclaimed at `memory_quiescent` on every
host, or after sealing a never-attempted deferred launch. Node may also reclaim
an individually joined thread slot after the returned backing handle's
termination promise fulfills; that platform join is not reported as a Worker
message ACK. A constructor that attempted then threw provides no returned
handle to join. Node retains that exact ownership row and slot until whole
process containment, rather than turning a resolved no-op into a join proof.

The allocator applies a hard live-address-space count and samples a live-byte
admission budget before each new allocation. Uninstrumented
`WebAssembly.Memory.grow()` does not call JavaScript, so simultaneous live
memories can grow past the aggregate byte budget until the next allocation
observes their current lengths; each memory's configured maximum remains its
hard growth cap. A truly hard aggregate cap would require reserving every
memory's theoretical maximum or mediating/instrumenting growth.

Recently retired generations contribute to a separate short admission
threshold. Crossing that count or byte threshold pauses later allocations, but
does not reject retirement: one already-grown backing or several already-live
generations exiting together may overshoot it. JavaScript cannot hard-bound
engine-native backing that an engine has not reclaimed. `FinalizationRegistry`
and a coalesced 4 MiB ordinary-allocation pressure hook provide telemetry and
an engine-reclamation nudge only; neither is correctness or capacity
authority. The pressure hook stays enabled because the controlled Node churn
negative control has intermittently retained history-proportional resident
memory when disabled, while enabled runs have reclaimed consistently. Other
disabled runs collected in a later large step. These observations are
engine-specific evidence for the default, not a collection guarantee. The
dated Node, Chromium, Firefox, and WebKit measurements and their limitations
are recorded in
[`docs/measurements/2026-07-28-process-memory-retirement-rss.md`](measurements/2026-07-28-process-memory-retirement-rss.md).

Fork first checks live-memory capacity and the retired-generation count and
byte thresholds synchronously. If retired debt is already saturated, fork
returns `EAGAIN` before constructing or copying another address space. It
cannot wait asynchronously at that point: a sibling thread could mutate the
parent memory while the caller yielded, changing the purported syscall-time
snapshot.

Once admitted, the host captures the parent's current memory length before the
first asynchronous host operation. The current source candidate acquires and
populates a fresh shared backing directly on Node and every browser engine.
It no longer selects WebKit's disposable construction factory, whose separate
collection realm reproduces native reservation refusal in controlled tests.
The optional asynchronous allocator boundary still charges its temporary
snapshot and pending child backing, including concurrent pending allocations,
and rechecks guest growth before publishing a constructed memory. Native
constructor exhaustion maps to `ENOMEM` without changing unrelated errors.
Machine shutdown closes creator admission before draining admitted work.
If Rust exits a fork child while replay readiness is pending, the exact
process-exit owner cancels that replay with its already-published teardown.
Both hosts join that teardown instead of rolling back the exited child.
A prior worker or protocol failure still wins; a synthetic Worker exit or
matching error text cannot supply this ownership. The same cancellation is
rechecked after readiness and after asynchronous launch-state queries.
When that owner cancels pending replay, it marks only the exact child as
intentionally retiring before yielding. Cancellation can wake guest glue
before a queued Rust retirement marker is written. Fence listeners remain
active; an expected cancellation must not become a second crash report.
This handoff is enabled only for ordinary fork. A vfork borrower's existing
lifetime completion and address-space containment protocol remains its owner.

The browser construction factory preserves the closed creator owner's private
cancellation reason for pending allocations and admitted preparation that
resumes after disposal. Only that private reason is expected shutdown; copied
error text, constructor failures and failed Worker termination remain visible.
Allocation failure diagnostics retain the original error alongside context.

This preserves the syscall-time snapshot even if a sibling thread execs while
the child Worker is prepared. The child copies the current length, not the
configured maximum, because `memory.size()` and the accessible address-space
boundary are part of the state fork duplicates. Pthread workers
share the owning process memory plus that process's thread allocator. A fork
child does not inherit dead parent pthread slot reservations. Correctness must
not depend on page reloads, context resets, periodic kernel resets, or garbage
collection reclaiming retired shared memories.

### Pthread slots and fork

POSIX `fork()` from a multithreaded process creates a child with exactly one live thread: the caller. The child copies the parent's memory bytes, but the host must not restart or retain every parent pthread worker.

The dynamic slot rules follow that POSIX shape:

- fork from the main thread copies memory and kernel process state but inherits no dynamic pthread slot reservations;
- every fork resolves the caller's linked-frame anchor before allocating the
  child and carries it in a `ForkLaunchRequest`; pthread requests additionally
  carry `fnPtr`, `argPtr`, and the caller's exact slot range;
- after `kernel_fork_process` creates the child kernel process, the host calls `kernel_reserve_host_region_at(childPid, slotStart, slotLen)` to retain only the caller's copied pthread slot;
- the child worker uses the copied pthread fork-save buffer and enters the saved pthread function before `wpk_fork_rewind_begin` replays to the fork call site;
- all other parent pthread slots become ordinary copied memory bytes in the child and may be reused later by child `brk`, `mmap`, or new pthread slots.

Retaining the caller slot instead of migrating its TLS into the main control prefix keeps fork replay simple: `wpk_fork_rewind_begin` restores the saved `__tls_base`, `__stack_pointer`, and other mutable globals exactly as the calling thread wrote them. The cost is one retained 256 KiB address-space reservation for fork-from-pthread children.

### Process byte-transfer preflight

`HostIO::proc_validate_range` carries an explicit guest access direction.
The kernel/host import checks the complete virtual range and, for grouped
images, the required page rights without copying a payload. Scalar and
vector reads preflight output before consuming descriptor state and recheck
on retry; entropy rechecks its remaining destinations on each resumed turn.
Grouped scalar I/O uses the Rust guest-address path for every buffer size.
Writes gather from readable memory, so a read-only source remains valid.
Preflight is an observation, not a lease: actual byte transfers validate
again. Mapping publication is serialized through the kernel worker; logical
C memory growth can append pages but cannot revoke existing permissions.

Generic grouped output plans and frozen retries check write authority before
kernel effects. `runtime-core::guest_recvmsg::GuestRecvmsg` copies caller
metadata, resolves the exact socket/OFD, observes bounded output shape from
kernel-owned queue metadata and preflights before receive. The Wasm adapter
ends its active retry binding before the owned result publishes fields and
SCM_RIGHTS descriptors, so publication cannot accidentally target the parked
carrier's OFD. A stale process/image refuses publication and releases its
owned references. Name/control checks cover only the possible kernel output
prefix; caller inputs, padding and unused capacity are not output buffers.
DRI/GL output probes use explicit write preflight instead of reading an
allocation sized to the output; KMS inputs explicitly request read access.
Generic input and captured-length faults remain EFAULT before kernel effects. These observations do not promise that a later failing
host callback or concurrent writer can be rolled back.

### Heap initialization (brk)

The kernel's `MemoryManager` tracks `program_break` per process. On every `spawn` and `exec`, the host parses `__heap_base` from the new program's exports (`extractHeapBase` in `host/src/constants.ts`), computes the low control slab, and calls `kernel_set_brk_base(pid, control_end)` *before* the new worker can issue its first syscall. The new program's first `brk(0)` returns the first guest-managed byte after host control memory, so musl's malloc places the heap above the data, shadow-stack, and host control regions.

The kernel's hardcoded `INITIAL_BRK` (16MB) is a fallback for binaries that don't export `__heap_base`. Programs built with our SDK always export it, so the fallback is rarely used in normal operation. `fork` correctly inherits the parent's brk, mmap base, max address, reserved prefix, and mappings via the kernel's process-state serialization; `exec` resets them (POSIX-correct) and the host installs the new program's computed layout.

### Prepared address-space metadata

`memory::change` owns one-shot staged `mmap`, `munmap`, `mprotect`, `mremap`
and `brk` metadata. Preparation retains baseline and proposed metadata under
admitted I/O credit. Commit validates the exact manager, baseline, file
references and offsets, then moves the proposal without another allocation.
Cancellation drops its snapshots and never restores old metadata over newer
state. The grouped coordinator stages backing and supported device effects
behind the all-replica barrier before publication. Ordinary operations leave
this staging owner empty. The idle manager holds one optional nonzero 64-bit
transaction number; snapshots allocate only during preparation.

## Filesystem

Kandelo-provided images use the [FHS layout](filesystem-layout.md).
Image builders own installed guest paths, aliases, configuration and state
placement; the kernel does not repair an image's hierarchy after boot.

### Who owns what

The kernel owns the machine's filesystem namespace. Every path a guest names
is resolved by the kernel (`resolve_namespace_path_from` in
`crates/runtime-core/src/syscalls.rs`, which follows symlinks and `..` against
the kernel's own metadata) and then dispatched to the authority that serves
it:

| Prefix | Authority | Module |
|--------|-----------|--------|
| `/` (everything not listed below, `/var/log` included: capped at `VAR_LOG_BYTE_LIMIT`) | in-kernel root filesystem built from the VFS image | `crates/runtime-core/src/rootfs.rs` |
| `/tmp`, `/run`, `/dev/shm` | in-kernel tmpfs | `crates/runtime-core/src/tmpfs.rs` |
| `/dev` (except `/dev/shm`) | kernel devfs and virtual devices | `crates/runtime-core/src/devfs.rs` |
| `/proc` | kernel procfs | `crates/runtime-core/src/procfs.rs` |
| a host directory mounted beneath `/` | the host, one path component at a time | `crates/runtime-core/src/hostdir.rs` |

Node.js and the browser behave the same: both hosts hand the kernel the boot
image and neither keeps a filesystem of its own for `/` or the scratch
prefixes. The only host-backed mounts left are on Node: `extraMounts` (host
directories), session seed trees, and a scratch mount at a path the tmpfs does
not own; each becomes a `HostFileSystem` routed by `VirtualPlatformIO`
(`host/src/vfs/vfs.ts`). The browser has none. Cross-mount operations
(`rename`, `link`) fail with `EXDEV`.

Because every authority is in the kernel or reached through it, permission
checks, `nosuid`, sticky directories, `O_EXCL`, FIFOs and AF_UNIX socket nodes
behave the same on all of them. Creating, removing, linking or renaming an
entry requires write and search permission on its parent, and a sticky
directory limits removal and rename to the entry's or directory's owner. On
the ephemeral in-kernel filesystems `fsync` succeeds without host work: they
have no separate durable backing. An opt-in persistent root instead flushes
its Rust-owned journal through the host storage adapter and reports failures.

Rootfs directory entries retain a creation cookie until their name is
removed. A second budgeted AVL index resumes `getdents64` by that cookie,
so deleting or renaming returned entries cannot shift unread entries out
of a stream. Both indexes are allocated before a namespace transaction
commits. Synthetic root mount points reserve fixed prefix positions;
callers must treat all returned directory cookies as opaque. Cookies are
runtime state, rebuilt with the directory tree at boot; directory file
descriptions do not survive a machine reboot.

Persistent-root `statfs` computes the canonical composed-checkpoint footprint
from live inodes, retaining allocations held by open descriptions or
shared mappings after unlink. It uses the mounted block and inode ceilings,
counts sparse data and indirect pointers through a bounded journal iterator,
and includes directory packing and the in-body deferred-file section. It does
not build an export image or collect a file-sized block list to answer a
free-space query. The directory counter needs only the at-most-16 padding
regions created before the writer switches to its directory index; later
padding is not reusable under that writer policy. These are logical filesystem
statistics, not the immutable base and journal's physical storage usage or the
host's quota. The allocated-block total is cached: successful writes charge
their accepted prefixes, and namespace commits install their preflighted total
after updating the live tree. Truncate, final inode release, and verified-file
materialization invalidate it. Cold queries still scan the live filesystem
with bounded scratch; this is not yet a fully incremental truncate/lifetime
allocation ledger.

Ordinary persistent writes plan at most 64 blocks before each cache-sized
chunk, probing visible block ranges in the base image, checkpoint, journal
tail, and dirty cache. They reserve new data and missing single-, double-,
and triple-indirect groups without a file-sized allocation list. Overwriting
allocated blocks remains possible at zero free space; a write requiring new
blocks returns its accepted prefix or `ENOSPC`. Fixed-overwrite writes also
charge holes inside an existing sparse file. Namespace preflight merges changed
names into each affected directory's sorted keys, counts its exact packed
footprint, charges new inode content, and credits victims only when no links,
descriptors, or mapping pins retain them. Deferred records and archive
descriptors follow that same lifetime. A cross-directory rename can reuse a
block released in its source directory without temporarily overcommitting the
disk. Journal or logical-capacity failures leave the live namespace unchanged.
Partial truncation rewrites a boundary block only if it is allocated; shrinking
a sparse hole does not allocate data or pointer blocks. Mapped writeback keeps
the originating storage errno through Rust's page writer and flush operations;
`msync`, `fsync`, and `fdatasync` report logical `ENOSPC` and retain dirty data
for retry after another descriptor reclaims space. The host forwards the
kernel's negative errno for range publication and failed `MAP_FIXED`
publication, rather than converting every failure to `EIO`. Native tests also
exercise partial writes and retry. Persistent verified reads preserve deferred
descriptions and do not charge cached content as new disk allocations.
Whole-system bounds on namespace, recovery, archive, transport, and export
metadata remain unfinished; see
`docs/persistence-durability.md`.

Image loading preserves non-directory hard links as shared inodes rather than
independent copies. This includes deferred files, symbolic links, and named
FIFOs, and keeps both link counts and the shared inode identity when a
persistent checkpoint becomes the next boot image.

Set-ID follows the ordinary POSIX mount model. `/` honours set-user-ID and
set-group-ID bits unless the boot spec declares it `nosuid`; the scratch
mounts are `nosuid`. Image origin, mutability, and first-party status do not
grant or remove authority: root ownership, inode mode, and the mount flag are
authoritative. A custom image's guest root can therefore install, replace, or
create set-ID programs without acquiring any host privilege. One rule is
about the bytes rather than the mount: a deferred file whose bytes nothing
can check loses its set-ID bits when the image is loaded, so a fetched binary
can never become root on the strength of its length alone. A file is
checkable when the image declares its digest or, for a lazy-archive member,
its archive's digest: the kernel refuses an archive whose fetched bytes fail
that digest before extracting any member. The shell image's set-group-ID
`/usr/bin/nethack` is a member of a verified archive.

Guest-visible VFS numbers come from `crates/shared` and are recorded under
`vfs_metadata` in `abi/snapshot.json`. The generated
`host/src/generated/abi.ts` bindings supply open and `*at` flags, descriptor
and `fcntl` values, access modes, statfs flags, file modes, directory-entry
types, seek constants and errno values to the host.

### The in-kernel root filesystem

The Rust VFS resolves paths and checks permissions before dispatching
to the mounted filesystem. KIFS v2 and v3 share the mount interface
for pathname and descriptor I/O, namespace changes, capacity and
sync. Backends implement their own allocation and persistence.
The worker negotiates stat certification after mounting. A mount
without certification uses the ordinary stat syscall.

An activated KIFS v3 saved computer mounts its own positioned volume.
Rust owns the copy-on-write tree of inode records, directory entries and
file block references. File data and metadata consume one logical capacity.
The worker supplies positioned I/O through a Node file or an OPFS handle.
A mounted transaction combines adjacent appends in a bounded kernel buffer
and drains it before installing a new live root. Reads follow that root.
Grouped publication flushes the appended
pages, writes and flushes one superblock, then writes and flushes the second.
The two root replicas recover commits within a volume. Separate generation
controls select a volume during upgrade or compaction. Ordinary v3 boot opens
the selected volume directly. [Persistence and synchronization guarantees](persistence-durability.md#live-writes-synchronization-and-power-failure)

Node and browser boot use the same generation selection protocol.
The worker entries provide their storage handles. The activated
generation selects the format for a saved computer. A format upgrade
stages and verifies a successor before publishing it. Worker runtime
paths use the configured snapshot and writeback capabilities.

On the image-backed path, the worker entry hands the kernel worker the decoded image bytes
(`configureRootfsOverlay`), and `init` calls `kernel_rootfs_load_image`. The
kernel parses the image itself: it mounts the image's KIFS filesystem
(`crates/runtime-core/src/kandelo_image_fs.rs`), walks it, and reads the
image's own description of its deferred files (the in-body `SDEF` section,
`sdef.rs`). An image without that description, one that still carries the
retired `KLZY` section, or one whose metadata declares a different
`kernelAbi`, is refused (`EINVAL` / `EPROTO`), and the boot fails at that
cause; there is no host-side fallback.

On the in-memory overlay path, the kernel keeps the tree's metadata, every guest change, and
every file the guest creates in its own memory. Unmodified file content stays
in the image:
the kernel reads it on demand through `host_image_read`, a positioned window
onto the bytes the worker entry holds (`imageReadFromContainer` in
`host/src/vfs/rootfs-lazy-archives.ts`). Writing to an image-backed file
copies it into kernel memory first unless experimental fixed-overwrite or
resizable persistence is enabled.

The Rust rootfs uses a mounted-filesystem interface for pathname metadata,
symlink reads and pathname-based directory listing. Its two backends are the replayed
legacy namespace and the standalone authenticated volume. Create and
delete permission checks can reuse ancestor search from the current VFS
resolution on either backend. The worker negotiates fast stat using the
active mount's certification capability after mount. If the capability
or the certificate export is unavailable, stat uses the ordinary syscall.

`crates/runtime-core/src/persistent_overlay.rs` prototypes a separate,
append-only durable overlay bound to a specific base-image SHA-256 digest. It
records inode metadata, fixed-size file blocks, and directory-entry changes
in checksummed transactions, publishes them after a storage flush, and drops
an incomplete trailing transaction during recovery. Its experimental file
helpers read unchanged blocks from the base image, journal only blocks touched
by writes, and record logical length separately, so sparse offsets need not
allocate the gap. Recovery keeps file-block locations and digests, not file-block
contents, in memory. Reads verify changed blocks against their digests and keep
at most 64 recently used 4 KiB blocks (256 KiB) in a cache. The metadata and
block-location maps share the admission budget described below, while indexed
checkpoints remain on storage with bounded page caches. This does not bound
all namespace, cache and recovery memory. `host/src/vfs/overlay-storage.ts`
supplies an exact, positioned I/O adapter over the existing Node and OPFS
filesystem backends. `crates/overlay-prototype` is a separate Wasm harness that
connects the Rust journal to this OPFS adapter. Its browser test creates a
named file, writes across base-image blocks and at an 8 GiB sparse offset,
restarts both workers, and checks namespace recovery and wrong-base rejection
in Chromium, Firefox, and WebKit.
Fixed-overwrite mode is selected with
`NodeKernelHost.experimentalFixedPersistencePath` or
`BrowserKernel.experimentalFixedPersistenceName` (on boot or init). It hashes
the loaded VFS image, opens the corresponding journal, and replays changes to
existing image-backed regular files. Writes within their original length enter
a 64-block (256 KiB) dirty cache and are immediately visible to reads. Dirty
eviction, `fsync`, `fdatasync`, and graceful destroy commit and flush these
blocks. A crash may lose writes without a successful flush; a failed flush
reports an error and poisons further writes rather than claiming durability.
One guest write spanning more than 64 blocks is processed in cache-sized
chunks; failure after earlier chunks returns their short byte count.
OPFS quota exhaustion reports `ENOSPC` at the flush or eviction that reaches
storage, not necessarily at the earlier buffered write.
The read cache is separately bounded to 64 blocks. Creation, deletion, rename,
truncation, explicit metadata changes,
growth past EOF,
writes to deferred/digest-declared/set-ID files, and writes to files created
in memory during boot fail with `EROFS` or `EFBIG`. This is an intentionally
incomplete opt-in filesystem contract, not general persistent POSIX storage.
Write-induced mtime/ctime updates are visible during a session but not replayed.
The journal may describe inode and namespace changes, but this mode rejects
them during recovery until rootfs can replay them accurately.

Browser sessions can restore a saved OPFS image through positioned reads with
a separate 4 MiB clean-page cache. First installation streams the composed
image from the Rust writer to a generation file in OPFS in 1 MiB chunks,
with one acknowledged chunk in flight between composer and page. The page
checks each chunk from storage, then publishes a manifest only while that boot
still owns the session, under the same exclusive Web Lock as the write. A
superseded boot cannot publish its staged image; an interrupted generation
without a manifest is reclaimed before the next installation of that name.
Persistent direct and scoped Pages source fetches stage decoded bytes in OPFS
with bounded chunks, and composition reads the source through positioned calls.
Aggregate recovery and whole-process memory acceptance remain unfinished, so
this is not yet general production persistent POSIX storage. Browser sessions use
an OPFS `FileSystemSyncAccessHandle` in the kernel worker;
its exclusive handle provides the single-writer lease and is closed on destroy.
Node sessions use an absolute journal path and an exclusive SQLite transaction
on a sibling `.lock` file. Concurrent Node sessions fail closed. Closing the
connection or exiting the process releases the lock, and the lock file stays
in place for future sessions. Keep journal paths private because both adapters
assume exclusive access by Kandelo. Offsets must
fit JavaScript's safe-integer range. Nonpersistent boots still materialize
source bytes. Journal-tail maps are admitted separately from namespace state;
indexed checkpoints do not retain a location for every changed block in RAM.

Resizable persistence is selected with
`NodeKernelHost.experimentalResizablePersistencePath` or
`BrowserKernel.experimentalResizablePersistenceName`. It supports sparse file
growth and truncation, journal-created files, directory and link mutations,
inode metadata, and filesystem nodes for FIFOs and sockets. Pipe contents and
socket endpoints are session-local. Resizable timestamp writeback persists
bounded batches of inode records; this does not change fixed-overwrite mode's
restrictions. Logical capacity and resource admission failures remain distinct
from host storage quota failures. The full POSIX and release acceptance gates
remain in `docs/persistence-durability.md`.

Both hosts stage compacted journals and indexed checkpoints in separate slots.
The Rust kernel verifies live content and prepares the replacement; the host
flushes, seals and verifies that target before activating it in the same worker
turn. Boot prefers the highest verified generation, while kernel replay still
validates its filesystem semantics. A source-bound seal prevents a rejected
target from superseding later source writes. Failed or ambiguous recovery must
not silently create a fresh computer. If a source still has a nonempty invalid
seal and nonempty journal with a length different from its descendant's source
binding, recovery refuses that descendant unless a verified different-generation
identity establishes slot reuse. It must not reinterpret failed verification as
proof of retirement, or fall through from that unresolved candidate to legacy.
A newer independently eligible candidate may still boot. Empty/missing source
seals retain retirement compatibility; this is not a guarantee against arbitrary
same-length corruption. Live compaction flush-invalidates the reused slot's seal
before touching its journal or index, so an interrupted reuse does not retain a
misleading old seal. Rust owns activation-control encoding, checksums, numeric
and slot validation, generation transitions and selection between the two
control replicas. Node and browser workers use the same bounded, immediate
kernel scratch entry; no JavaScript policy fallback is used. The host retains
control-file publication, repair and close ordering. The source Rust seal
codec also encodes and checks versioned seal headers, validates their numeric
and source-slot fields, and computes streaming SHA-256. Hash contexts are
bounded explicit packets, not retained native handles. The host reuses one
60 KiB read window and one hash courier for the seal's chunk walk; the native
entry fits the existing channel-sized scratch region without raising its
memory ceiling. A capability probe refuses a stale kernel/module as missing
policy, not as corrupt stored data. Hash-context and resource failures never
authorize corrupt-generation fallback. Journal header length and base identity
come from the same Rust parser used by native journal recovery and unindexed
conversion. It
checks the complete header's magic, version and SHA-256 before returning the
identity. A nonempty unsealed journal with a damaged or incomplete header is
refused before activation controls are created or changed. Header resource,
transport and unsupported-operation failures remain distinct from corruption.
The host does not interpret journal field offsets. Checkpoint-index header
inspection shares Rust's native mount parser, including magic, supported
version, checksum, journal boundary, sequence and count-overflow checks.
Rust supplies the conversion threshold and decides whether a checked index
requires conversion; malformed large-index headers are refused before
activation publication. Source-binding eligibility is also native policy.
The host submits bounded evidence about verified predecessors, slot reuse,
source lengths and retirement; Rust returns eligible, stale, superseded or
unresolved, or requests a source-digest check before making that decision.
An ambiguous unverified source cannot become proof of retirement. The codec
retains no candidate table or opaque native handle. Rust also supplies seal
chunk geometry and total length, and verifies observed journal/index/seal
lengths, expected base identity and appended-tail admission. The host submits
only bounded metadata and performs checksum-slot reads and I/O/publication
choreography;
broader candidate selection, fallback retention and cleanup still use shared
host policy; moving remaining portable policy to Rust
and completing the crash/handoff failure matrix remain required. There is no
measured workload-performance claim.

The browser worker registers raw OPFS image, journal, index, seal and
snapshot close obligations before validation or generation publication.
Its storage-close ledger retains provisional owners and sticky close
failures, even when higher-level cleanup logs or loses the wrapper.
Admitted initialization/export operations drain before final storage
closure. A handle acquired late during retirement must be closed or
recorded unproven before that drain finishes. The ledger attempts every
remaining close and cannot acknowledge while a failure remains.
Deferred-spool close rejection is also retained rather than cleared.

A settled persistent `init_error` from the exact current Worker allows
the main-thread proxy to request the existing bounded destroy handshake
before readiness. Only an acknowledged storage close plus successful
realm termination releases its computer/journal leases. Fatal or
transport failure, missing/malformed/rejected acknowledgement, or failed
termination preserves ownership. Old Worker events cannot authorize
cleanup for a replacement. All three browser engines exercise early and
provisional initialization failure, native close refusal and pending
snapshot acquisition during shutdown; these cuts are not a complete
crash-safety or whole-memory acceptance claim.

The host policy has a durable-snapshot crash-cut test that interrupts every
observed storage/activation boundary before and after its effect, including
successful operations whose acknowledgement is lost. It reopens the surviving
bytes through production seal verification and generation selection. The model
tests flush-only and write-through persistence for legacy, sealed and extended
slot layouts, including obsolete-generation cleanup. It does not run Rust
journal replay or simulate arbitrary torn sectors, OS power loss, device flush
guarantees or browser ownership races; real Node/OPFS acceptance remains separate.

Regular-file allocation traversal uses a positioned Rust cursor with three
4 KiB pointer-page slots and no heap-owned block list. It skips absent
indirect branches, clamps ranges to EOF, validates encountered pointers, and
preserves underlying I/O errors. Image loading records a density flag and
scalar allocation total per embedded file, including sparse pointer overhead,
rather than retaining a logical block number for every allocated block.
Journal recovery computes composed totals from positioned base/index streams
before publishing namespace or metadata updates. Accepted write prefixes add
their reserved allocation cost; truncation counts its retained prefix before
committing and changes the scalar only after success. Cold statistics and
namespace capacity preflight use these totals without walking file blocks or
reading image storage. The Rust replay/export APIs receive a borrowed image
reader; it is not retained on an inode or mount. No host storage ABI changed.
Regular image reads, buffered read-modify-write batches and streamed export
reuse one inode and at most three authenticated 4 KiB pointer pages for the
current source file within each synchronous operation. The cursor is
stack-owned, smaller than 16 KiB, and discarded on a file switch or at the
end of the operation. It is not retained per inode or descriptor. Journal-backed
reads share it across their 4 KiB base callbacks. This avoids cycling inode, indirect-pointer and
data pages through a two-page checked-data cache for every emitted block;
it does not increase the configured cache or memory ceiling. Failed pointer
refills do not publish their partial bytes. Container export reads the same
prepared structural plan for both its header and body.
Snapshot sizing uses those scalar totals, with positioned recounts for sparse
immutable protected content. Sparse output allocations are passed directly
into the writer by a repeatable visitor, not retained in a file-sized list.
The visitor validates ordering and EOF before allocating the output inode,
then traverses again to construct it; storage errors discard the unpublished
plan without changing the mounted tree or journal. Dense composed files are
recognized arithmetically from their size and allocation total.
The journal's composed-allocation walk can consume a positioned base cursor
while merging checkpoint entries, metadata-tail overrides, dirty blocks, and
truncate fences. It retains only the next base block, not a copied base list,
and does not request another source block after an early successful lookup.
Sparse write admission and partial-tail truncation use positioned image
metadata rather than searching retained block numbers. Source errors propagate
before the mutation, and fully fenced base ranges do not read the source.
Dense allocation checks retain their arithmetic path. There is no retained
base sparse map to clone during export, and no temporary output block list.
Namespace, recovery, content extents, and aggregate export metadata still need
admission budgets before general bounded export is complete.

The image writer is append-only: it never frees an inode or physical block.
Its first-fit allocation order therefore forms a contiguous prefix, whose end
is the existing total-minus-free count. The writer and finished image no
longer retain allocation bitmap buffers. Positioned export synthesizes each
bitmap slice directly from those scalar prefix counts, including a partial
last byte and zero-filled unused capacity. The on-disk bitmap regions, inode
numbers, allocation order, and format are unchanged. Serialized bitmap regions
still grow with declared capacity, but their bytes need not reside in runtime
memory. Indirect-pointer pages use runs of consecutive slots and arithmetic
pointer values, materializing their little-endian bytes only when read. A page
with more than 64 runs, or an out-of-order insertion, falls back to a single
4 KiB buffer; it does not grow an unbounded run list. This representation
preserves the existing physical allocation order and on-disk pointer trees.
The number of pointer pages and content extents still scales with the output
layout. Their aggregate admission budgets, inode-table pages, and directory
metadata remain unfinished whole-system memory bounds.

Stopping the live journal compactor closes its timer admission and joins any
operation already in flight. Node and browser destruction await that join
before syncing or closing storage, including post-activation legacy-source
cleanup and publication of the active handle set. Disabling a timer alone is
not a storage-release fence. Browser shutdown without storage acknowledgement
continues to retain its writer leases; the join does not weaken that guard.

In-body deferred metadata (`SDEF`) is decoded through positioned reads of at
most 4 KiB instead of first allocating its declared file length. Framing and
field limits are validated before copying field bytes; positive short reads
are completed and underlying storage errors remain typed. The default
admission budget charges at most 8 MiB across record/archive models and their
path, URI, and opaque payload bytes, using portable conservative model charges
of 128 and 96 bytes respectively. Decoding reserves model vectors fallibly;
the writer charges its vector capacities before accepting a description and
uses fallible field copies before creating an output inode. Encoding reserves
its exact bounded serialized size. Malformed framing returns `EINVAL`;
admission or allocation exhaustion returns `ENOMEM`, not logical `ENOSPC`.
This is a metadata admission policy, not an image-capacity or format limit.
It does not include allocator overhead, rootfs namespace/description clones,
container JSON/KLZY, long symlinks, or aggregate recovery/snapshot scratch;
those still need their own admission and peak-memory acceptance.

Image directory loading also streams. One Rust `DirectoryCursor` borrows
names from a 4 KiB buffer; the rootfs walk descends in on-disk record order
with the current path and ancestor positions instead of copying/sorting whole
directories and retaining sibling paths. Each saved position is 144 bytes plus
its path-length field; stack growth and path construction use fallible reserves.
Guest inode numbers and hardlinks are preserved, and the mounted namespace and
export remain name-ordered. Image lookup uses the same cursor while retaining
full-directory corruption validation before returning a match. Source failures
preserve the cursor position; a failed rootfs load resets the partial tree.
This bounds directory-width staging, not the live namespace, traversal depth,
or aggregate memory. The collecting compatibility directory API, including
image-publication policy inspection, still requires separate budget review.

Post-load FIFO registration uses a separate borrowed namespace cursor with
one active path and depth-only iterator frames, not a queue of sibling paths
or a complete list of FIFO names. Trees without FIFO inodes skip that walk.
Reset filters existing registrations by the backing pipe's rootfs device
identity, so unreachable rootfs aliases are removed without traversing a
possibly partial tree, while FIFOs on other mounts survive obscured rootfs
names. Name-reference release preserves open endpoints and their data; closed
unreferenced pipes can be reclaimed. Restoring aliases refreshes cached pipe
metadata from the inode's actual link count. Registry names and prepared AVL
nodes own ordinary I/O credits. Creation, hard links and directory/file renames
prepare copied paths and replacement nodes before the namespace operation;
registry publication performs no allocation. Same-inode rename preserves both
aliases. Rootfs syscall dispatch applies the same live alias updates as tmpfs
and host mounts. Registry restoration stages every missing name, alias mapping,
backing buffer and arena slot before changing registry entries or name counts;
refusal leaves the existing registry intact. During recovery, a bounded
projected walk merges base directory entries with sorted replay changes and
created-inode slot assignments. It stages the future registry, including
pending metadata updates and final link counts, before namespace-credit
exchange or publication. Traversal retains one path and depth bookmarks, not a
copy of the rootfs. Failed preparation releases the staged owners and leaves
the old namespace/registry usable for retry. Publication then retires old
rootfs names and installs prepared names/slots without fallible FIFO work,
preserving foreign registrations and open old backing. This is not an
allocation-free reset or a whole-process memory bound.
Restoration excludes shadowed tmpfs paths and requires matching device/inode
identity before reusing a registration, so a foreign FIFO cannot become an
alias of an underlying rootfs inode. FD metadata operations on named kernel
FIFOs route to their namespace owner, and the cached metadata is refreshed
before final unlink for subsequent open-unlinked `fstat`. Registry path
copies retain I/O credit across nested filesystem/host calls rather than
holding borrowed names into mutable registry storage.

Named FIFO markers have no resident ring buffer until an I/O open. `O_PATH`
and a nonblocking writer refused with `ENXIO` do not allocate one. Before
publishing an endpoint or rendezvous reservation, Rust fallibly reserves the
buffer and charges twice its actual `Vec` capacity against ordinary shared I/O
memory, using the same conservative backing allowance as other I/O owners.
There is no additional named-FIFO payload pool. Admission or allocation failure returns `ENOMEM`
without a phantom peer, waiter or reserved-fd leak. Blocking opens reserve an
fd before preparing data storage. Existing endpoints share one allocation,
including inherited and queued `SCM_RIGHTS` references. Last I/O-endpoint
release discards the volatile data and frees the buffer/credit even if names
or path-only references retain the inode. Logical pipe capacity remains
64 KiB, and neither open buffers nor this memory quota count as filesystem
blocks or OPFS storage. Anonymous pipes and TCP stream rings admit their
backing before publication. Unix stream pairs start with empty rings and
admit backing as writes need it, up to the same 64 KiB logical capacity in
each direction. Growth preserves queued bytes and descriptor barriers, and
read shutdown or final reader close releases the direction's backing.
Pipe arena capacity retains I/O credits while slots are free. Arena and
ring growth admit old and new backing together. Contiguous pair allocation
prepares both slots before publishing either pipe, and descriptor
reservations roll back on refusal.
Host-stdin payload/slot preparation precedes closing the original fd 0.
Impossible descriptor limits fail before that close, and failed later
installation releases the unclaimed pipe and its payload. Unclaimed buffers
have no exposed waiters, so disposal does not allocate readiness events.
Nested DRI/KMS payloads, other guest-pointer/socket/backing storage, wake delivery,
allocator/RSS accounting and the remaining aggregate-memory gates are separate
work; these bounded owners alone do not establish a whole-process ceiling.

Inode arenas have an explicit reservation/publication boundary. Persistent
creation reserves both inode slots and enough free-index capacity before
committing its namespace transaction, then publishes into prepared slots.
Replay reserves all newly described inodes before clearing FIFO registrations
or applying metadata/namespace changes. Ordinary creation and initial-root
allocation are fallible too. Final inode release and creation rollback can
return admitted slots without growing the reclamation vector. Memory
reservation failures report `ENOMEM`, separately from logical inode `ENOSPC`;
reserved capacity is not counted as allocated disk space. A failed preparation
can retain spare capacity, which the shared Rust metadata ledger charges.
The ledger also admits owned directory names before journal publication,
symlink targets, deferred descriptions, archive descriptors, and image JSON.
`rootfsMetadataBytes` defaults to and cannot exceed the smaller of 64 MiB and
one eighth of the configured kernel address-space ceiling on either host.
Temporary metadata reservations have separate headroom of twice that limit.
Image loading uses a fallibly prepared visited-inode/hardlink map in this
temporary class. Its ancestor stack, current and pending paths, and hardlink
component arrays admit capacity before allocating; vector growth admits the
old/new overlap. These owners are released after loading or a reset-on-error,
separately from the retained inode and namespace charges.
The image module exposes the same Rust budget for composition and validation.
Its resident and positioned image loaders preserve the image's own namespace.
Only computer boot adds kernel runtime mount directories; loading an image
for inspection, editing or composition must not create `/run` or reject an
ordinary image file with that name. Both roles share Rust image validation,
namespace loading and deferred-file verification, not boot-only namespace
initialization.
Decoded SDEF fields are admitted before allocation; a resource failure remains
`ENOMEM`, not image corruption or permission to select stale recovery data.
These are modeled charges, not allocator/RSS accounting or a global filesystem
quota: aggregate journal/index admission, FIFO resources and
the remaining recovery/snapshot/writer owners still need admission review.

`/proc/kandelo/fs_memory` exposes versioned, kernel-lifetime admission
telemetry through ordinary guest file reads. It reports current live and
temporary credits, the current live limit, and live/temporary/combined
high-water credits for namespace, ordinary journal, reserved journal
writeback, ordinary I/O and reserved I/O writeback. A shared tracker records
their simultaneous aggregate high water as ownership changes; it is not the
sum of independent component peaks. Refused admission does not increase the
counter; admitted credit can precede an allocation that later fails, so these
remain credits rather than allocated bytes. Credit transfer preserves the
aggregate while promotion/demotion can change class peaks. The shared I/O
pool also serves some non-filesystem owners, such as pipe payloads.

Each budget is sampled separately while the serialized kernel entry owns
execution. A concurrent native caller must not assume a cross-budget atomic
snapshot. Counters are captured before the report allocates its admitted
output buffer; that allocation can fail with `ENOMEM` and affects later
lifetime high water. Peaks survive reclaim, filesystem reset and lowered
limits; they can therefore exceed a newly reduced limit without proving a
new admission violation. A fresh kernel is required for an independent
fixed-profile measurement. Neither the counters nor kernel page counts
measure browser heap, guest memories or composer/codec-worker memory.

Disposable image workers report their own grown native memory in 64 KiB
pages without exposing their `WebAssembly.Memory` to the main thread.
Positioned composition additionally reports retained source/frozen-source
and returned-image byte counts; the normal persistent path returns no whole
image bytes. Its client attaches the page-level manifest admission snapshot
before settling. These counts identify owners, not allocator/RSS bytes, and
separate worker peaks must not be added as simultaneous physical memory.

The browser codec admits at most 16 MiB of module input per private copy.
Inspection can overlap two such copies; this is not a 16 MiB total limit or
an image-capacity bound. Control input is copied through an exact 64-byte
span. Stream input is copied into at most one owned 1 MiB chunk, with an
additional transferred window of at most 64 KiB. Exhausted chunks are
released before awaiting another input. Captured, validated lengths and
fixed-length views keep growable shared backings from enlarging a copy
after admission. Copying does not provide an atomic snapshot against
concurrent producer writes. The producer's original buffers and iterator
retention remain caller-owned and outside these private-copy bounds.

Optional codec memory observations arrive after storage-close processing;
the client invokes its observer after requesting worker termination.
Neither that request nor this diagnostic proves physical reclamation.
Diagnostic failure must not hide a storage error or turn an uncertain close
into permission to delete the staged target.

Both host APIs expose `getStorageMetadataMemoryUsage()`, returning
`used`, `peak` and `limit` for the kernel worker's shared host-storage
metadata pool. These are modeled JavaScript-retention credits, separate
from Rust admission and actual process memory. The saved-image manifest
operation pool and caller-owned results are outside this worker pool.

Snapshot export admits its traversal stacks, visited/emitted inode maps,
declared-archive identities, copied pending names, symlink/deferred metadata
and retained content-source records in the common I/O allowance. Move-only
buffers admit old/new growth overlap before moving owners; refusal destroys
only the unpublished export plan, leaving the live tree available for retry.
Traversal credit releases when planning ends. Content-source credit remains
with the streaming plan until EOF, cancellation, replacement or reset. Writer
inode-table and superblock payloads use the same admitted storage and retain
their credit in the finished image. Inode-table growth is prepared before its
allocator counters change. Materialized writer blocks, compressed pointer-run
vectors, fallback pointer pages and directory-index vectors use the same
move-only buffers. Their map nodes and content-extent records use fallible
prepared AVL entries admitted against that I/O pool, rather than infallible
standard B-tree insertion. Pointer expansion admits both its old runs and new
page before replacement. Materialized blocks retain only their occupied byte
prefix, expanding under old/new admission; emission synthesizes the unchanged
zero tail rather than retaining a full 4 KiB for every small directory.
Directory append, record splitting and indexed-slot reuse prepare destination
growth before modifying existing records or consuming a valid free slot.
Directory-index credit ends before deferred-section sealing;
the finished image retains block, pointer and extent credit until it drops.
The current deferred-section writer candidate prepares each record/archive's
node and actual owned field capacity against the same I/O pool before copying
or namespace publication. The fixed 8 MiB SDEF metadata cap separately charges
actual record/archive counts and field lengths, not phantom vector capacity.
Buffered and streaming serialization share validation and field emission.
Production encoding drains prepared nodes through one admitted 4 KiB packing
buffer; it does not retain a complete encoded section beside its input fields
and output blocks. Removed values retain their credit until their bytes drop.

Pending metadata also reserves 256 KiB of finalization headroom plus the
projected output blocks' concrete map-node charges within the existing I/O
allowance. Preparation reserves only each increment; publication merges it
allocation-free. Encoding releases that reservation before actual output
allocation, while retiring input owners supplies later capacity. The reserve
covers packing, the superblock and a maximum-sized record's output burst;
output-node charges account for overhead accumulated across the whole section.
It is reserved admission capacity, not another resident payload or an increased
profile limit. Declaring even an empty section is fallible and prepares its
hidden inode before publishing the declaration. Subsequent inode creation
prepares backing for the eventual hidden inode without assigning its number or
extending visible table length. Geometric table growth can fall back to exact
required capacity under pressure, still admitting old/new backing together.

Snapshot traversal and identity maps retire before writer finalization. A
failed plan retries once after `ENOMEM` only if reclaiming disposable verified
read/proof and journal-read caches actually releases I/O credit; ordinary
dirty data and authoritative journal state are not evicted. The retry returns
its actual result, including provider failures. These writer changes have
focused native evidence; current Node/browser/product acceptance is separate.
They do not establish whole-system memory bounds or RSS accounting.

Rootfs directory names own preallocated AVL nodes rather than inserting into
a standard B-tree after commit. Preparation first admits the existing
768-byte node model plus twice the owned name capacity, copies the name with
a fallible reserve, and allocates the node with its concrete layout. A null
allocation returns `ENOMEM` and releases both the name and its credit. A
compile-time assertion keeps twice the concrete node size within that model.
Publication only links/rotates prepared nodes; replacement retains the prior
key and releases unused preparation. Removal frees nodes without allocating.
Existing namespace/recovery credit exchanges include that prepared ownership.

Directory lookup, insertion, removal and exclusive successor queries are
ordered tree operations. Forward/reverse iteration uses fixed reference
stacks, no heap allocation, and an exact remaining-entry count so mixed-end
iteration does not repeat entries. Each stack has twice the target pointer's
bit width: an AVL tree of that height would need more addressable nodes than
the target can contain. Iterator lifetime borrows the tree, preventing safe
mutation while its references are live. The only new unsafe operation is the
fallible concrete allocation/initialization transferred into `Box` ownership.
Depth-first namespace traversal saves compact immutable key-range bookmarks,
not full iterator stacks at every ancestor. Resume reconstructs the bounded
iterator paths from those keys. The existing 16 KiB traversal-scratch test
keeps its original bound. Journal maps and other scratch still need admission;
these mechanisms do not establish allocator/RSS bounds or measured speed.

Retained base-directory keys used by journal compaction are admitted too.
They distinguish required base-name tombstones from disposable history.
Rust stores them in an AVL tree with logarithmic lookup/insertion and
logarithmic call depth, independent of filesystem path depth. Each prepared
entry reserves twice its concrete node size and owned name capacity from the
resident metadata ledger. Both the name reserve and the aligned node allocation
are fallible; a null allocation returns `ENOMEM` and releases ownership.
The node is allocated with its exact layout and transferred to `Box` only
after initialization, so normal drop reclaims both children and its credit.
Namespace mutation prepares nodes before journal commit, then links them
without allocating. New directory names and retained nodes are staged against
temporary headroom, then atomically exchange credits with names the transaction
removes. Rejected admission leaves the namespace unchanged; a failed commit
reverses the exchange before returning. Publication consumes the admitted
removals. This lets unlink reclaim metadata at the resident limit instead of
requiring extra resident space for its base-name tombstone. Recovery admits
the retained set before publishing its namespace.
Compaction filters/rebalances existing nodes without allocating and releases
removed entries' credits. These charges do not prove a whole-process RSS bound
or admit the aggregate journal/index state listed above.

Journal transaction publication also prepares its metadata, block-location
and checkpoint-invalidation nodes before writing. These three ordered maps
use fallibly allocated AVL nodes. All record decoding, owned name/value copies
and node preparation precede the storage write and flush. Successful flush
publishes only prepared ownership, cache invalidations and revision scalars;
zero-fence minima reuse their prepared eight-byte values. A preparation
failure returns `ENOMEM` without poisoning the writer or publishing the
transaction, so it may be retried. Storage write/flush errors retain the
existing sticky-failure behavior. Replay propagates node-allocation failures
before changing the mounted namespace or truncating a valid journal.

The transaction encoder validates and computes its entire size before
allocation, rejects frames above 1 MiB, and reserves the encoded output
fallibly. Decoding validates the whole payload before exposing borrowed
records, without allocating a decoded record vector or copying its names and
values. Replay prepares owned metadata only when retaining it, and hashes
file blocks directly from the frame before preparing their location nodes.
Indexed verification and legacy-conversion callbacks borrow record payloads.
Compacted block and metadata index cursors share one fallibly grown frame
buffer capped by the 1 MiB transaction limit. They emit one record at a time
rather than retaining a second pending-record vector; only an emitted
metadata directory key needs a bounded fallible name copy. A malformed record,
count, checksum or fixed-mode metadata record fails before the cursor emits
any entry from that transaction. A failed buffer/name allocation terminates
that cursor with `ENOMEM` without rewriting its source; a fresh cursor can
retry. No throughput or whole-process peak-memory improvement is implied.
Checkpoint metadata-key decoding likewise fallibly copies its bounded name;
the index's two page buffers remain fixed-sized. Journal map iteration and
bounded block ranges use fixed reference stacks rather than heap traversal
buffers. These changes remove post-flush allocation from journal state
publication. Journal map ownership is now charged to a shared profile-aware
state budget, including preparation and retired replacement ownership;
remaining cache/scratch and recovery/snapshot peaks still require aggregate
admission and measured process-memory acceptance.

Journal read-block, dirty-block and metadata-cache slot vectors are now
fallibly reserved at their 64-entry limits before opening can write even a
new journal header. The dirty-file-size table is a pre-reserved sorted
64-entry vector rather than an allocating B-tree. Publication and LRU moves
assert a reserved slot and cannot grow those tables. Resident block payloads
are 4 KiB each; metadata values are at most 4 KiB and cached directory keys at
most 255 bytes. Indexed value lengths are checked before copying. These are
per-journal entry/payload bounds, not measured allocator/RSS guarantees.

Read misses, returned/cached metadata copies, write-block preparation, sync
batches and eviction batches use fallible reserves and copies. Metadata
cache hits clone their result before changing LRU order; a failed miss does
not evict a valid entry. Eviction stages only victim keys and one copied
payload per victim, not two copies. All fallible staging precedes victim
commit, removal and acceptance of the new chunk. Allocation failure preserves
accepted dirty bytes and sizes for read/retry without poisoning the journal;
a large write returns only a prefix already accepted by earlier chunks.
Storage write/flush failures keep their separate sticky-error policy.
Aggregate profile-aware journal/map/cache budgeting and whole-process peak
acceptance remain separate work.

Boot can retry a memory-limited journal through the bounded Rust legacy
converter even below the byte-based conversion threshold. This is permitted
only when Rust reports that the failed recovery did not publish namespace,
allocation-statistic or FIFO changes. The host reads that scalar immediately
after `ENOMEM` in the same kernel entry and attaches it to the rejection;
an unqualified resource error is not retry authority. Rust clears this state
before publication, on reset, and when refusing an already active mount.
The scalar export is included in the branch's ABI 55 snapshot.
FIFO-registry allocation now completes before this publication boundary.
A refusal there can therefore qualify as pristine; once namespace changes
publish, recovery still cannot reuse the kernel after a later failure.

The host attempts at most one conversion for that rejection, into a separate
slot that preserves verified fallbacks. Rust validates and converts the
source, then the host seals/verifies the target and mounts it before selecting
the new generation. Failed conversion, quota exhaustion or rejected target
leaves the source in place and fails closed; a target rejection alone does not
prove source corruption. It must not select an older generation merely
because the newest exhausted memory. A failure after namespace publication
does not qualify and still requires a fresh machine boot. This retry is not
an aggregate memory bound or proof that any live namespace fits its profile.

The current candidate records generation activation independently of seals.
Two fixed 128-byte activation controls bind publication sequence, base digest,
generation, slot and immutable seal digest. Recovery selects only that
identity; a damaged activated seal, index or committed journal does not permit
mounting an older retained journal. Native Rust validation remains authoritative
for journal and index contents. Without controls, unexplained damaged generation
data refuses recovery rather than proving that an older source is fresh.

Before target mutation, selection anchors the current source and repairs both
control replicas. A degraded pair repairs its missing or stale replica first,
never overwriting the sole newest record first. Activation and both control
write/truncate/flush operations run synchronously before guest dispatch. An
unconfirmed activation synchronously poisons the kernel-entry gate before any
queued continuation can run, even though worker termination is asynchronous.
The host retains possibly aliased target handles instead of truncating them.

Activation owners are terminal after publication failure or close. Failed
descriptor cleanup retains one bounded, charged quarantine obligation; further
acquisition refuses rather than losing descriptor ownership or retrying a
potentially reused numeric descriptor. Realm teardown is the final release
boundary when close cannot be proven. Generation metadata charges include
the two controls and their owner.

These host publication changes apply to both Node and OPFS within the
ABI 55 candidate. Earlier prototype hosts that ignore the controls are
not supported writers or downgrade targets. Checksums detect damage; they do
not reconstruct lost data or detect coordinated replay of every control and
data file. Browser flush still does not establish OS/device power-loss safety.
The [durability contract](persistence-durability.md#release-acceptance-map) describes
recovery coverage and the limits of application-level checks.

Journal state has a separate admission budget from live namespace metadata:
both hosts configure the smaller of 32 MiB and one eighth of the kernel
address-space ceiling. Each prepared map node reserves twice its concrete
node size plus twice its owned key/value capacities before allocation; a
metadata record reserves before copying its borrowed name/value. Published,
staged and retired replacement nodes all retain credit until their ownership
drops. Replacement exchanges whole nodes, preserving the credit for the old
key/value until that retired entry is destroyed. Truncation pruning, checkpoint
release, failed preparation and mount reset release the corresponding credits.

The journal budget includes a fixed 256 KiB writeback reserve, unavailable to
ordinary state preparation. Bounded dirty-block/size flushes and at most 64
small inode timestamp records may use it if ordinary admission is full. These
already accepted changes can drain without admitting further writes or new
timestamp owners while the reserve is in use. Timestamp writeback also bypasses
the active-tail limit, like dirty-block flushing, rather than stranding a
pending sync behind admission intended for new mutations. Allocation or I/O
can still fail and must be reported; this reserves admission, not physical RAM.

The 63 MiB active journal tail bounds admission of new persistent mutations;
it is not filesystem capacity. At that bound Rust returns an internal `EAGAIN`
and records a compaction request. The shared kernel worker consumes the request
through `kernel_rootfs_take_compaction_request`, retains the syscall's copied
arguments and existing descriptor retry authority, and asks the live compactor
to run immediately. Both Node and browser wait for that handoff rather than
the two-second background poll. Concurrent waiters share one compaction.
The compactor's ordinary failure backoff does not delay a demand request.

After successful activation, the worker retries the original operation. This
also covers namespace mutations such as create and rename; their path bytes
are retained while waiting, including operations sent as opaque records by
existing binaries. Regular-file `O_NONBLOCK` does not bypass storage
maintenance. An actual compaction failure completes current waiters with its
storage errno (`ENOSPC` for quota, `ENOMEM` for admission, otherwise `EIO`),
without caching that failure for future calls. Existing logical capacity
checks still reject writes that do not fit. Dirty data and timestamp flushing
continue to bypass tail admission, so compaction can drain accepted state.
No journal, checkpoint or activation-control disk format changes.

Rust reports pressure at half the ordinary state allowance or whenever the
writeback reserve is used. Node and browser boot/live compaction consult that
decision even below the serialized-byte threshold. Production resizable
compaction streams its metadata into the target rather than building another
resident metadata map. At activation, retained base-directory keys validate
their checkpoint lookup decisions into existing tree nodes first; only after
all lookups succeed does a no-allocation prune remove keys and release credit.
A lookup failure leaves all keys/credits intact. The convenience Rust
`compact_metadata_into` mode still retains its intermediate metadata within
the same admission limit; production uses the streamed reachable-metadata mode.
Journal cache slots and clean/dirty payloads, retained metadata-cache ownership,
encoded/replayed transaction frames and prepared-publication vectors now share
an I/O admission pool with ordinary and archive verified-read tables, chunks
and streaming verification buffers. The pool also owns retained mapping
baselines and inherited child state, not only disposable cache. Both hosts
configure the smaller of 128 MiB and one eighth of the existing kernel ceiling
(128 MiB on desktop, 96 MiB on constrained). This changes admission capacity;
it neither preallocates those bytes nor enlarges a Wasm memory maximum. A fixed
2 MiB slice is reserved for dirty
writeback cloning, framing and publication scratch; ordinary cache fills cannot
spend it. Accepted dirty data can drain when ordinary admission is exhausted.
This is distinct from the journal-state node reserve described above.

Typed I/O buffers reserve twice their actual vector capacity, retain credit
through consuming iterators, and forbid growth without admission. Frame-buffer
growth admits both old and replacement allocations before copying, preserving
the original on refusal. Cached metadata reserves names and values before
copying them; payload credit lives with the retained cache entry. Failed ordinary
transaction admission happens before journal publication and does not poison
the writer. Physical allocation and storage operations can still fail.

Descriptor heap slots, blocked-FIFO waiter nodes/paths and depth-sized
namespace-walk buffers also use ordinary I/O admission, never the writeback
reserve. Descriptor tables keep three slots inline; this avoids allocating
descriptor storage for stdio, not the separate OFD/process allocations.
Reservations are invisible and noninherited, installation cannot allocate,
and freeing the last occupied heap slot drops its allocation and credit.
Spawn copies and fork restoration admit descriptor storage before child
publication. Pipe/socketpair creation reserves both descriptors before backing
publication; exclusive character-device opens reserve before acquiring their
owner. Namespace traversal prepares ancestry/path growth before consuming an
entry and can retry that entry after refusal.

Open-file-description (OFD) arenas retain ordinary I/O credit for their actual
slot capacity, including free slots. Growth admits old and replacement backing
together; fork restoration grows geometrically with an exact-size fallback.
Preparation reserves an invisible slot, an immutable shared pathname and the
shared mutable offset/status/owner state. Shared owners include conservative
control-block credit and release it only with their final reference, including
queued descriptor transfers. Initial device-sidecar boxes and nested DRI/KMS
metadata, pending flips and completion bytes are admitted too. Prepared
slots do not appear in iteration or child copies, and cancellation drops their
owned credit without publishing a descriptor.

File creation/truncation, host opens, exclusive device claims, socket accept
queue removal and transferred graphics-backing reference acquisition follow
descriptor/OFD preparation. A blocked FIFO open retains its prepared descriptor
through rendezvous; cancellation and process/thread cleanup release both
reservations. Stdio creation and child inheritance propagate admission failure
rather than allocating OFDs infallibly. A failed accept leaves its pending
connection, bytes and queued rights available for a later retry.

Host-backed directory iteration admits a reusable name buffer before advancing
the iterator. A record that does not fit moves that same buffer into its OFD's
pending entry without another allocation; retry preserves the observed inode,
name and type. Admission refusal returns earlier completed records, or
`ENOMEM` if none were produced, without consuming a new host entry. FIFO type
lookup compares the parent/name components without allocating a joined path.
An inherited directory reopens at its shared guest-visible cookie instead of
copying the parent's pending bytes or sharing its process-local host iterator.

Procfs snapshots own admitted output bytes, including foreign-process content
and writeback-loss reports. Numeric, group-list and map formatting writes
directly into that output rather than allocating intermediate formatted strings
or a joined group list. Cmdline/environment output computes its required byte
length before copying. Snapshot refusal occurs before backing/descriptor
publication and propagates `ENOMEM`, not a missing-process answer. Process
inspection borrows process names, walks process records directly and sizes
cmdlines without materializing them in its first pass.

Epoll interest storage, resolved snapshots, poll scratch and event output also
carry I/O credit. Wait scratch is admitted before a new temporary mask is
installed. A terminal preparation error on an existing retry restores only its
matching Active top frame and replacement mask; unrelated enclosing waits are
not popped. Deliverable signals retain the existing dequeue/restore handoff.
Host watched-fd enumeration and nested epoll polling use allocation-free scans;
they do not treat a refused snapshot allocation as an empty interest list.
Nested polling releases the backing-table lock before recursion.

Graphics registry, GEM-handle and KMS-framebuffer maps use fallible prepared
nodes charged to the same ordinary I/O pool. Handle/framebuffer preparation
precedes backing references and host operations; admission refusal does not
publish a partial object. Fork-sidecar cloning and decoding admit their own
maps and queued flips, including space for every future completion. Page-flip
acceptance reserves both the pending record and its eventual 32-byte event
before latching host scanout or advancing commit statistics. Vblank retirement
then appends without allocating, including when ordinary I/O credit is full.
DRI mmap-binding capacity is admitted before VM allocation or host binding;
unmap and lifecycle unbinds do not allocate an intermediate binding list.
Nested GL-query staging is admitted too. These charges cover Rust metadata
and staging, not host pixel buffers, shared-memory reservations or WebGL
resources; they do not by themselves establish a whole-system memory bound.

Each evdev input-ring owner admits and allocates its complete 24 KiB capacity
before an open or fork-state decode can publish it. Its conservative backing
credit follows the final shared ring reference, not an individual descriptor.
Input delivery cannot grow the ring: overflow discards one oldest complete
record, preserves the newest event and latches `SYN_DROPPED`. A checked monotonic
delivery epoch in each shared ring suppresses duplicate fork aliases without
allocating a temporary identity list during event fanout.

Fork/exec descriptor-selection plans admit their sorted alias counts against
ordinary I/O memory; descriptor and OFD entries are iterated directly rather
than collected into extra vectors. Fork output buffers, socket-root and
ownership-rollback plans, and the child's retained anonymous-pipe replay pairs
also carry admission. Output-buffer exhaustion is distinguished internally
from allocation refusal: only the former retries with a larger output buffer.
Graphics sidecar decoding acquires no backing references; successful fork and
spawn acquire them after all fallible inheritance preparation, avoiding leaks
when decoding or later admission fails.

Shared host-handle reference records also own ordinary I/O credit through
prepared AVL nodes. First sharing is fallible, and reference increments check
overflow. Fork/spawn first group their host handles and prepare all new records
and final counts before changing any inherited resource reference. Once other
fallible resource preparation succeeds, publishing the host counts allocates
nothing. Failed preparation leaves existing counts intact; final close drops
the record and its credit. Permanently preopened host streams 0, 1 and 2
have no native close lifetime and never enter this table. Their guest OFD
and descriptor ownership remains ordinary, but retiring an independent root
must not consume another fork family's native-file references for those
reused stream numbers.

Retained SCM_RIGHTS batches own admitted vector capacity through blocked-send
templates, stream/datagram queues, peeks and consuming receives. Template and
peek cloning share one implementation that prepares the complete array before
retaining references or copying guest-visible carrier bytes. Stream ancillary
queue growth admits old and replacement capacity before publishing either
carrier bytes or descriptor ownership. Receiver descriptor-index arrays admit
their capacity before the first fd installation. A control-capacity cutoff
drops excess queued entries in place, without allocating a detached suffix.

Datagram queues and their payloads also retain ordinary I/O credits. Slot
growth admits old and replacement arrays before constructing a new packet;
geometric growth may fall back to the exact required capacity. AF_UNIX reliable
datagrams return `ENOMEM` on admission refusal and `EAGAIN` at the queue limit,
without changing accepted packets. UDP keeps its unreliable tail-drop policy
for a full queue or failed queue/payload admission. Failed payload construction
may leave prepared queue capacity retained and charged; socket destruction
releases it. Existing packet data/order and readiness are not fabricated by a
failed enqueue. Inheritance does not copy consume-once packet queues.

Socket arenas retain ordinary I/O credit for their actual slot capacity,
including free slots. Socket options, historical bound names, device and TCP
policy names, multicast membership/source arrays and legacy accept indices
also own admitted capacity. Default construction, child copies and decoding
are fallible; nested clone failure releases the incomplete copy without
changing the source. The reserved netlink queue field uses admitted owners
too; this is not additional netlink protocol support.

INET binding tables and per-binding owner arrays prepare growth before
replacing a prior binding. Inheritance prepares all owner capacity and grouped
host-network-handle map nodes before acquiring common backing references.
Publishing those prepared binding/reference records does not allocate;
network-reference metadata is released on final close. Production IPv4 UDP
delivery walks copied endpoint records without
allocating an endpoint snapshot or retaining a global-registry borrow across
packet delivery. These serialized routing loops do not mutate the binding
roster while iterating it.

AF_UNIX registry names, map nodes and owner arrays spend the same ordinary
allowance. Bind prepares registration before creating its filesystem marker.
Rename prepares both FIFO and socket registry changes before the namespace
operation, including socket names beneath a moved directory; successful
publication transfers existing socket owners without allocating. A failed
preparation or namespace operation does not publish the prepared rename.
Canonical namespace-resolution scratch remains a separate memory obligation.

Shared accept-queue arenas and pending connection records are admitted too.
Same-process and cross-process connect, and host connection injection, prepare
queue capacity before pipes or client-state publication. Accepted-socket
metadata and arena capacity are prepared before removing the pending record.
Refusal preserves its bytes and queued descriptors for retry. Socketpair
prepares both socket defaults/slots and descriptors before allocating pipes.
String-valued getsockopt outputs and their terminating byte propagate admission
failure before copying the result into guest memory.

Queued SCM_RIGHTS identity counts and promised deferred-cleanup records admit
old and replacement capacities before growth. Destruction enqueues into already
reserved storage without allocating. Empty identity tables release their
capacity; cleanup storage releases only after both pending records and promised
destructors are gone. These bounds do not cover remaining process/address-space
ownership, fixed-ABI wrappers, canonical namespace scratch, wakeup queues
or all other kernel/host owners, including host graphics payloads and engine
reservations.

Legacy guest-byte staging and IPC structure copies use the ordinary admitted
buffer owner as well. SysV message input removes its native type prefix in
place rather than allocating a second text copy. Message copy-out validates
the caller's native type and address arithmetic, then writes a fixed header
and the owned message body without allocating after queue consumption.
Blocked-retry slot arrays retain credit, as do captured SysV send messages;
an existing host-preflight binding accepts its first captured input and never
replaces it on a later retry. Failure to retain the required binding is a
terminal resource error, not a request to reread the caller's buffer later.

Opaque channel records own admitted input snapshots, decoded span/range and
nested-vector arrays, and prepared output-copy plans. Validation errors map
to `EINVAL`; admission errors map to `ENOMEM`, before dispatch. Preparation
admits all eventual copy-back bytes while the immutable record and decoded
metadata are still live. After dispatch, the plan snapshots every output
source before writing any destination, preserving overlapping layouts without
a post-operation allocation. Scratch addresses must remain valid through that
copy-back. No channel, record or caller-native byte layout changes.

Legacy directory-stream arenas and shared immutable path owners are admitted
before host open. Iteration and rewind can retain a path alias without another
pathname allocation. Procfs/devfs listing arrays, copied/numeric names and PID
cohorts carry ordinary credit; failed generation does not publish a partial or
fabricated-empty listing. PID-existence checks query authoritative membership
without collecting a list. Epoll wake-index output validates its capacity and
writes fixed records from its admitted interest snapshot without extra index
or encoded-byte vectors.

POSIX message-queue names, objects, descriptors and operation pins use admitted
prepared map nodes. Creation prepares the descriptor, object and copied name
before publishing any of them; an additional open or pin prepares its node
before increasing ownership counts. Message data and queue slots prepare
before changing order, accounting or notification state. Receiving transfers
the existing payload owner, so the bytes remain charged until their consumer
releases them, including after unlink and final descriptor close.

SysV message/semaphore/shared-memory objects and operation pins also own
ordinary I/O credit. Public IDs, generations and pin IDs are selected without
mutation, then advanced only after preparation succeeds. Semaphore storage,
GETALL/SETALL arrays, message payloads/slots, shared-memory backing bytes and
Wasm semaphore-operation staging use admitted buffers. Logical queue limits
and permission checks remain distinct from memory refusal (`ENOMEM`). These
charges do not change IPC persistence, process-sharing or removal semantics.

Removing a pinned SysV message queue or semaphore set moves its existing map
node from public-ID lookup to generation-keyed retirement. The key has the
same fixed-width representation, so no new node or payload allocation is
needed at removal. Old pins still refer only to their original generation
when the public ID is reused; final release frees the retired node and its
owned payload. Extracted prepared-map nodes normalize their detached-leaf
height before reinsertion, preserving AVL balance across these transfers,
replacement extraction and first-node extraction.

Process mmap and host-reserved-region arrays also spend ordinary I/O credit.
Fixed replacement prepares the projected mapping count before unmapping;
whole removal, trimming and replacement that fit retained capacity require no
new admission. A middle unmap admits its extra record before device unbinds,
and moving mremap admits both the new interval and any old-interval split
before publication. Fork mapping decode owns admitted capacity and restores
address order without allocating sorting scratch. Process SysV attachment
record arrays retain credit through draining and cleanup.

Thread-record arenas prepare after caller validation but before task-ID
allocation or deterministic thread-creation publication. Timer-record arenas
prepare before publishing a new timer; reuse of a free slot allocates nothing.
Host timer-cleanup cohorts carry credit and prepare completely before changing
alarm, notification or timer state. These internal Rust owners do not change
guest/host byte layouts, increase profile ceilings or establish a whole-system
memory bound. Nested signal queues, other process metadata, shared mapping
coherence stores and host bookkeeping remain separate audit obligations.

Process argv/environment and replacement transactions use admitted nested byte
and slot owners. Staging failure poisons the transaction without changing the
live pair; committing a prepared pair allocates nothing. Spawn prepares both
vectors before allocating its identity or applying file actions. Reaping a
retained process-group leader moves its existing metadata into limbo rather
than copying it after teardown. Fork/exec decode and saved fork actions own
admitted buffers, including action paths; applying actions transfers the whole
arena instead of collecting another vector.

CWD shares the same admitted immutable path representation as OFDs. The root
and empty path representations require no heap allocation. Chdir prepares a
new pathname before assignment; fchdir can retain its existing OFD path without
allocating. Supplementary credentials store their existing maximum of 32 group
IDs inline, preserving order and duplicates without heap allocation during
credential transitions or fork decode. Procfs self readlink output uses
admitted copied/formatted bytes.

The ABI 55 candidate makes `kernel_push_argv` result-bearing: zero on success,
negative errno on refusal. The libc import and saved-fork startup check match;
startup exits rather than proceeding with an incomplete vector. Channel-worker
CRT imports do not support that legacy mutation path and return `ENOSYS`
instead of silently ignoring it. Current startup still uses the atomic kernel
metadata-replacement path. Reserved init creation now propagates metadata
admission refusal before publishing PID 1 or consuming a user task ID. These
source/ABI changes require rebuilt SDK/program/image acceptance; a regenerated
snapshot alone does not validate the previously frozen browser checkpoint.

The process registry's inline records and listener round-robin nodes now
spend ordinary I/O credit. A prepared map slot owns both credit and the physical
uninitialized node before task-ID allocation; constructing its final value
does not allocate another node. Fork/spawn complete node preparation before
acquiring inherited machine-wide references or publishing the child. Reaping
a retained group leader reuses its original node for limbo publication.

Removal transfers existing OFD, directory and socket arenas into a private
cleanup owner rather than collecting new close vectors. After authoritative
removal/limbo publication and pruning, Rust streams directory closes before
file closes, drains the already-reserved ancillary-release queue, releases
framebuffer ownership, then closes last-reference network handles and releases
mouse/clipboard ownership. Deferred PRIME releases also destroy their host
backing at the last reference. HostIO supplies the small I/O capabilities;
Node and browser use the same Rust ordering and ownership policy. Test-only
effect collectors do not enter production paths. This does not claim that
unconverted wake/signal or host bookkeeping allocations are already bounded.

Group-signal and terminal delivery walk PID membership using a cursor rather
than allocating a cohort that could fail after accepting input. Listener
selection counts and revisits live targets without temporary vectors; new
round-robin nodes admit before cursor publication, and failure propagates as
`ENOMEM` without returning a fabricated absent listener. Device fanout uses
allocation-free mutable visitors, and wait selection reads the first matching
status before mutating that exact child. Existing priority, ownership and
`WNOWAIT` rules remain unchanged. Actual workload cost is still unmeasured.

Clean journal reads evict old payloads before retrying admission. Verified reads
reclaim local chunks and inactive verification tables, then can reclaim other
read-cache owners while keeping the current verification identity. Journal
cache reclamation uses a nonblocking lock attempt so nested I/O cannot deadlock
on a journal already borrowed by its caller. Persistent writes reclaim clean
read caches at half ordinary I/O allowance before staging another chunk. These
operations never discard dirty data, pending file sizes or journal state.
No workload-performance or process-RSS claim follows from this policy.

Compaction and legacy-conversion mutation batches also admit their slot arrays
and owned name/value capacities before copying. Successful flush releases the
batch payload credit; failed flush retains it with the still-owned records.
Direct journal writes and truncation use the same ownership discipline. Indexed
metadata walks admit their value buffer before visiting a record. Inode-record
encoding uses fallible allocation; bounded timestamp batches and generation
vectors use writeback-scratch admission, so ordinary exhaustion cannot strand
already accepted data and timestamps.

Legacy external sorting admits its prescan, run, cursor, serialization, merge
and copyback buffers. Prescan buffers drop before sorting; run-generation
buffers drop before merge passes; emission batches/cursors drop before index
construction. This avoids retaining all phase workspaces simultaneously.
The 4,096-record sort run and storage formats are unchanged. Native conversion
tests exercise odd/even merge-pass counts under a 6 MiB ordinary allowance,
including source preservation and indexed reopen. These are admission-credit
observations, not process RSS. Rootfs compaction's live-inode planning vector
uses namespace temporary admission before initializing the target journal.

This pool does not yet cover every filesystem allocation. Remaining work
includes caller-owned metadata results and checkpoint-structure ownership,
snapshot/recovery union peaks, FIFO resources and transport bookkeeping. Some
internal allocations remain infallible. Actual whole-process peak and workload
acceptance remain open. ABI stays 51; image, journal and checkpoint formats
are unchanged.

Namespace recovery prepares its final changes and link counts before clearing
FIFO registrations or publishing created inodes. Replay vectors, owned key
copies and iterative directory-graph validation use fallible temporary
admission; graph validation does not clone the namespace into nested maps.
Unchanged names need no new ownership, and value-only updates retain their
existing owned keys. New keys are staged under temporary headroom. Before
publication, Rust atomically exchanges their credits with credits for base
keys being removed, checking both resident and temporary limits. A rejected
exchange restores the old credits without changing the tree. This avoids
charging both old and replacement names against the resident limit during
recovery. It does not yet bound every recovery structure or guarantee that
every live filesystem can reboot at its exact resident budget: the union of
base and live journal-created inodes and their fields remains a separate peak.

Recovery reconstructs created inodes referenced by the final namespace, not
every inode ever described in the journal. A bounded metadata cursor merges
checkpoint and tail records while allowing individual inode lookups between
steps. Cursor buffers have fallible temporary admission and reject oversized
values before copying them. Base indices, scalar updates, referenced IDs,
created descriptors, eligible sizes and allocation totals are also admitted
temporary vectors. Detached directory tombstones may be skipped only after
their parent descriptor has been validated as a directory. Unused inode
descriptors and orphan file-size/block owners still undergo semantic
validation; malformed, unknown or nonregular data owners remain errors.
The highest described inode number advances allocation even when its object
is not reconstructed, preventing reuse against retained journal records.
This removes the deleted-inode reconstruction peak, not the remaining
base-plus-live arena/field peak or unadmitted journal structures. Retained
base-directory keys now use the separately described fallible AVL admission.

A deferred file is one the image names but does not carry: a URL-backed lazy
file, or a member of a lazy ZIP archive. The image records its real size, the
URI its bytes live at, and the SHA-256 digest they must hash to. `stat` and
directory listing never fetch. The first read or exec asks the host for the
bytes with `host_fetch_deferred(uri, ...)`; the host fetches the URI through
its lazy transport (`buildRootfsLazyWiring`), answers `EAGAIN` while the fetch
is in flight, and the guest's ordinary retry finishes the read once the bytes
land. Ephemeral roots check an archive's digest before caching its whole body
and extracted members in kernel memory, without eviction. A digest-declared
member moves out of that cache into its file when the file is materialized,
so one copy of the member stays resident, not two. When the kernel heap cannot
hold the archive, the extracted member or the materialized file, the read
fails with `ENOMEM`; the kernel survives and a later read can succeed once
memory is free. Persistent roots use the bounded
positioned path below. Archives may be sealed into atomic
activation cohorts (`seal.rs`); the kernel verifies the cohort digests when it
loads the image.

`df` reports guest filesystem allocation, not download traffic or host free
storage. On a persistent root, resolving a digest-declared lazy file or archive
member leaves its deferred description in place, so reading or executing it
alone does not charge its downloaded length to guest disk usage. The transport
spools downloaded bytes into a temporary host file: an unlinked file in the
Node session directory, or an OPFS scratch file in the browser. That cache can
consume host storage (and browser origin quota) without reducing guest `df`
availability. Copying the content into a guest-owned file or modifying a
lazy file charges the resulting guest allocation normally. Ephemeral rootfs
and unlimited scratch mounts currently report nominal, constant capacity and
free space; they do not measure live allocation or available host memory.

Persistent digest-declared reads do not turn deferred descriptors into embedded
checkpoint content. The Rust verified-read cache authenticates the complete
file in 1 MiB windows, retaining at most 8 MiB of per-chunk SHA-256 tables
across 64 files and four 1 MiB data chunks. A cache miss authenticates fetched
bytes against the previously authenticated chunk hash before exposing them;
transport bytes are not assumed immutable. Evicting a file's table requires
whole-file verification again. A file too large for one table uses a bounded
verified-window fallback, rehashing the file for each window; that path has
not met a throughput acceptance gate. Rejecting a shared URI clears every
dependent verification proof so prefetch must wait for replacement transport
bytes.

Persistent archive reads do not retain a whole ZIP or decoded member. Rust
authenticates raw archive bytes before interpreting their directory, using a
separate verified-read cache with the same 8 MiB hash-table / 64-object and
four 1 MiB chunk limits. File and archive caches have independent local
caps, not a combined 12 MiB cache cap. Both compete for the shared admitted
Rust I/O allowance; neither local cap reserves extra capacity outside it.
Legacy resources without an expected
digest remain unverified against an authoritative source identity.
ZIP32 directory entries are indexed by filename hash and positioned-header
offset; a lookup still compares the exact filename. The index avoids a complete
directory scan for each new member, without retaining every name or header.
At most 4 MiB of indexes across 64 archives are retained. A new transient index
can contain the format's 65,535 entries; directory parsing uses a 65,557-byte
end-record tail and a reusable 65,535-byte name buffer, not an archive-sized
allocation. ZIP64, encrypted entries, and data descriptors remain unsupported.

Stored members read directly through the authenticated archive source. DEFLATE
members use incremental miniz state, 64 KiB input/output buffers, and at most
eight decoder checkpoints per reader, spaced by at least 1 MiB of output.
Rootfs retains at most two readers; a native unit test limits each reader's
heap retention to less than 1 MiB, excluding allocator overhead. Sequential
reads advance the decoder rather than restarting for every small request.
On a cache miss, those two cached readers can overlap a new active reader
before eviction. ZIP directory indexes, parsing scratch and decoder vectors
have these separate structural limits but are not charged to the shared I/O
allowance or included in its admission high-water report. Count their actual
capacities and overlap separately when measuring filesystem retention.
Backward seeks resume a retained checkpoint or decode the uncovered prefix
again; compressed random access is not constant-cost. URI rejection clears
raw/file proofs, directory indexes, and decoder state together. Activating a
persistent mount also drops whole-archive caches warmed while ephemeral.
This cannot shrink a Wasm memory that already grew before activation.

The 96 MiB stored/DEFLATE integration fixtures stream from private server files
instead of allocating complete bodies, then read through guest `dd`, strict
journal recovery, and a positioned checkpoint under a 64 MiB kernel ceiling
on Node and all three browser engines. These are bounded-path functional
checks, not aggregate peak-memory or sustained-workload benchmarks.
Caller-owned closed-asset bundles and aggregate recovery/export scratch still
need complete ownership accounting. Host URI admission is described below;
it does not establish a whole-process memory bound.
The verified-read limits alone are not a whole-system memory bound. Ordinary
reads preserve deferred archive identity and URI/digest metadata in snapshots;
external resources remain an offline dependency unless separately mirrored.
Ephemeral write-copy-on-write behavior is unchanged.

Persistent roots stage deferred transport in one private temporary byte file
per kernel worker instead of retaining completed resources as JavaScript
arrays. `DeferredByteSpool` serializes downloads, applies the native declared
transfer bound, and streams each response into positioned storage. Native URIs
remain the staging identities; deployment aliases are
resolved only at the fetch boundary and cannot share writable staging extents.
Storage reads and writes use at most 64 KiB per storage call; OPFS uses one
64 KiB nonshared
bounce buffer because kernel destinations can be shared Wasm memory. Retrying
or rejecting a URI reuses its extent rather than appending another complete
copy. Extents grow from received bytes, not the declared maximum, so a short
response cannot reserve a resource-sized hole before the next download. A
growing retry can relocate its prefix with at most 64 KiB of copy scratch;
other URI extents remain unchanged. Retired extents are reclaimed with the
temporary store, not by journal compaction. Only completed transfers become
readable. Rust still verifies lengths,
whole-file digests, and authenticated chunk reads; staging is not a second
filesystem or content authority. Node's local asset responses also stream from
their files rather than first reading a complete asset into a buffer.

Node unlinks the private temporary file immediately after opening it, so its
descriptor owns the bytes until close or process death. This requires no-follow
opens and an unlinkable open temporary file; unsupported platforms fail
initialization. Browser stores live
under `kandelo-deferred-bytes`: a worker holds a per-store Web Lock, and a
separate cleanup lock serializes creation and abandoned-store reclamation.
Cleanup preserves live owners and unrelated entries. A terminated worker's
lock is eventually released; a later open retries reclamation if OPFS has not
yet released its handle. Shutdown aborts active and queued transport work,
closes the backing file, and attempts removal. These are disposable caches,
not recovery generations: they are not synced as guest data, cannot replace
an unavailable deferred source after reboot, and consume separate physical
storage quota. Transport storage preserves `ENOSPC`, `ENOMEM`, and `EROFS`
rather than reporting every failure as `EIO`.

Every deferred `/` fetch, with or without a spool, follows one timing policy
on both hosts (`withLazyResponse` in `host/src/vfs/lazy-fetch-bytes.ts`). A
fetch has two phases with separate deadlines:

- **Preparation** is local work a transport must finish before it can request
  an address. Node uses it for repository-served images: the first lazy read
  resolves every lazy asset in the image in one batch, which can regenerate
  the program index. Preparation moves no bytes, so it has no inactivity
  deadline. It has a 10-minute ceiling so that a wedged resolver fails rather
  than hangs. It runs once and is not retried.
- **Transfer** (the request, its retries, and the body) has a 30-second
  inactivity deadline that starts when preparation ends. Only positive
  received bytes renew it, after the spool, if any, has staged them. Empty
  chunks, response headers, observer notifications, and retry attempts do not.

Either deadline reports `ETIMEDOUT`; with a spool, expiry also releases the
serialized queue. Preparation, fetch, read, retry-delay, and cleanup waits are
abortable, even if a custom fetcher or preparation ignores its signal or
cancellation never settles. Late responses are discarded and cannot publish or
modify staged bytes after cancellation. This cannot force a custom fetcher to
release its own resources, nor interrupt synchronous work that blocks the
worker's event loop.

Because the transport bounds every fetch in flight, host-side readers that
retry `EAGAIN` keep no clock of their own while one is in flight. That covers
inspection, prepared exec, and spawn. They wait for the next settlement and
read again. Their 30-second budgets count only `EAGAIN` with no deferred fetch
in flight, which the deferred pipe does not produce. A reader clock that also
ran during a fetch could only misjudge a slow but healthy fetch as stuck, such
as a long preparation or a large download.
Deferred readers share one settlement signal per active cohort. An untimed
wait holds one promise reaction until that settlement. Timed waits
(`waitForDeferredFetch`) register admitted, removable listeners rather than
adding another reaction to every pending fetch. Timeout or settlement removes
the listener and clears its timer; settlement releases the signal's retained
metadata.
Shutdown closes creator admission and cancels deferred work before waiting for
admitted creators to drain; otherwise a blocked lazy exec could prevent the
normal dirty-file sync from running before forced worker termination. Transfer
cancellation leaves completed spool sources readable through final mapping
publication and dirty-file sync. Only final storage retirement closes those
sources and releases their metadata; late transfers cannot republish entries.

Each kernel worker has one shared host storage-metadata admission ledger,
limited to the smaller of 16 MiB and one eighth of its configured kernel
address-space ceiling. This is a separate, conservative JavaScript ownership
model, not a deduction from Wasm memory and not an allocator/RSS measurement.
URI limits, pending/ready/failed transport slots, queued spool requests, spool
span identities and generation-discovery bookkeeping share this ledger.
Admission precedes retention or storage acquisition and returns `ENOMEM`
without treating the computer as corrupt or silently selecting an older
generation. Serialized inspection snapshots and their decoded URI table
overlap while both owners are charged. Discard, failed admission and final
retirement return the corresponding credit. A canceled custom fetch retains
its pending ownership until its actual completion; cancellation is not proof
that a caller-owned asynchronous operation has released its resources.

Generation discovery streams OPFS directory entries or Node directory reads
instead of collecting an unbounded directory first. A serialized generation
operation admits identifiers before retaining candidate dictionaries or
opening generation files. Failure rolls back its new identifiers; successful
identifiers remain conservatively charged until machine retirement, including
historical identifiers whose files have been removed. Ordinary compaction
reuses its ring slots. There is no fixed generation-count cap independent of
the shared budget. Seal writing, verification and prefix hashing each reuse
one bounded data scratch buffer rather than allocating a new one per chunk.

New positioned-image exports and decoded source staging use a streaming
whole-image SHA-256 descriptor, independent of image length, rather than a
retained array of per-MiB digests. Node and OPFS readers accept either the new
descriptor or legacy chunk descriptors, but reject mixed metadata. Export
flushes and reads the staged bytes back through bounded scratch before
returning integrity metadata; positioned boot verifies the complete stored
image before publication. These checks do not promise continual detection of
storage changes after a verified immutable image has been opened.

Container export streams length prefixes and borrowed metadata-section bytes
directly into the caller's output window. It does not clone the retained
metadata or build a contiguous trailer for each chunk. The original metadata
owner stays charged; EOF and explicit cancellation release the export plan.
This preserves ordinary container loading and the existing byte format.

An experimental `runtime-core::persistent_image` envelope supplies Rust-owned
streaming construction and demand-verified positioned reads for the fast-boot
work. The new `rootfs::load_persistent_image` path mounts its logical VFSI
payload and keeps the bounded verified cache for later file reads and image
export. The source browser composer produces this envelope; the frozen
WordPress checkpoint has not yet been rebuilt with it.
Creation explicitly selects CRC32C accidental-corruption checking or SHA-256
content binding; that choice is recorded in the canonical header identity,
not selected again at open. Both readers retain one source and use bounded,
I/O-admitted data/index caches whose budgets are independent of image size
and checking policy. The core writer owns one target, which may itself be an
exclusive borrow, and returns an identity after flush. The positioned image
module adds bounded stored-byte readback before releasing that identity to
its host caller; crash-safe generation publication remains a separate step.
CRC does not become cryptographic payload
protection because the small header identity uses SHA-256.

The positioned module's streaming writer is under integration. Its host
imports are only positioned source reads and token-bound target size, read,
write, truncate and flush operations. Rust constructs headers and checking
trees, checks stored payload blocks in bounded steps, and refuses a nested
writer operation before retaining any new target. The host retains the
exclusive physical handle through completion or cancellation. Ordinary VFSI
composition remains available and the default image module still has zero
imports. `KandeloImageFs.createPositioned` and its explicit-policy
`writePersistentImageTo`/`exportPersistentImageTo` methods expose this writer
to both Node file and browser OPFS adapters, with separate write/readback
progress. `createFromPositionedImage` can mount its output with an expected
identity and bounded Rust caches. The source browser composer and checkpoint
flow now publish these images through version 6 manifests. New computers
default to CRC32C, with SHA-256 available as an explicit creation option;
reopen and checkpoint retain the recorded choice. Header inspection in the
Rust module admits a saved base using a bounded ordinary prefix supplied by
the host, without another OPFS sync handle or a payload scan. The frozen
WordPress demo has not yet been rebuilt with this integration.

Clean base data/proof pages participate in Rust's shared I/O-pressure and
export/compaction reclamation. Reclamation retains source/identity and cache
records while dropping page storage and its admission credits; rereads must
verify again. Cache growth refusal can reuse an already admitted same-kind
page. It does not evict accepted dirty journal data or turn an actual
resource refusal into successful I/O.

Verified base state uses a separate lock from the rootfs namespace. Each
positioned read holds that owner only through verification and copying, not
through a filesystem walk or deferred-resource lookup. Rust retains one raw
reader adapter; the host must keep its physical file handle/provider alive
until that kernel generation is destroyed. Failed loads and plain-image
replacement clear both the namespace and verified cache. Journal attachment
requires the mounted envelope identity before opening journal/index storage.
The kernel checks the physical envelope length and uses that bound identity
without hashing the complete payload again. Ordinary VFSI mounting and its
existing full-digest attachment path remain available.

Node's `rootfsPersistentImageBinding` and browser
`initFromOpfsImage({ persistentImageBinding })` carry the expected identity
and explicit read-cache budgets to the shared worker. They are mutually
exclusive with whole-image host integrity descriptors. In this mode the
transport does no filesystem caching or hashing: Node reads positioned bytes
directly and OPFS reuses one 64 KiB bounce buffer because browser storage
APIs need an ordinary buffer rather than kernel shared memory. Rust checks
the canonical algorithm, geometry, proofs and contents. Focused Node and
Chromium/Firefox/WebKit tests cover native streaming creation, stored-byte
verification, cancellation and real kernel-worker journal restart. Complete
large-image, pressure and crash acceptance remain separate. The running
WordPress checkpoint uses the existing publication format and whole-image
checks.

The source browser computer manifest's version 6 stores the checked-base
identity, physical and logical lengths, checking policy, journal,
initialization flag and safe-integer generation. Version 6 is the canonical
source saved-computer envelope; the frozen checkpoint still uses version 5's
whole-image digest. The current source rejects
earlier prototype envelopes and recognized future versions without conversion,
archive fallback or source-image recomposition; compatibility with those
prototypes is not a supported contract. Ordinary product VFS image loading
remains supported and is distinct from saved-computer envelope admission.
Unsupported versions propagate as format errors rather than entering metadata
corruption recovery. These are browser publication-envelope changes,
not changes to KIFS, the Rust journal/index formats or guest syscall layout.

Whole-file host inspection uses a bounded ordinary result buffer rather than
retaining every read chunk and allocating another whole-file merge. Node and
browser expose `maxVfsFileReadBytes`; its default is the smaller of 64 MiB
and one quarter of the kernel memory ceiling. Exceeding the allowance fails
with `ENOMEM` without truncation or kernel teardown. Explicit ranges remain
independently bounded to 1 MiB. Refusal diagnostics retain the path, errno
and underlying allowance or allocation failure across the worker boundary.
Executable preflight keeps the existing
program-transfer bound, independent of this inspection setting. Rust owns
followed stat and namespace reads, including host mounts; the host only
admits and copies the returned bytes. A size hint does not establish EOF,
and short reads do not discard later bytes. Published whole-file results
belong to the caller; the allowance is per operation, not a global budget
for arbitrary numbers of retained results. Guest POSIX file reads remain
separate and are not restricted by this host convenience-result allowance.

The archived previous pair is not a recovery replica: it can lack later
acknowledged writes. The new, still-unreleased coordinator separates that
archive from an active binding in `<computer>.active.base.json`. Publication
writes a checksummed prepared record containing the exact source and target
manifests, commits the target primary, then commits the matching active
record before returning success. Both controls identify the same latest
base/journal; neither copies file data. The normal page repairs and activates
a selected pair after native kernel admission but before starting services.
Low-level callers must honor that writable-use fence as well.

Rust owns the prepared/active binding transition rules and selection between
primary, target and source. The browser submits a fixed 64-byte evidence packet
containing versions, generations, initialization state and observed manifest/
content equality; it does not decide which image is newest. Selection retains
no native state and reads no image data. The disposable image-codec worker
runs this policy through the existing native control export and terminates
before returning the bounded result. The host still owns JSON serialization,
manifest hashing, OPFS handles, locks, publication ordering and lifecycle.
Resource and unsupported-operation errors propagate, rather than becoming
damaged-control evidence that could authorize fallback.

Automatic compaction and generation replacement retain their storage ownership
and freshness checks. The browser does not expose a manual checkpoint
controller. User-managed checkpoint and restore are possible future work;
normal persistence uses journal flush and recovery.

One damaged or stale control can be repaired using the other valid current
control. A prepared target has not been exposed for writable use and can
still have a proven fresh source; an active target cannot fall back to an
older archive merely because that archive is intact. Missing or damaged
latest payloads without a fresh copy cause explicit refusal, not reset or
rollback. Journal-header inspection accepts canonical sealed-generation
files after compaction retires the legacy journal; native admission still
decides generation/index validity. Resource and unsupported-format errors
are not treated as corruption. Two lost controls, or coordinated replay of
both controls to an older internally consistent pair, cannot be repaired or
detected solely by these local checksums. This is not a guarantee against
arbitrary storage rollback, browser eviction or OS power loss. Publication
fault coverage and release acceptance remain open in the persistence plan.

Private browser composition bounds patch-text inputs to 1 MiB and transfers
them through at most 64 KiB of image-module scratch per read. Configured assets
use incremental hashes and native chunk writes, with a 32 MiB aggregate payload
limit per composition because their modified builder content remains resident.
These are staging-input bounds, not persistent file-size or logical-capacity
limits. Hash/refusal/cancellation errors discard the private composition before
publication, even when native staging has already consumed earlier chunks.
The host owns response intake; Rust remains authoritative for file operations.

Container export has an explicit native cancellation operation. A failed host
sink releases its admitted plan inside the owning kernel entry; a fatal Wasm
failure does not attempt reentry. Builder iterator cleanup also cancels, using
an exact owner so an abandoned older iterator cannot cancel a newer export.
The additive cancellation export is batched into ABI 55; a host requiring it refuses
an older kernel's export operation before starting a plan. Component limits and
plan cleanup are not aggregate process-memory acceptance.

The separate RXPT metadata stream traverses the mounted tree with an iterative
stack and one reusable path, both admitted against the ordinary I/O allowance.
It retains only an entry-count/length summary between reads, not an encoded
namespace. Each requested range is preflighted before output is touched;
EOF, reset and cancellation release stream authority. This requires the
existing quiescent-export gate: the summary is not a concurrent snapshot of
arbitrary mutations. Lazy-entry enumeration uses the same borrowed traversal
and writes its existing wire format directly into caller memory after
preflight, including size probes and short-output checks. Returned journal
metadata and archive payload copies carry I/O admission with their owners.
These native bounds do not admit the host's decoded JavaScript object cohort.

Resizable journal recovery validates its complete proposed namespace using
virtual inode indices before planning physical arena slots. Only base inodes
with no remaining names, open handles or mapping pins can supply reclaimed
slots. Live base inode indices remain stable. The admitted slot plan reserves
only genuinely additional capacity and supplies the same mapping to staged
FIFO records and namespace publication. After every fallible preparation and
name-credit admission succeeds, publication removes old names before reusing
their directory-parent slots, installs created inodes, and applies the mapped
namespace/link counts. A resource refusal before publication leaves the base
tree intact; it cannot authorize journal fallback or silently reset a computer.

Archive cohort verification borrows the binary payload's descriptor, group
and member fields. Group/member tables spend the ordinary I/O allowance;
canonical cohort identities feed SHA-256 incrementally instead of building a
second identity buffer. Sealing admits each encoded replacement and its
returned table before allocation, with reservations retained through return
and iteration. Archive registration also uses the borrowed codec and admitted
encoded output. Resource exhaustion reports `ENOMEM`, not an authentication
failure or an excuse to ignore a cohort. The wire format, canonical digest
ordering and distinction between malformed and unauthenticated payloads are
unchanged.

Manifest reads check the serialized file size before `text()` or `JSON.parse`.
A shared per-realm 64 MiB conservative metadata ledger admits parse/stringify
overlap across locked operations, with an 8 MiB per-input serialized bound.
The modeled charge is twelve times serialized UTF-8 bytes plus owner overhead;
actual allocator/RSS acceptance remains separate. A manifest can refuse
with `ENOMEM` below the per-file bound when its retained cohort or concurrent
overlap cannot fit. This refusal is not corruption and cannot select an older
generation. JSON serialization estimates escaped output before allocation,
rejects cycles, deep nesting, accessors and conversion hooks, and retains the
output's charge until its operation ends. The depth limit is 64. Canonical
saved-computer manifests reject obsolete per-chunk digest tables rather than
retaining or converting them. Returned positioned handles expose a
constant-sized integrity descriptor; bounded composition/URL metadata belongs
to their caller, not a retained image-sized chunk table. Saved computers use
positioned loading; the former resident saved-image compatibility API is removed.

Nonpersistent boots retain the in-memory transport path. Caller-owned closed
assets and custom fetch implementations can still allocate complete bodies;
the storage-call limit does not bound a fetcher's chunk allocation. Image
integrity descriptors, archive decoding, namespace metadata, recovery, and
export scratch still need complete aggregate accounting. Inactivity handling
is tested separately from storage-pressure
and sustained-workload acceptance; serialization is not a claim of improved
throughput. This transport change does not establish a whole-system memory bound.

Persistent hosts share a 30-second graceful shutdown deadline so queued
synchronous storage work, compaction retirement, process teardown and final
sync can finish before worker-realm fallback. Expiry is not an acknowledgement:
unconfirmed browser writer leases remain held, late acknowledgements cannot
authorize handoff, and reported sync failures remain visible. Nonpersistent
browser and Node machines retain their two- and five-second deadlines.

`NodeKernelHost` and `BrowserKernel` accept an optional `kernelMaxPages` to
lower the kernel's memory ceiling, in 64 KiB pages. It cannot raise the selected
runtime profile's ceiling; the Wasm loader still enforces the module's minimum.
This is separate from guest process memory and filesystem capacity. The shared
Node/OPFS capacity workflow reads a 96 MiB verified deferred file with a 64 MiB
kernel ceiling and an 8 MiB logical disk, preserving both free space and
deferred descriptions through reboot and checkpoint. Host transport and
closed-asset buffers are not covered by that kernel ceiling.

If native length or digest validation rejects a deferred body, the read fails
with `EIO` without materializing it. `host_discard_deferred` evicts that
transport body, changes its download progress from complete to error, and
emits a `vfs-integrity` host diagnostic (also visible on the console). This
remains visible even if the guest library handles `EIO` by omitting a font
or other data. No automatic retry follows an integrity failure. A later
explicit read requests `cache: "reload"`; the browser service worker evicts
that exact entry from its own scoped lazy cache and replaces it from the
origin. Node carries the same request through its transport. Content
admission still belongs to Rust's size/digest checks, not the service worker.

Transfer failures preserve their underlying transport cause in the shared
Node/browser progress event rather than flattening HTTP, native size-bound
and network failures into missing bytes. Terminal transport slots keep their
existing bounded EIO policy. The UI retains unresolved errors ahead of active
transfers, including after remount, while successful transfers may fade. A
dismissal acknowledges one observed event sequence; a later failure must be
acknowledged again even if its URL and wall-clock timestamp are unchanged.
A new machine boot clears its predecessor's summaries and visible failures;
old acknowledgements cannot suppress the replacement's errors. This
presentation consumes authoritative download state and never changes VFS
admission or invents a successful desktop state.

Relative URIs are resolved against the deployment at fetch time: the browser
uses `BrowserKernel`'s `lazyUrlBase`, Node the peer
`NodeKernelHost.rootfsLazyUrlBase`. The image itself is never rewritten.
Closed/offline acceptance can bind resolved URLs to exact caller-owned bytes
through the closed-lazy-asset transport
(`host/src/vfs/closed-lazy-assets.ts`), which verifies each declared byte
count and SHA-256 before boot.

The host stages and reads kernel-owned files only through kernel exports
(`kernel_rootfs_read_file`, `kernel_rootfs_write_file`,
`kernel_rootfs_stat_mode`, `kernel_rootfs_unlink_file`,
`kernel_rootfs_mkdir_parents`, `kernel_rootfs_rename_file`). Writes, unlink and the browser's TLS root
certificate use these methods. Worker inspection uses
the namespace methods below, including foreign mounts and cross-mount links.

`CentralizedKernelWorker.rootfsRenameFile` publishes a staged entry with the
existing tmpfs/rootfs rename operation, preserving open readers on the old
inode and the native FIFO/Unix-socket registration policy. It accepts canonical
absolute paths through two checked kernel scratch spans and does not borrow a
guest process identity. Cross-authority moves fail with `EXDEV`; a kernel
without the optional export fails with `ENOSYS`. Callers stage a complete file
before renaming it: `rootfsWriteFile` truncates in place and is not itself an
atomic publication primitive. Both hosts share this worker implementation.

`ConnectedNamesFile` publishes `/run/kandelo/hosts-connected` in the dedicated
kernel worker on both hosts. The native `/run` layout supplies its root-owned
0755 parent even for image-less boots. The publisher checks directory ownership
and modes, writes a complete 0644 staging file, then uses atomic rename. It
does not edit `/etc/hosts`. Its source is the network owner's complete name,
address and alias table, including real fallback virtual networks; Internet
lookup results and UI snapshots are not membership sources. Departures remove
only names still owned by the departing address. A machine ID cannot be reused
until its previous attachment is retired.

Initial publication precedes worker readiness; network-control replies await
publication too. Membership changes schedule publication outside network
callbacks, coalescing intermediate directory updates. Disposal revokes queued
and staged generations before network/kernel retirement. Publication or staging
cleanup errors produce host diagnostics and reject readiness/control replies;
they do not count an older complete file as current. Failed publication retains
the last complete file and attempts to remove the staging name. Interface tests
exercise these rules but do not establish four-host guest DNS behavior. The
libc resolver has not yet been changed to consume this file.

For resizable persistent browsers, host-managed TLS provisioning runs after
journal selection, recovery and any boot-time compaction, but before the worker
reports readiness. Missing certificate directories and replacement certificate
bytes therefore use the ordinary Rust journaled namespace and data paths,
rather than leaving an ephemeral regular inode in a persistent tree. The
managed certificate name is unlinked before replacement; this also handles
read-only or digest-bound deferred base certificates without fetching their
obsolete contents or weakening immutable-source checks. Sibling files remain
guest-owned and survive certificate rotation.

Optional TLS provisioning must not strand an otherwise usable full filesystem.
Only a native `ENOMEM` or `ENOSPC` followed by a successful persistence sync may
continue boot with a public host diagnostic that guest HTTPS may fail. A failed
sync, including a poisoned writer after an OPFS quota/flush failure, rejects
initialization. An errno alone cannot distinguish those cases. Other errors
remain fatal. The checked ancestor-creation helper preserves actual errors and
partial prefixes, allows resizable journals and still rejects fixed-overwrite
namespace mutation. These changes retain the ABI 55 export signatures.

Host directory and lazy-resource inspection copy native snapshots under the
shared host transport budget. Expected admission `ENOMEM` is captured inside
the serialized entry, before copying the refused chunk. The same inline
scratch lease then reads the same native producer at its terminal offset,
releasing the Rust snapshot and its I/O credit without rebuilding it. Only
after successful zero-length cleanup does the original resource error escape
outside the fatal-on-throw ingress. Prior copied-chunk credits release in the
operation's `finally`. Native traps, unexpected exceptions and failed cleanup
still fail the kernel generation. This preserves ordinary read, stat, retry
and durable-write behavior after resource refusal on both hosts; it does not
turn a poisoned persistence writer into a clean admission error.

Lazy archive materialization currently supports ZIP. The former TypeScript
filesystem also supported gzip-compressed TAR (`tar-gzip-v1`) deferred
trees, including OCI image layers. That decoder is not implemented by the
native archive reader; unsupported formats fail. Standalone gzip and
zstd were not separate lazy archive decoders. Zstd boot-image decoding
remains supported and is separate from lazy archive activation.

### Filesystem change notifications

`subscribeVfsChanges(prefix, callback)` observes native rootfs and scratch
storage on both hosts. Rust queues a changed canonical path when a writable
file description closes, a name is renamed or unlinked, or the host stages
file bytes. Read-only closes produce no event. With no watchers, this path
allocates no notification records and takes no notification lock.

The kernel retains at most 16 canonical directory prefixes and 256 distinct
pending paths. Repeated changes to one path coalesce into its latest hint.
Overflow invalidates every watched directory so consumers can read its
current state again. The host schedules a fresh gated kernel call on the
next worker turn, copies the records through a scratch lease, and invokes
observers only after that call ends. A pending drain coalesces requests. Observers cannot borrow kernel memory or interrupt a native mutation.
Image tool registration handles both file hints and directory refreshes.

A file description retains the path used to open it. Renaming that file or
replacing its old name can make the stored path stale while the descriptor
still refers to the original inode (the file's identity). On its final
writable close, native storage compares the descriptor's inode with the
inode now named by that path. If a linked file no longer has that name,
the kernel refreshes all watched directories instead of reporting a stale
file path. Closing an inode with no remaining names needs no further hint;
its unlink already reported the directory change. These metadata checks
run only while subscriptions are active.

These hints are not a durable change log. Mapped writes and external changes
to Node foreign mounts are not reported, and an inode modified through a
hard-link name is not reported under every alias. See [WebMCP](webmcp.md)
for the consumer-facing contract.

Guest processes can subscribe through the optional `vfs-events` kernel feature.
An open description for `/dev/kandelo/fs-events` binds to a readable rootfs or
tmpfs descriptor. Mutations queue rename and change records with raw basenames
for immediate directory children. Duplicated watcher descriptors share the
queue until the last reference closes. A full queue reports overflow, so a
consumer can rescan. Watches on the same directory share a bounded index
of child inodes and names. Resident directories rebuild their index after a
namespace change. Positioned directories build their index on the first
write and update it as names are committed. The shared index budget is
2 MiB. If a directory exceeds the budget, the kernel enumerates its names
directly. The last watch releases its index. See
[guest VFS events](posix-status.md) for the record format.

### Inspection of the live filesystem

Both host workers answer `read_vfs_file`, `read_vfs_dir` and
`stat_vfs_path` through Rust. The native inspection methods use the same
namespace walker as guest syscalls, including symlink resolution across
rootfs, tmpfs and foreign mounts. They use the reserved init record's
root credentials for privileged host inspection; init stays immutable
and acquires no descriptors. A directory snapshot includes each entry's
current mode, size, uid/gid and symlink target. Copied snapshots stream
through allocator-owned scratch within one kernel entry and are freed
at EOF. The main thread receives plain metadata and transferable bytes.
Returned entry/name/target owners and encoded directory/URI snapshot caches
spend the ordinary I/O allowance. Encoders prepare capacity before appending
fields; only a complete snapshot is published, and EOF releases its backing
credit. Ordinary allowance exhaustion is reported, not shown as an empty
directory. Lazy-resource cohorts sort admitted borrowed URI references and
merge maximum declared sizes before copying the unique owned names. This
does not fetch bodies or change identities. Canonical namespace-resolution
scratch and JavaScript-side bookkeeping remain separate memory obligations;
these snapshots do not establish a whole-system peak bound.
Root listings include the kernel's virtual mounts even when the image omits
them. Procfs/devfs listings share the guest directory enumerators. Numeric
`/proc/<pid>/fd` and `fdinfo` use that process's live descriptors; a fresh
listing reflects descriptor close and process reaping. Exited children remain
visible until their parent reaps them. `/dev/pts` uses live
PTY state, and device aliases report their guest-visible symlink targets.
Guest-owned PTY masters disappear on their final close. Host-created
terminal masters currently stay retained until machine destruction;
process exit closes the guest slave descriptors but not that host master.
`/proc/self`, `/proc/thread-self` and `/dev/fd` refer to the reserved init
inspection record, whose descriptor table stays empty. `/dev/shm` remains
served by tmpfs. This connects directory metadata; it does not add a host
API for reading generated procfs file contents.
The existing `/dev/mqueue` directory provider returns an empty listing.

Node resolves the shell's `kandelo-lazy:programs/...` references and named ZIP
archives through the same image-owned reference grammar used by browser
deployments, then authenticates their package artifacts through the resolver.
Under `source-only-v1`, the emitted projection is the artifact authority;
lazy reads do not regenerate the default policy's mutable registry index.
Node takes the validated rootfs's deduplicated lazy URI cohort after
kernel initialization and gives it to `NodeLazyAssetResolver`. The first
use starts one off-thread freshness checkpoint; successful paths and
per-resource failures stay pinned, and destruction cancels pending work.
Unused resources never start a resolver worker or abort boot. Both
hosts retain bounded retries (three attempts, delays capped at five
seconds) for transient network and HTTP failures; exhausted, permanent
and aborted transfers stay failed. Rust verifies content sizes and
digests after transport and never retries invalid content as a network
failure. The native resource inventory supplies transfer byte bounds: both
hosts reject oversized response headers and stop a stream before retaining
excess chunks. The isolated example runner reads standalone transport sizes
through the zero-import Rust image module without allocating a shared
filesystem buffer.

Lazy progress events identify the resolved transport URL on both hosts,
including deployment mappings and relative URL bases. Their stable transfer
ID retains the image URI; neither progress nor URL mapping mutates the image.

When native length or digest validation rejects a completed download,
`host_discard_deferred` evicts only those transport bytes. The failed read
returns `EIO` without changing the inode or automatically fetching again;
a later explicit read can fetch a fresh response. Stream progress remains
a host transfer observation, independent of native materialization.

### Default mount layout

The canonical layout lives in `host/src/vfs/default-mounts.ts` as
`DEFAULT_MOUNT_SPEC: MountSpec[]`: `/` is the writable image, and `/tmp`
and `/run` are scratch mounts. `/var/run` links to `/run`.
`resolveForBrowser` and `resolveForNode` validate a spec and
return only the host-backed mounts that remain after the kernel's share is
removed. The only image mount a spec may name is `/`. The tmpfs's prefixes,
their root modes and owners (`/tmp` and `/dev/shm` `1777`, `/run` `0755`)
and their `nosuid`
come from `SCRATCH_MOUNTS` in `crates/runtime-core/src/tmpfs.rs`, not from the
spec; the spec keeps them for the host side
(`KERNEL_TMPFS_OWNED_PREFIXES` identifies the host-visible scratch entries).

Unlike the rest of the root filesystem, `/var/log` is bounded: the rootfs
refuses a write or growing `ftruncate` that would take the regular files under
`/var/log` past `VAR_LOG_BYTE_LIMIT` (64 MiB of apparent size) with `ENOSPC`.
The check is a walk of the live `/var/log` subtree at the two points where a
file grows (`rootfs::write` and `truncate_handle`), and only for a file that
has had a name under `/var/log` (an inode hint set by `open`, `link` and
`rename` through that path), so growing writes elsewhere never walk it. It
records nothing in the journal, and it is the kernel's rule on both hosts. The
directory itself comes from the image: the kernel does not create `/var/log`
at boot, so an image without one has none. See "Filesystem" in
`docs/browser-support.md` for what that means for the service logs.

Homes (`/home/maker` and `/root`), `/srv`, `/var/log` and `/var/tmp` belong to the root filesystem,
not to scratch mounts. Their initial directories, owners and permissions come
from the image (`MANIFEST` for the canonical rootfs). Their contents use the
same bounded caches and journal as other rootfs files on a resizable persistent
computer; a memory-only computer still loses its rootfs changes at shutdown.
These directories inherit rootfs mount flags, not the scratch mounts' `nosuid`.
This is default mount policy on both hosts, not a new syscall or storage ABI.
Existing guest binaries use ordinary file operations unchanged. An explicitly
configured foreign mount can still shadow a rootfs path on Node.

Boot copies image-owned directory metadata beneath `/run` into its fresh
tmpfs, preserving service and user directory permissions without restoring
files, sockets or symlinks. Nested kernel mounts keep their own layouts.
See [the filesystem layout](filesystem-layout.md).

Node may also seed a strict descendant of a host-backed scratch mount through
`NodeKernelHost.sessionSeedTrees`. The worker copies every quiescent source
tree into opaque staging paths using new regular-file inodes and renames the
completed trees into the private session before constructing any
session-owned `HostFileSystem` backend or publishing `ready`. Symlinks,
special files, overlapping destinations, image destinations, and destinations
shadowed by another mount are rejected, and guest changes are never written
back to the source. The kernel learns each host mount's prefix
(`kernel_rootfs_set_foreign_prefixes`) so the rootfs does not claim it, and a
directory handle for its root (`kernel_rootfs_set_foreign_mount_roots`) to
walk from.

### rootfs image as the source of truth

`/etc/passwd`, `/etc/group`, `/etc/hosts`, `/etc/nsswitch.conf`,
`/etc/resolv.conf`, and static OpenSSL policy/trust files under `/etc/ssl` are
real files inside `host/wasm/rootfs.kandelo-disk`, served through `/`. Any program
that calls `getpwnam`, `gethostbyname`, `getservbyname`, or OpenSSL's default
configuration/trust lookup reads the same image bytes that `cat` would. The
kernel synthesizes `/etc/mtab` because it reports live mount state; it does
not synthesize static `/etc` policy or trust data. `/etc/mtab`, `/proc/mounts`
and `/proc/self/mounts` share one generated list of kernel-owned mounts:
rootfs, procfs, devfs, sysfs and every scratch mount from the tmpfs routing
registry. `/proc/self/mountinfo` describes the same mounts with device numbers
matching `stat().st_dev` and `statx` device fields, the parent mount IDs for
nested scratch mounts, and
the root's configured `nosuid` option. Coreutils `df` enumerates these mounts
and obtains their space statistics through the ordinary `statvfs` path. Host
directory mounts on Node are still absent from these lists; an explicit
`df /path/to/host/mount` obtains that filesystem's statistics.

The rootfs data defines the canonical interactive image account as
`maker` at uid/gid 1000 with home `/home/maker`. Its password hash, wheel
membership, sudoers policy, and login messages are ordinary rootfs files.
The package-built `login`, `sudo-lite`, and `sudo` executables are ordinary
root-owned files in that same image. `login` is embedded because terminal boot
requires it immediately; the two sudo implementations remain lazy and are
materialized on first execution, and the image records their digests so the
set-user-ID transition survives materialization. Their mode is `04755`, so
execution on the root image applies the normal set-user-ID transition. Guest
root may replace those files, just as it may replace any other system
executable.

The reusable browser session layer owns one lifecycle record per logical PTY.
Its program selection comes from the image's strict experimental
`/etc/kandelo/experimental-terminal-session.json` declaration. First-party and
custom images use the same parser and supervisor; the browser does not infer a
login policy from image origin, account contents, or a compiled product
profile.

For an eligible image/product pair, the first process is root-authorized
`login -p -f maker`; every later process is ordinary `login -p`. UI handles
only attach listeners to that record, while the terminal tab's explicit close
action, kernel detach, reboot, and destruction invalidate its process
generation, terminate the active process, and cancel pending restart. Short
processes back off from 250 milliseconds to a five-second cap, a process that
survives two seconds resets the delay, and a replacement launch failure remains
visible in the terminal without automatic retry. Password authentication stays
in the guest program and final VFS credentials rather than React.

VFS images also carry image-level metadata outside the guest file tree. The
first declaration is `kernelAbi`, an exact `ABI_VERSION` requirement for
images that carry ABI-bound Wasm programs; the kernel refuses a mismatched
image when it loads it (`image_policy::check_declared_abi`). Legacy/data-only
images may omit the field.

### Node host

`NodeKernelHost` accepts
`rootfsImage: "default" | ArrayBuffer | Uint8Array | undefined`. With
`"default"` (the path used by the vitest suite), the host first resolves
`programs/rootfs.kandelo-disk` through the binary resolver's selected architecture
and provenance policy. Only a missing registered artifact permits fallback
to the standalone `rootfs.kandelo-disk` alias, which can resolve to
`host/wasm/rootfs.kandelo-disk`. A present artifact rejected by policy, or an I/O
failure, is not permission to boot a stale alias. Whatever the caller supplies,
the host zstd-decodes
it (`maybeDecompressImage`, `host/src/vfs/vfs-image-transport.ts`, which bounds
the decompressed size before decoding) and the worker hands the decoded bytes
to the kernel. The image supplies both `/etc/ssl/cert.pem` and
`/etc/ssl/certs/ca-certificates.crt`; Node does not silently add them to
caller-supplied images. Optional `sessionSeedTrees` require a rootfs image and
absolute host source paths; each source must remain quiescent until `init()`
resolves. Graceful destroy, initialization failure, and fatal worker paths
attempt to remove the complete session tree; abrupt process termination
cannot run that best-effort hook, so cleanup is not the ownership proof. New
private inodes and publication-before-`ready` establish ownership.

`imageBuildDeterminism: { seed, epochSeconds }` boots a kernel for an image
builder: `CLOCK_REALTIME` counts up from `epochSeconds`, the guest-visible
monotonic clocks are per-task logical clocks, and `getrandom` and
`/dev/urandom` draw from a stream seeded by `seed`
(`crates/runtime-core/src/image_build_determinism.rs`). Software an image
builder runs then writes the same bytes every time. Seeded entropy is public,
so an image built this way must replace every secret on each machine's first
boot (the WordPress images do, `images/vfs/scripts/wordpress-first-boot.ts`).
The browser host has no way to set it.

`execve`, `execveat` and `posix_spawn` take their executable bytes and
metadata only from the exact target the kernel resolves through the caller's
VFS state; the host has no program map to consult. Tests that name an exec
fixture stage it into an explicit test rootfs before boot. Without a rootfs
image, the worker falls back to raw
`NodePlatformIO` (the host's `/` published as one host mount) — kept for
legacy callers that have not migrated.

The CLI runner's `KANDELO_RUNNER_VFS=isolated` mode snapshots the canonical
rootfs and binds every standalone lazy-file URL to its locally resolved
package artifact. It reads transport hints without constructing a VFS
`SharedArrayBuffer` on the main thread. The worker still restores the image
and validates its inode identities normally; byte bindings supply transport,
not executable authority. The closed transport verifies size and SHA-256 and
rejects unbound URLs instead of fetching from the network. Missing artifacts
or an image/artifact size mismatch fail before boot with a provisioning
diagnostic. This keeps libc, POSIX, and Sortix runs on the same VFS-backed
shell and utility paths as the canonical image, including lazy `/bin/sh`.
The libc harness sets `KANDELO_RUNNER_BUILTINS=explicit`: its helper files
are staged in owned scratch, and its system tools come from the rootfs.
Unrelated optional convenience packages are not probed before each case.
Unexpected test timeouts fail the libc harness command, just as unexpected
exits and build failures do. Expected and classified flaky timeouts retain
their separate result categories.

### Browser host

`BrowserKernel.boot({ vfsImage, ... })` and `initFromImage` take a VFS image
(per-demo `.kandelo-disk`, typically built on top of the canonical rootfs as a base
layer). The main thread zstd-decodes it and transfers the bytes to the kernel
worker, which hands them to the kernel; the main thread holds no filesystem.
Once the kernel exists and before any guest process launches, browser
networking writes its generated per-session MITM root to
`/etc/ssl/certs/ca-certificates.crt` through the kernel
(`kernel_rootfs_mkdir_parents` + `kernel_rootfs_write_file`); the image-owned
OpenSSL configuration and compiled-in `/etc/ssl/cert.pem` trust path remain
unchanged. POSIX shared memory (`/dev/shm`) is tmpfs, so the browser host
allocates no shared-memory buffer for it.

### Building images

Images are written by the Rust image writer
(`crates/runtime-core/src/kandelo_image_write.rs`), the same code that defines
the format the kernel reads. TypeScript builders reach it through
`KandeloImageFs` (`images/vfs/lib/kandelo-image-fs.ts`), a wrapper over
`crates/kandelo-image-module`: a zero-import wasm module (it has no import
section at all, which its build script verifies) staged as
`local-binaries/kandelo_image_module32.wasm` by the local build. Node reads it
from there; the browser fetches it once and installs it with
`KandeloImageFs.installModuleBytes`. `VfsImageFilesystem`
(`host/src/vfs/vfs-image-filesystem.ts`) is the interface builders and the
image helpers in `host/src/vfs/image-helpers.ts` are written against.

The bridge's whole-file `readFile` rejects lengths that do not fit its wasm32
buffer arguments with `EOVERFLOW`, rather than silently reading a low-word
prefix. Large files remain accessible through bounded `open`/`read`/`close`
operations with full-width positions. Image capacity is not a request to
allocate a file-sized buffer.

Builder handle writes now transfer at most 64 KiB into the Rust positioned
write entry point and return the actual count; they do not read, merge or
replace the old file in JavaScript. Builder helpers loop over partial progress.
Explicit image-builder set-ID modes are restored after a successful patch,
preserving the producer's existing metadata contract; guest writes still use
the kernel's ordinary set-ID-clearing rules.

The nonpersistent copy-on-write backend remains resident: materializing a
borrowed file must fit the native address space and available heap, or return
`ENOMEM` before replacing the borrowed inode. Writes at unrepresentable
resident-buffer offsets return `EFBIG`; reads beyond resident EOF return zero
instead of wrapping onto the low word. This is distinct from the persistent
overlay, whose positioned file offsets and logical sizes can exceed runtime
memory.

A builder creates a tree (`KandeloImageFs.create()`), writes files,
directories, symlinks and ownership into it, registers lazy files and lazy
archives with their URIs and digests, and calls `saveImage()`, which returns
a VFSI container the image builder wraps in one zstd frame for `.kandelo-disk`
artifacts. `KandeloImageFs.load(image)` reads an image back for derivation.
Publication checks run beside the writer (`crates/runtime-core/src/image_policy.rs`):
an image must keep the runtime headroom its product profile declares, record
the growth ceiling the profile declares, and every Wasm program it carries
must declare the kernel ABI. (The fork-artifact contract for fork-instrumented
programs is still checked by the TypeScript artifact reader in
`host/src/constants.ts`.)

Image builds are reproducible. Files a builder stages without a time are
stamped with Kandelo's reference instant, and builds that run software inside
the image boot their kernel with `imageBuildDeterminism`.

**Kandelo's reference instant.** Whenever a build needs a fixed time, it uses
`KANDELO_REFERENCE_EPOCH_SECONDS` (`crates/shared/src/lib.rs`, mirrored into
`host/src/generated/abi.ts`): 1772944691, the commit time of the first
Kandelo commit (`b44d42a0d7ff`, 2026-03-07T23:38:11-05:00). The image writer
stamps files a builder stages with it unless the caller supplies a time, and
`mkrootfs build` uses `SOURCE_DATE_EPOCH` when set and this value otherwise.
It is not 0 because software reads a timestamp of 0 as "no timestamp": PHP's
opcache refuses to cache a file whose mtime is 0, which silently emptied the
build-time opcache warm-up of the PHP images. Images stay byte-deterministic
because the value never moves. It is a build convention, not part of the
kernel ABI.

Kernel-owned machines expose a durable export through
`NodeKernelHost.exportRootfsImage()` and `BrowserKernel.exportRootfsImage()`.
Export is available only after a VFS-backed kernel has initialized and every
guest process and worker teardown has completed. The owning worker closes a
snapshot gate before its first asynchronous wait, drains host-side mutations
that started earlier, and rejects later spawns, materializing reads, writes,
unlinks, and concurrent exports until serialization settles. The kernel
streams the finished image of its live `/` (`kernel_rootfs_export_container_read`):
the base tree with every guest change reconciled into it, sized to its
contents with the growth ceiling recorded as a number. Scratch mounts are
recreated on the next boot. Deferred files that were never read stay deferred
after export, with their URIs and digests. Callers must await the export
before destroying the host.

`NodeKernelHost.exportBootableImage(path)` and
`BrowserKernel.exportBootableImage(file)` take a live snapshot of the
published root filesystem. The existing serialized kernel entry keeps guest
syscalls pending while the exporter writes its plan and file contents to local
staging storage. Writable shared mappings contribute the changes already
published to the filesystem. Read-back verification yields to the worker
event loop after staging so guest syscalls can resume. The same portable writer
reads KIFS v3 namespaces and produces an ordinary VFSI boot image. It resolves
deferred file and archive URLs through the source machine's transport mapping
without fetching their bodies, and writes those absolute addresses with their
original integrity metadata. An export fails if a remaining lazy reference
has no portable HTTP or HTTPS address.

The file-export methods use a separately named synchronous borrowed-chunk
path on both hosts. One ordinary host destination is allocated after entry
admission and reused for the stream. Only `kernel-scratch.ts` can create its
opaque capability; callers cannot adopt a kernel, process or shared backing.
The lease validates its readable range and destination attachment before a
direct copy, then expires before the file/hash sink sees the ordinary prefix.
The sink must return synchronously without a value. Attachment is checked
again after the sink; detachment or sink failure aborts the export without
poisoning the kernel or publishing a replacement. Byte counts are captured
before callbacks, including callbacks that transfer owned chunks. The
original owned visitor and buffered export keep independent chunk ownership;
they must not be switched to reused backing. File export bounds payload
staging, not snapshot-plan or digest-list metadata.

The shared kernel adapter also reuses one cleared 64 KiB transport backing
across ordinary image, journal, index and compaction reads. Exact views use
captured intrinsic slots rather than caller-controlled species constructors;
no provider receives live Rust memory. Nested borrowing refuses before
changing the active window, and detached backing is replaced for retry.
Larger requests retain their existing fresh temporary allocation behavior;
this is not a bound on every possible host request. OPFS's clean-page reader
recycles at most 64 fixed 64 KiB backings, retaining a failed refill's backing
for retry without caching partial bytes. Its integrity verifier reuses one
1 MiB window across awaited digests. These ownership bounds avoid payload-sized
garbage accumulation during a synchronous export; they do not establish
whole-process RSS, metadata admission or performance improvements.

The browser demos consume images through `BrowserKernel.boot`; service
demos run dinit (`/sbin/dinit --container`), which reads `/etc/dinit.d/*`
from the image and brings up the service tree, and single-program demos exec
the language interpreter directly. Small test images (the browser test runner,
the Git test) are assembled in a disposable worker with `createBuildFsWithEtc`
in `apps/browser-demos/lib/kernel-owned-boot.ts`, which also merges `/etc/**`
from the canonical rootfs (`images/vfs/lib/rootfs-etc-overlay.ts`).

| Demo | VFS Image | Build Script | Boot pattern |
|------|-----------|-------------|--------------|
| Perl | `perl.kandelo-disk` | `build-perl-vfs-image.sh` | `kernel.boot` → `perl` |
| PHP | `php.kandelo-disk` | `build-php-vfs-image.sh` | `kernel.boot` → `php` |
| Ruby | `ruby.kandelo-disk` | `build-ruby-vfs-image.sh` | `kernel.boot` → `ruby` |
| nginx | `nginx-vfs.kandelo-disk` | `build-nginx-vfs-image.sh` | `kernel.boot` → dinit → nginx |
| nginx-php | `nginx-php-vfs.kandelo-disk` | `build-nginx-php-vfs-image.sh` | `kernel.boot` → dinit → php-fpm + nginx |
| Redis | `redis.kandelo-disk` | `build-redis-vfs-image.sh` | `kernel.boot` → dinit → redis-server |
| MariaDB | `mariadb.kandelo-disk` | `build-mariadb-vfs-image.sh` | `kernel.boot` → dinit → mariadb-bootstrap → mariadbd |
| WordPress | `wordpress.kandelo-disk` | `build-wp-vfs-image.sh` | `kernel.boot` → dinit → php-fpm + nginx (SQLite WP) |
| LAMP | `lamp.kandelo-disk` | `build-lamp-vfs-image.sh` | `kernel.boot` → dinit → mariadb + php-fpm + nginx |
| MariaDB test | `mariadb-test.kandelo-disk` | `build-mariadb-test-vfs-image.sh` | `kernel.boot` → dinit → mariadb; mysqltest via `kernel.spawn` |
| Shell | `shell.kandelo-disk` | resolver-owned `packages/registry/shell/build-shell.sh` from the reviewed package closure | `kernel.spawnFromVfs` → image-owned Bash |

Build scripts are in `images/vfs/scripts/` and share common helpers
(`vfs-image-helpers.ts` for write primitives and publication checks,
`dinit-image-helpers.ts` for the dinit binary, standard rootfs files and
service files). The Node counterparts of the service demos consume these same
images: they write transient runtime configuration into a private copy of the
image, give it to `NodeKernelHost`, and start `/sbin/dinit` with
`spawnFromVfs()`.

**Binary format.** A `.kandelo-disk` file carries a VFSI container
(`crates/runtime-core/src/vfsi_container.rs`) as raw bytes or wrapped in zstd.
Readers detect compression from the file header. The decoded layout is:

```
Offset   Size   Field
0        4      Magic: 0x56465349 ("VFSI")
4        4      Version: 1 or 2
8        4      Flags: bit 0 = lazy files, bit 1 = lazy archives, bit 2 = metadata,
                bit 3 = typed lazy archives, bit 4 = retired kernel lazy linkage (KLZY)
12       4      V1: filesystem body length (N); V2: header size (24)
16       8      V2 only: 64-bit filesystem body length (N)
H        N      KIFS filesystem body (superblock magic "KIFS"); deferred-file
                records live inside it in the SDEF section
H+N      ...    Optional trailing sections, each a 4-byte length and bytes:
                lazy-file JSON (bit 0), lazy-archive JSON (bit 1), image-metadata
                JSON (bit 2), and the retired KLZY section (bit 4, refused at load)
```

`H` is 16 for v1 and 24 for v2. The writer preserves v1 for bodies that fit
its 32-bit length and uses v2 only above that boundary. KIFS has a separate
superblock version: v1 addresses 10 + 1,024 + 1,024² blocks per file, while
v2 adds a triple-indirect pointer at inode bytes 124–127 and addresses another
1,024³ blocks. The writer keeps KIFS v1 unless a file exceeds its limit; a
VFSI v2 container may contain either KIFS version.
On dereference, the kernel rejects nonzero data and indirect pointers outside
the superblock's declared data-block range, so a damaged pointer cannot alias
filesystem metadata or a trailing section. This is a bounds check, not a
replacement for the staged image's whole-file integrity verification.
Malformed directory records and incomplete terminal records now return `EIO`
instead of silently omitting later names from a listing or lookup.
Snapshot export leaves unwritten blocks of new journal-backed regular files
unallocated in KIFS, so their logical size need not determine body size. The
kernel records sparse block maps for image-backed regular files during boot
and preserves their holes when exporting, including through journal changes.
Growing or truncating and re-extending an originally dense image-backed file
also leaves its new zero range unallocated in a composed snapshot.
Node can boot a decoded `.vfs` file through `NodeKernelHost.rootfsImageFile`:
the kernel worker owns a read-only, no-follow file descriptor and a bounded
64-page positioned-read cache instead of copying the image into an
`ArrayBuffer`. An optional staged-image integrity descriptor verifies every
chunk before boot. The byte-array and default compressed-image Node paths
still materialize their decoded images; external native writers can race a
file-backed boot unless the caller keeps the source quiescent.

### The retired kernel lazy-linkage section ("KLZY")

`KLZY` was a binary copy, in the container, of the two facts in the JSON
sections the kernel needs: a lazy file's real size, and an archive member's
`(archive_id, source_path, size)`. It was written by the TypeScript image
writer, which was deleted on 2026-09-17. Image builders now describe deferred
files with an `SDEF` section in the image body (`crates/runtime-core/src/sdef.rs`),
which carries the same linkage plus each file's address and digest.

The kernel no longer reads `KLZY`. Its decoder was removed on 2026-10-02, and
`rootfs::load_image` refuses an image whose container still carries the
section (header bit 4) with `EINVAL`: such an image can only have been built
before that change, so it is a stale artifact to
rebuild rather than a format to keep reading. The bit and the section's
structural constants (`VFS_IMAGE_KERNEL_LAZY_*` in `crates/program-abi/src/lib.rs`)
remain defined so the refusal can name what it found.

## Networking

IPv4 multicast can also cross local virtual links and remote Kandelo network
sessions. The kernel selects the outgoing interface and owns multicast group
membership, connected-peer/source filters, and local loopback delivery.
Disabling `IP_MULTICAST_LOOP` suppresses the local copy without suppressing
remote transmission. Virtual fabrics exclude the source machine and deliver
one copy per kernel receive domain; a kernel fans out to its matching sockets.
The session's existing bounded datagram transport forwards multicast through
its host, with the same source-ownership checks and group-traffic budget used
for broadcasts. Physical LAN UDP remains a host-backend boundary.

This remains partial IPv4 multicast support. The default interface follows
the active backend, including `10.89.*` sessions; explicit interface-address
validation still recognizes only loopback and the `10.88.*` virtual range.
Bind receivers to the wildcard address: binding a multicast group address
is not implemented. `IP_MULTICAST_TTL` is stored but is not propagated or
enforced by virtual transports. IPv6 multicast remains unsupported.

A network backend may declare `ownsTcpListener(addr)` for a virtual binding.
The host runtime then registers only the virtual listener: separate Kandelo
machines may listen on identical ports without opening or contending for
physical host sockets. Other Node listeners retain the native bridge.

User-visible networking is POSIX-first. Guest programs call normal AF_UNIX, AF_INET, and partial AF_INET6 socket syscalls (`socket`, `bind`, `connect`, `listen`, `accept`, `send`, `recv`, `sendto`, `recvfrom`, `poll`, and `select`). The Rust kernel owns the socket file descriptors, datagram queues, stream listener state, loopback routing, and errno behavior. Host transports plug in below that layer through `NetworkIO`; they are backends, not the userspace-visible abstraction.

### Readiness is a kernel decision; backends report facts

A `NetworkIO` backend never decides whether a socket is readable or
writable. It answers `readiness(handle)` with a
`wasm_posix_shared::net_readiness` fact word — bytes buffered, end of
stream observed, the engine will accept a write, the write half is gone,
the connection is torn down, a sticky error and the errno the engine
observed. `runtime_core::net_readiness::stream_revents` turns those facts
plus the caller's `events` into `poll` `revents`, in one place, for every
backend on both hosts.

The split is deliberate: what an engine alone can see (a socket's
OS-level state, a `fetch` promise's settlement) is a fact; which POLL
bits follow from it is POSIX policy. The rule previously lived in eight
places — the kernel, the `HostIO` default method, four backends, and two
"no `poll` implementation" fallbacks — and the copies disagreed with
POSIX and each other about whether `POLLHUP` is gated by `events`,
whether it may accompany `POLLOUT`, and whether end-of-file is
`POLLIN`.

A backend that cannot observe readiness reports
`NET_READINESS.UNOBSERVABLE` rather than a readiness claim. The kernel's
response is wake-every-round: report the requested `POLLIN`/`POLLOUT` and
let `recv`/`send` answer `EAGAIN`.

The fact vocabulary is generated into `host/src/generated/abi.ts` by
`cargo xtask dump-abi`, so the two sides share one definition.

Backend failures on `send` and `recv` reach the guest as the errno the
backend determined — a Node socket error's `code`, or an explicit POSIX
`errno` — via `negErrno`, with `EIO` for a failure nothing classified.
The transport does not choose an errno on a backend's behalf.

Pipe-backed AF_UNIX and loopback streams use the same half-close contract:
receive EOF is readable and is EPOLLRDHUP when requested. A peer FIN alone
preserves the local write half. EPOLLHUP denotes a full shutdown/hangup,
and EPOLLERR denotes a transport error rather than orderly shutdown.
Forked stream copies consult shared connection-half shutdown state.

Epoll applies Linux-specific socket masks to the common object readiness
facts. It reports requested writable events for immediate shutdown failures,
allows OUT alongside HUP, and reports HUP for an unconnected stream. Unix
sockets and datagrams expose WRBAND; TCP streams do not. Local datagram read
shutdown is IN/RDNORM/RDHUP, and datagram write shutdown alone is not HUP.
Queue-capacity subscriptions are keyed to the receiver's open description;
dequeue, receive shutdown and final receiver closure notify blocked epoll
writers, including write-band-only interests. These rules are distinct from
the POSIX poll policy described above.

AF_INET and AF_INET6 receive queues are currently bounded at 128 datagrams per
socket. Once that fixed internal queue is full, a newly arriving UDP datagram
is dropped and the already-queued datagrams retain their order. `SO_RCVBUF`
requests are stored but do not size this queue; `getsockopt` continues to report
the fixed default capacity. AF_UNIX datagrams use the same bounded storage but
are reliable: a full receive queue makes the send enter the host's blocking
retry path, or returns `EAGAIN` immediately for an `O_NONBLOCK` or
`MSG_DONTWAIT` send, without discarding queued messages. Queue-capacity,
association, shutdown, close, and pathname changes wake blocked writers and
writable readiness waiters so they can observe either capacity or the new
immediate error.

IPv4 limited broadcast (`255.255.255.255`) is permission-gated: a datagram
send without `SO_BROADCAST` fails with `EACCES`. Kandelo does not provide raw
broadcast delivery, so enabling the option only passes that gate; the send then
reaches the active routing/backend boundary. Directed broadcast addresses are
not modeled.

For AF_INET, AF_INET6, and AF_UNIX datagrams, Linux's input `MSG_TRUNC`
extension reports the original datagram length while copying no more than the
supplied buffer. Without `MSG_PEEK`, the datagram is consumed and any uncopied
suffix is discarded; with `MSG_PEEK`, it remains queued. This receive-side
truncation does not weaken AF_UNIX send reliability or its full-queue
backpressure contract above. `recvmsg()` independently reports output
`MSG_TRUNC` whenever the datagram was longer than the supplied payload
capacity; the input flag controls only whether its return value is the copied
prefix length or the full datagram length. `MSG_CMSG_CLOEXEC` installs every
received descriptor with `FD_CLOEXEC`, and that reflected flag is published
atomically with the returned control data.

Loopback addresses are scoped to one Kandelo machine, but not every socket path is machine-wide yet. IPv4 and IPv6 loopback TCP and AF_UNIX streams have explicit cross-process paths. IPv4 loopback unicast and IPv4 multicast have machine-wide cross-process delivery paths. IPv6 loopback datagrams and AF_UNIX datagrams remain process-local. Forked sockets retain their kernel-local bind reservations and local lookup targets, but host-backed UDP endpoint registrations are not yet shared or transferred between processes. AF_INET6 represents `sockaddr_in6`, supports `::`/`::1`, and models dual-stack wildcard stream-port reservation, but it has no external or virtual-network IPv6 transport and no IPv6 multicast delivery. AF_INET6 datagrams therefore report `IPV6_V6ONLY=1`; disabling it fails until dual-stack datagram routing exists.

Routed virtual IPv4 addresses are explicit backend addresses. For example, the browser network lab attaches separate machines to addresses such as `10.88.0.2`, `10.88.0.3`, and `10.88.0.4`; traffic to `127.0.0.1` stays inside one machine, while traffic to those virtual addresses can cross machines through the backend.

### Local Virtual Network

Package-owned [session procedures](package-sessions.md) describe optional
offer setup and participant join forms above the network layer. The browser
discovers their bounded manifests in the machine's VFS, connects an ordinary
network room, and dispatches the declared program as the configured guest
account. Invitations select a locally installed, digest-matched procedure;
they do not carry program code or replace guest socket behavior. Room
ownership remains with the hosting machine. The unified invitation form can
create a room with or without an activity, preserve or replace an existing
room, and leave it. Package-declared dependencies carry bounded content
identities and can be acquired from declared sources, selected locally or
transferred over the separate `activity-data-v1` WebRTC channel. Content is
verified before it is written to the package-declared temporary destination
and the application starts. This channel serves only explicitly published
bytes and is retired with its network connection.

`LocalVirtualNetwork` (`host/src/networking/virtual-network.ts`) is an in-memory `NetworkIO` backend for multiple Kandelo machines in the same JS session. Each machine receives a `VirtualNetworkBackend` with a stable virtual IPv4 address and optional hostnames. The backend delivers UDP datagrams as bounded message queues and creates paired TCP streams for accepted connections. When a machine detaches, its listeners and endpoints are removed. Direct virtual endpoints observe an explicit connection reset; an accepted pipe-bridged endpoint currently maps that reset to EOF/EPIPE because the pipe ABI has no pending-socket-error channel.

Normal TCP close is distinct from that abort path. Bytes queued by the closing endpoint drain before its FIN, and the peer drains those bytes before `recv` reports EOF. The in-kernel loopback and local virtual transports retain an orphaned receive sink that discards later peer sends until the peer closes its own write half; they do not invent a fixed number of successful writes after FIN. The Node backend uses `net.Socket` half-open state and `destroySoon()` so the operating system determines later reset timing after queued bytes and FIN. Explicit receive shutdown remains a refusal path. Enabled `SO_LINGER` is rejected until reset and timed-close modes can be carried coherently through every transport.

This backend is used by `apps/browser-demos/pages/network/`, which boots multiple local machines and verifies UDP datagram delivery with `nc -u`, TCP stream delivery with `nc`, and HTTP over virtual TCP with `curl`.

### Node.js

`TcpNetworkBackend` uses Node.js `net.Socket` for external raw TCP. DNS uses `dns.lookup`. Node can therefore provide real socket-level TCP behavior for destinations outside the Kandelo process.

`NodeKernelHost` attaches this backend only with `enableTcpNetwork`. With it, guest name resolution, including libcurl's in curl and CMake's `file(DOWNLOAD)`, reaches the computer's resolver: the lookup starts asynchronously and the syscall retries until it settles. A name the resolver does not know reaches the guest as `ENOENT` (`EAI_NONAME` from `getaddrinfo`); any other resolver failure is `EIO` (`EAI_FAIL`). Without the option the machine has no egress link and no resolver, so a lookup fails with `EAI_NONAME` and curl reports `Could not resolve host`. `runGuestBuild` machines are offline in the same way.

The conformance runners select `OfflineEgressBackend`: it exposes the same
guest internet interface as the browser while refusing external traffic.
It also owns all guest TCP listener addresses, preventing the Node host's
automatic TCP bridge from publishing them as physical host ports. Guest
loopback stays in the kernel. Separate offline machines may therefore listen
on the same guest port, including the allocator's initial ephemeral port
49152, without opening `0.0.0.0:49152` on the developer's computer. Ordinary
Node embedders that publish real host services retain their existing bridge.

### Browser

Browsers cannot create external raw TCP or UDP sockets. Local loopback and `LocalVirtualNetwork` sockets work because they are virtual sockets behind the POSIX layer. External browser networking currently uses HTTP-oriented backends:

1. **FetchNetworkBackend**: Buffers an entire HTTP request from the Wasm process, sends it via `fetch()`, and returns the raw HTTP response bytes. Works for simple HTTP clients.

2. **TlsNetworkBackend**: Terminates the guest's TLS connection with a generated, in-VFS CA and sends the decoded HTTP request through browser `fetch()`. Service-worker-controlled apps may proxy cross-origin fetches transparently. Other embedders set `BrowserKernelOptions.corsProxyUrl`; the option crosses the main-thread/worker protocol and routes backend fetches through the application's CORS proxy.

   The shared TLS 1.2 implementation and its upstream NOTICE live in
   `host/src/networking/tls/`, inside the host runtime's source/declaration
   boundary; the host build preserves its NOTICE in
   `dist/networking/tls/NOTICE`. The legacy OpenSSL example worker imports this same source;
   it is not part of the guest OpenSSL C recipe. Fetch and WebCrypto receive
   exact byte ranges with non-shared backing. Private views retain their
   byte offsets; shared views are copied rather than admitted by globally
   widening the platform's WebCrypto types.

   The browser bridge deliberately declines TLS 1.2 session resumption.
   TLS 1.3-capable clients can send a nonempty legacy session ID even without
   an existing Kandelo session. Echoing it after selecting TLS 1.2 would
   falsely claim that the bridge found and resumed a cached session. The
   bridge retains no such master secrets or bounded session cache, so every
   guest connection completes a fresh local handshake. That handshake adds
   no network round trip. Browser `fetch()` owns the separate upstream TLS
   connection and may reuse it independently. Node's direct TCP backend is
   unaffected.

   The shared TLS engine awaits plaintext and encrypted stream writes.
   This preserves stream backpressure and delivers write failures to the
   owning reader or encryption pump, including when teardown closes an
   output stream during encryption.

3. **Service Worker HTTP Bridge**: For server demos (nginx, WordPress), a service worker intercepts browser `fetch()` requests to a configurable URL prefix (e.g., `/app/`) and forwards them to the kernel via a MessagePort connection pump. The kernel injects the request as a TCP connection to nginx's listening socket, and nginx's response flows back through the pipe to the service worker.

The injected HTTP pump is shared with Node's `fetchInKernel`. It retains a
request offset across short or zero pipe writes, wakes readers after accepted
bytes, and yields between attempts so the guest can consume the bounded TCP
pipe. Response draining proceeds alongside request delivery, including when a
server rejects a request before reading its entire body. One timeout covers
both directions; completion, timeout and ordinary errors close the host's
pipe ends. The caller's raw response byte ceiling is enforced before retaining
each response chunk. Request and response bodies are still buffered in full;
this is backpressure handling, not a streaming or whole-system memory bound.

One per-kernel admission gate now bounds injected HTTP work on both hosts.
It admits at most 16 active pumps, scaled down to one per MiB of the
profile-derived ordinary I/O allowance on smaller kernels, with a minimum
of one. At most 128 requests wait; queue time counts against the original
request deadline and an expired waiter never injects a connection. A full
queue fails explicitly. Raw request construction happens after admission;
the caller's original request/body can remain retained while waiting, so
the queue count is not a byte bound on caller-owned inputs. Injection
`ENOMEM` remains a real error and is not retried. Empty-response retries
release their previous permit first and share the remaining deadline.

Each injected connection currently charges two 64 KiB pipe buffers at twice
capacity against the same ordinary I/O pool as filesystem work. Unbounded
asset fan-out can therefore refuse connections even when overall system
memory remains available. The admission gate bounds active HTTP pumps, not
all TCP ingress or abandoned server-side backlog ownership after timeout.
Native cancellation of unaccepted connections and admission needed to drain
a pressured backlog remain separate acceptance work; increasing the pool is
not a substitute for either.
The preview also supports HTTP servers on the computer's connected Kandelo
network. Both Node and browser `fetchInKernel(port, request, { hostname })`
route an explicit destination through `RemoteSegmentRuntime` and its actual
`SessionNetwork` TCP backend. This path accepts only destinations within the
Kandelo subnet, uses a separate host handle range above the guest i32 ABI,
and closes pending requests on session leave or machine teardown. The shared
client handles short writes, EAGAIN, response limits and a bounded deadline.
Omitting `hostname` preserves the existing local injected-listener path.
The preview service-worker bridge is retired when its destination or machine
is replaced; its ports and event listeners do not retain a retired kernel.

`TcpNetworkBackend`, `FetchNetworkBackend`, `TlsNetworkBackend`, and `LocalVirtualNetwork` share one numeric-address and hostname validator. It accepts decimal one-, two-, three-, and four-component IPv4 forms within their component widths, rejects malformed or overflowing numeric forms, enforces ASCII host-label syntax and DNS length limits, and preserves one trailing root dot. The Node TCP backend resolves validated names through the host resolver. The browser HTTP fetch/TLS bridges synthesize IPv4 mappings for syntactically acceptable DNS names; `LocalVirtualNetwork` resolves only aliases registered by attached machines. None of the browser paths adds browser DNS resolution or AF_INET6 transport.

Each of these internet backends presents itself to the guest as a NAT link of its own, the shape QEMU's user-mode networking gives a guest (`host/src/networking/egress-link.ts`). The guest owns `10.0.2.15/24` on it; every off-link destination is behind the host, and `getsockname` on an internet stream reports `10.0.2.15` with the stream's port, never the host's real address. The browser bridges hand out made-up addresses from `198.18.0.0/15`, the range reserved for benchmarking networks: it is never routed on the internet and cannot overlap a session's `10.89.0.0/24` or a virtual link's subnet, and addresses are assigned in order, so two names never share one. The gateway carries TCP only. A UDP datagram for anywhere beyond the machine fails with `EHOSTUNREACH`, POSIX's "the destination host cannot be reached (... a remote router cannot reach it)": the route exists, and the router on it cannot deliver UDP. It is neither dropped silently nor reported as `ENETUNREACH`, which would deny the route TCP uses. A program that sends UDP beyond the machine sees that error; a Doom LAN server, for example, must run with `-privateserver`, because its internet master-server registration fails and fbdoom stops with a fatal error on a failed send.

WebRTC or proxy-based external transports should attach as additional `NetworkIO` backends behind the same POSIX socket layer rather than adding host-specific socket APIs visible to guest programs.

`RemoteVirtualNetwork` extends the local backend with a worker-owned IPv4
star segment: one `10.89.0.0/24` link whose hosting computer is `10.89.0.1` and
forwards every packet between the computers that join it. A session starts and
ends while machines run. Each kernel worker installs a `SessionNetwork` for the
machine's whole life. It handles host TCP services and routes traffic to the
session or the configured fallback backend.
`RemoteSegmentRuntime` attaches and detaches segments through worker messages.
Hosting assigns `10.89.0.1`. Joining waits for the host's directory to assign
the next free address. Wildcard UDP
sockets and TCP listeners opened before a session are replayed into it, so a
program that was already listening hears the session. Leaving removes the
address, resets streams that used it, and keeps wildcard sockets for the next
session; when a host leaves, its joiners observe the session ending and why.
Both `NodeKernelHost` and `BrowserKernel` expose `hostRemoteNetwork`,
`joinRemoteNetwork`, `attachRemotePeer`, `leaveRemoteNetwork` and
`remoteNetworkSnapshot`, and transfer native MessagePorts to their dedicated
kernel workers. Address ownership, forwarding, bindings and error decisions stay
in the worker. Paired Node MessagePorts exercise the same segment. Node has no
built-in WebRTC implementation; the RTC adapter is a browser transport boundary.

A **host TCP service** lets an embedder accept its machine's guest TCP
connections on an IPv4 address and port, like QEMU user networking's
`guestfwd`. The embedder registers it with
`BrowserKernel.serveHostTcp(address, port, onConnection)` or the matching
`NodeKernelHost` method. The callback receives each connection as a
`ReadableStream` and a `WritableStream`. Closing the writable stream
half-closes the connection. Calling `connection.abort()` resets it.
Each connection's `peer` reports the guest process ID and effective user
and group IDs at `connect()` time. The kernel supplies those values in the
service's private opening message. Closing the service unregisters it and
resets its open connections.

`SessionNetwork` routes connects to registered endpoints before the session
and the internet backend. Services are private to the registering machine
and stay outside the session's routing and listener directory. TCP connects
to `192.0.2.1` (TEST-NET-1) return `ECONNREFUSED` unless a service is
registered for the destination port. The guest end of a service connection
uses `192.0.2.2`. Registration rejects wildcard, loopback, multicast and
broadcast addresses, addresses in the session subnet, and duplicate endpoints.

Both ends use `RemoteTcpEngine` over a MessagePort bounded by
`SegmentPortBridge`, sharing the session's rules for flow control, half-close
and reset. The kernel decides readiness from the engine's reported state.
`host/test/host-tcp-service.test.ts` covers stream behavior, session isolation
and a Node guest's blocking connect, `poll` and half-close.
`apps/browser-demos/test/host-tcp-service.spec.ts` runs the guest probe through
the browser host.

The browser adapter carries raw unreliable UDP frames and reliable directory
messages through bounded port bridges. Each direction admits at most 128 frames
and one MiB of pending bytes. UDP payloads are bounded by 65,507 bytes and the
negotiated SCTP ceiling minus a 16-byte header. Excess payloads return EMSGSIZE;
full worker-side admission returns EAGAIN. RTC send-buffer pressure may drop
admitted UDP frames. Control congestion closes the connection rather than
silently losing address or binding state. Host forwarding checks ingress source
ownership and the destination link's payload ceiling. Membership is capped at
32 computers, the host included, and 16 UDP bindings and TCP listeners per
computer, which keeps the directory within one 64 KiB control message.

A broadcast to `255.255.255.255` or to the session's `10.89.0.255` reaches
every computer with a wildcard UDP socket on its port, the sender included; a
socket bound to a unicast address does not hear it. A joiner delivers its own
copy and sends one to the host, which delivers to every other member and never
back to the sender. Because the host copies each broadcast up to 31 times, it
meters what each member may originate (a burst of 64, refilled at 64 per
second); excess broadcasts are dropped and counted in the snapshot. The kernel
requires `SO_BROADCAST` for both addresses. IPv4 multicast uses the same
bounded forwarding and shared traffic budget, excluding the source computer;
the kernel owns its optional local loopback and membership filtering.
Multicast does not require `SO_BROADCAST`. External raw UDP delivery remains
outside this segment's contract.

The interface the kernel reports follows the host's assignment. A `NetworkIO`
that reports `localAddress` also reports `localNetmask`, and every
`LocalVirtualNetwork` declares the subnet its link carries. The kernel serves
`SIOCGIFFLAGS`, `SIOCGIFNETMASK` and `SIOCGIFBRDADDR` from that pair, and libc's
`getifaddrs` is built on those ioctls, so a program that enumerates interfaces
sees `eth0` as, for example, `10.89.0.2/24` with broadcast `10.89.0.255` while
joined. Outside a session `eth0` is the internet egress link, `10.0.2.15/24`,
when the host provides one (always in the browser; on Node with
`enableTcpNetwork`), and down with no address when it does not.

ABI 50 adds host-selected UDP source addresses and correct next-datagram
FIONREAD observations, and preserves host EHOSTUNREACH/ENOBUFS errors.
The kernel no longer assumes one demo's IPv4 subnet:
non-loopback binds delegate address ownership to HostIO, and wildcard UDP connect
records the host's real source address for getsockname. AF_UNSPEC disconnect
restores the wildcard observation. Hosts without a routed interface return
ENETUNREACH. Programs and images from earlier ABI epochs must be rebuilt; there
is no stale-artifact compatibility shim.

## Framebuffer (`/dev/fb0`)

The kernel exposes a Linux fbdev surface so unmodified fbdev software (fbDOOM, mplayer-fbdev, etc.) runs without source-level changes.

```
   user process                       kernel                            host
   ─────────────────                  ───────────────                   ────────────
   open("/dev/fb0")     ─────────►   match_virtual_device              (no host call)
                                     CAS FB0_OWNER (single-open)
   ioctl(FBIOPUT_VSCREENINFO)  ──►   check xres × yres, set the        (no host call)
     (optional)                      device mode; EBUSY while bound
   ioctl(FBIOGET_*)     ─────────►   fill fb_var_screeninfo /          (no host call)
                                     fb_fix_screeninfo, BGRA32 at
                                     the device mode
   mmap(fd, len)        ─────────►   memory.mmap_anonymous(len)
                                     record FbBinding(addr,len,w,h)
                                     host.bind_framebuffer(...)  ───►  registry.bind(pid,...)
   *(uint32_t*)px = ... (writes pixels into process Memory SAB —
                         host sees them through the same SAB)
   ioctl(FBIOPAN_DISPLAY) ───────►   no-op success                     (no-op)
```

The display mode is device state in `crates/runtime-core/src/framebuffer.rs`. It boots at 640×400, the mode fbDOOM was written against. A program selects another mode with `FBIOPUT_VSCREENINFO` before it maps or writes the device: any `xres` × `yres` from 1×1 to 3840×2160 at 32 bits per pixel. A mode out of range or another pixel depth is `EINVAL`, and `FB_ACTIVATE_TEST` in `activate` checks a mode without setting it. The virtual size always equals the visible size, because the device does not pan. Everything the device reports follows the mode: `xres`/`yres`, `line_length`, `smem_len`, the length an `mmap` must request, and the `bind_framebuffer` call that sizes the host canvas. The mode lasts as long as one process owns the device. When ownership is released (the owner's last fd and any mapping are gone, or the owner exits), the device returns to 640×400 before another process can claim it. Each program therefore starts from the boot mode rather than whatever the previous owner chose, and a program that needs another mode selects it. This differs from Linux, where the mode stays after its setter exits, so an `fbset`-style tool that sets a mode and exits does not carry it to the next program.

A mode change is `EBUSY` while the caller has the device mapped or write-bound, or while another process owns the device. The bound buffer has the old size, and resizing it under a program that draws into it needs a buffer replacement the device does not do. The same mode is always accepted, so a program that sets the mode it already has still works after `mmap`. To keep "only the owner holds a binding" true, `mmap` and the first `write` claim device ownership, so a fork child that keeps the parent's fd gets `EBUSY` while the parent owns the device. The ioctl contract declares `FBIOPUT_VSCREENINFO` as `In`, so unlike Linux the kernel does not copy the accepted mode back into the caller's struct; the caller reads it with `FBIOGET_VSCREENINFO`.

The guest's mmap pixel buffer lives inside its process's Wasm memory. The
`bind_framebuffer` callback reports `(pid, addr, len, w, h, stride, fmt)` to
the host. Node consumers can read that range directly. In the browser the
kernel worker copies it, on a 16 ms presentation timer, into a fixed-size,
non-growable shared pixel buffer. The UI receives only this display buffer;
it never receives the guest's `WebAssembly.Memory`. The browser canvas reads
the display buffer on `requestAnimationFrame`. Write-based bindings already
send pixel deltas and need no process-memory reference or presentation timer.
There is no additional guest syscall in either path.

This browser ownership boundary matters on WebKit: a shared Wasm memory's
maximum spends reservation capacity even when most pages are unused. A clone
in the persistent UI realm can keep the entire process address space charged
after its Worker terminates, until that realm's collector runs. Independent
pixel storage costs only the framebuffer's actual length and cannot retain a
retired guest address space. `attachCanvas(canvas, registry, pid)` consumes
only this independent storage. It checks existing and newly published
bindings and refuses a missing mirror with a diagnostic, retiring its own
animation callback and registry subscription. It never recovers a guest
memory from the browser proxy. An explicit memory accessor remains available
to a renderer inside the owning realm; browser consumers use the independent
pixel path. Stopping either attachment retires its animation and ownership
subscription. Memory growth requires no UI rebind: the worker
reads the current guest buffer for each copy. Node has no separate browser UI
realm and retains its direct-mapping presentation path.

Cleanup paths (`munmap`, last `close` once unmapped, process exit, `exec`) clear
the binding and call `unbind_framebuffer(pid)`. Every browser framebuffer
message carries the process execution generation. Exit and exec stop the
exact generation's pixel copier and await acknowledgement that the UI removed
its display binding. Delayed messages from an old generation cannot remove or
replace a successor's surface. BrowserKernel no longer exposes a framebuffer
process through `getProcessMemory()`; consumers use `KernelHost`'s framebuffer
handle. `fork` does not auto-bind the child (one mapping per process;
documented limitation).

ABI version bumped 5 → 6 to capture the new `repr(C)` structs `FbBitfield`, `FbVarScreenInfo`, `FbFixScreenInfo`. See `crates/shared/src/lib.rs::fbdev` and `abi/snapshot.json`.

## Mouse input (`/dev/input/mice`)

The kernel exposes a Linux `mousedev` PS/2 surface so unmodified fbdev software (fbDOOM, etc.) gets mouse input from the browser canvas. Direction is reversed vs. fbdev: events flow **host → kernel → process**.

```
   browser main thread                kernel-worker / kernel              user process
   ─────────────────────              ──────────────────────             ─────────────────
   canvas mousemove   ────►  postMessage("mouse_inject")
                             kernel_inject_mouse_event(dx,dy,btn)
                                                   ─────►  mouse::inject_event
                                                           encode 3-byte PS/2 frame
                                                           push to global VecDeque (4096 cap)
                                                                                   ◄────  open("/dev/input/mice", O_RDONLY|O_NONBLOCK)
                                                                                          single-owner via MICE_OWNER (second open from another pid → EBUSY)
                                                                                   ◄────  read(fd, pkt, 3)
                                                           drain bytes from queue
                                                                                   ─────►  decode + apply (e.g. ev_mouse for fbDOOM)
```

The kernel buffers raw 3-byte packets — there is no userspace queue until the process allocates one and tells us about it, and a kernel-side queue lets `read()` complete synchronously without a host round-trip. The buffer is bounded at 4096 packets with whole-packet drop on overflow (≈10s at 400Hz). `poll()` returns `POLLIN` only when bytes are queued; `O_NONBLOCK` reads return `EAGAIN` when empty.

Single-open semantics match real Linux mousedev exclusive-grab. The host inverts browser `deltaY` (browser positive-down → PS/2 positive-up) before injecting, so the kernel queue holds canonical PS/2 sign convention. ABI version bumped 6 → 7 to register the new `kernel_inject_mouse_event(i32, i32, u32) -> ()` export.

Browser input ownership ends on window blur or source shutdown. The evdev
source tracks delivered presses independently of keys queued behind clipboard
negotiation, releases actual held keys before their modifiers, and discards
undelivered queued keys when ownership ends. A keyup for a guest-owned key is
forwarded using its original keycode even outside the capture gate, without
preventing browser behavior. Pointer-down modifier flags are reconciled in the
capture phase before the Modeset pane injects its absolute pointer/button frame.
The pane owns its own button state and releases both its legacy PS/2 and evdev
feeds on cancelled gestures, lost capture, blur, or teardown.

Browser pointer adapters reconcile the complete `buttons` snapshot on motion,
press, release, and KMS re-entry. Overlapping button changes may arrive as
`pointermove` rather than additional down/up events (see the
[Pointer Events button rules](https://www.w3.org/TR/pointerevents3/#chorded-button-interactions)).
A gesture must start on the owned surface before motion can introduce new
presses; hover entry with a button held does not fabricate a click. A zero
snapshot repairs missed releases. The Modeset pane tracks the gesture's pointer
ID so another finger or a hovering mouse cannot clear its button state.
Full snapshots release old buttons before
introducing new presses, and both KMS pointer feeds place motion before the
button edge. Node's translated-event input API and the kernel ABI are unchanged.
The session KMS pointer adapter sends each complete evdev frame through the
existing Node/browser batch transport: position records and their `SYN_REPORT`
first, then changed buttons and their own `SYN_REPORT`. The worker preserves
record order and schedules blocked-reader wake work after each complete frame.
Repeated updates are retained; there is no motion coalescing or frame dropping.
Adapters without the optional batch method send the same records individually.

SDL2's direct evdev backend merges pending keyboard and pointer records by
kernel timestamp, retaining a 32-record read batch per device. Reading all
keyboard records before the pointer could deliver Tab or a modifier before an
earlier click. The event order fix is inside SDL2 and is shared by its Node
and browser consumers; it changes neither device records nor the kernel ABI.

Evdev device state is independent of each reader's bounded event ring. The
kernel retains absolute pointer axes before delivering records, so
`EVIOCGABS(ABS_X/ABS_Y)` returns the current value as well as its range,
including after overflow or when the device was not open. `EVIOCGKEY` likewise
retains held buttons. SDL2's ordinary mouse backend drains stale records after
`SYN_DROPPED`, waits for a report boundary, and restores position and buttons
from these queries. It releases old buttons before introducing new presses.
Relative motion and wheel deltas lost to overflow cannot be reconstructed.
Keyboard and touchscreen recovery are outside this mouse correction. This
uses the existing Linux evdev recovery protocol on both hosts; the syscall
numbers, structures, and ABI version are unchanged.

## Host clipboard (`/dev/kandelo/clipboard`)

Text the user pastes over a machine reaches the guest the way a VM guest agent
(SPICE's `spice-vdagent`) gets it: the host feeds a device, and an agent in the
guest turns it into the desktop's own clipboard. Three layers, each usable
without the next. Copy-out, the reverse direction, runs through the same
device and agent (below).

```text
 browser `paste` event          BrowserInputSource (clipboard feature)
        │  text                   holds the chord + later keys
        ▼
 offerClipboardText(text)      BrowserKernel / NodeKernelHost (same API)
        │                       CRLF → LF, ≤ 1 MiB, never truncated
        ▼
 kernel_clipboard_stage ×N     kernel worker: scratch-sized chunks,
 kernel_clipboard_offer()        one kernel entry, then wake parked readers
        │
        ▼
 /dev/kandelo/clipboard  ──►  kclipd (read one record, block when empty)
        ▲                          │ ext_data_control_v1 set_selection
        │ {seq, status}            ▼
 kernel_clipboard_ack(seq) ◄── write(ack)   wlcompositor selection → foot
   (host timer, only while pending)
```

- **The device** (`crates/runtime-core/src/clipboard.rs`) holds at most one
  unread offer; a newer one replaces it, and a record already being read is
  finished first. Each offer reads as one record — a 16-byte header and the
  UTF-8 text — and a `read()` never crosses into the next record. An empty
  device returns `EAGAIN`, which parks a blocking reader until the next
  offer's wake, as `/dev/dri/card0` does. One process may hold it open, and
  last close or exit drops whatever it had not read. The state is machine-wide
  rather than per open file description, so `fork` carries nothing new. See
  `docs/posix-status.md` for the exact semantics.
- **The host API** (`offerClipboardText`, `host/src/clipboard.ts`) is the same
  on Node and in the browser. It resolves once the agent has acknowledged
  the offer, or with the reason it could not: no agent, over the cap, invalid
  text, the agent's own errno, superseded, or a 2 s timeout. The worker polls
  `kernel_clipboard_ack` every 16 ms while an offer is pending and not
  otherwise, which keeps the syscall completion path untouched. Only the
  paste gesture is browser-only: Node has no DOM `paste` event, the same
  boundary `NodeInputSource` documents.
- **kclipd** (`programs/kclipd.c`, started by `omarchydesktop`) speaks
  `ext_data_control_v1` rather than reading the device inside the compositor,
  so it keeps working when a real Hyprland replaces `wlcompositor`. It serves
  pastes by writing into the pasting client's pipe without blocking, and logs
  sequence numbers and lengths, never the text.
- **The gesture** (`BrowserInputSource`, images that declare the `clipboard`
  runtime feature): a Cmd/Ctrl+V keydown is not cancelled, so the browser's
  own paste binding decides whether it was a paste. If `paste` fires within
  500 ms, its `text/plain` is offered (unless it is empty or the text the guest
  already accepted) and the chord, with every key typed meanwhile, is
  delivered only after the agent's acknowledgement — so "paste, Enter" cannot
  run the line before the text lands. If no `paste` follows, the chord is
  ordinary keys (and Internals logs that). The window is not "until the
  next task": on macOS the page sees the Cmd+V keydown first, and the
  browser fires `paste` from its Edit menu only after the page leaves the
  key unhandled, a task or more later. Playwright's synthetic chord fires
  `paste` in the same task, so automated tests cannot catch a window that
  is too short. Internals also logs each paste's length and outcome. On failure the chord and held keys are dropped (modifier
  transitions still go through) and the KMS pane shows the cause.

The text exists in kernel memory only between the offer and the agent's read;
it is never a file, so it cannot reach a persisted mount or a shared snapshot.

### Copy-out (guest → host)

```text
 copy chord keydown              BrowserInputSource (clipboard feature)
        │  before the chord's keys are emitted
        ▼
 startHostClipboardCopyOut      navigator.clipboard.write(ClipboardItem
        │                         whose text is a pending promise)
        ▼
 waitForGuestClipboardText()    BrowserKernel / NodeKernelHost (same API)
        │                         sample kernel_clipboard_guest_generation,
        │                         poll it every 16 ms for up to 2 s
        ▼
 foot copies → wlcompositor selection → kclipd (ext_data_control_v1)
        │  reads the offer through a pipe, whole, ≤ 1 MiB
        ▼
 write(KIND_GUEST_TEXT record) ─► /dev/kandelo/clipboard: guest text,
                                   generation + 1
        ▼
 kernel_clipboard_guest_read ×N  → UTF-8 text → resolves the promise
```

- **kclipd reports every selection it did not set.** Its own selections
  (host text it installed) are recognised by the source it still holds: the
  compositor cancels that source before announcing any replacement, so a
  selection that arrives while kclipd holds one is its own echo. The rest
  are read as text (`text/plain;charset=utf-8`, then `text/plain`, then
  `UTF8_STRING`) and written as one `KIND_GUEST_TEXT` record in one
  `write()`. A selection over 1 MiB, or with no text type, is not reported:
  never a truncated copy.
- **The device keeps only the latest report** and a generation counter
  that changes with each one. Neither is readable by the guest; the host
  reads them through `kernel_clipboard_guest_generation` and
  `kernel_clipboard_guest_read`, which copies the text out in scratch-sized
  chunks within one kernel entry. Release drops the text, so a copy
  gesture that sees the counter move after the agent has exited reports
  `no-agent` rather than putting an empty string on the host clipboard.
- **The host copies out only after a copy gesture**, never on every
  selection change: a selection made in the desktop is not the user asking
  for their own clipboard to change. The wait samples the generation before
  the chord reaches the guest, so the guest's copy cannot land before the
  host starts watching; a chord that copies nothing (`Ctrl+C` in a
  terminal is SIGINT) times out after 2 s, and the host clipboard is left
  as it was.
- **Why the clipboard write starts at keydown.** Safari and Firefox let a
  page write the clipboard only inside a user gesture, and the guest's text
  arrives well after the keydown handler returns. A `ClipboardItem` whose
  data is a promise is created in the gesture and filled when the text
  arrives; a rejected promise writes nothing. Without `ClipboardItem` the
  text is written with `writeText` once it arrives.
- **Latest copy wins for keyboard copies.** A successful copy-out records
  the text as the one the guest already holds, so the next host paste of
  anything else is offered and the same text is not re-offered.

## Kandelo exchange (`/run/kandelo/exchange`)

Kandelo exchange moves files into and out of a running machine: a dropped or
picked file arrives as an ordinary file a guest program reads, and a file a
guest publishes reaches the host as an output the embedding app decides what
to do with. It is independent of drag and drop; the design is
`docs/superpowers/specs/2026-10-21-kandelo-exchange-design.md`.

```text
 host.exchange.offer(items)       NodeKernelHost / BrowserKernel (same API)
        │  Blobs stay on the main thread; the kernel holds source numbers
        ▼
 kernel_exchange_begin / _add_entry / _commit   one kernel entry, scratch lease
        │
        ▼
 inbox/<batch-id>/…  ◄── consumer holding `events` reads `batch <id>`
        │                 reads files (bytes fetched from the Blob on demand)
        │                 rmdir inbox/<batch-id>  → settled
 work/clone → work/<n>/ ──rename──► outbox/<name>  (frozen, gets an ID)
                                        │ output-published
                                        ▼
 host.exchange.onOutput(listener)  lease until the listener settles and its
                                   streams close, then the kernel removes it
```

- **The filesystem** is a kernel tmpfs mount at `/run/kandelo/exchange`
  (`crates/runtime-core/src/exchange/`), present on every machine that boots
  from a kernel rootfs image: the kernel creates the mount point when it loads
  the image. `statfs` reports `f_type` `0x4B584348` ("KXCH") and the real
  quota. The fixed layout is `events` and `work/clone` (character devices,
  `root:exchange`, 0440), `inbox/` and `outbox/` (0770) and `work/` (0750),
  with the `exchange` group GID 120. The legacy raw host-root Node mode (no
  rootfs image, the host's `/` as the root) has no exchange mount, so its
  paths fail with `ENOENT`.
- **Inputs.** `events` has a single consumer (a second open is `EBUSY`). Its
  first line says whether a host output listener exists (`outputs accepting`
  or `outputs none`), and each committed batch adds `batch <id>`. An empty
  device returns `EAGAIN`, which parks a blocking reader until the next line.
  A batch offered with no consumer waits, and becomes visible when a consumer
  opens `events`. Input files are owned by the consumer with group 120, mode
  0440, and are read-only to everyone (`EPERM` on a write open). Their bytes
  stay in the host's Blob until a read asks for them: the kernel returns
  `EAGAIN`, the worker fetches the range from the main thread, and the read
  is retried. Metadata is extended attributes (`user.kandelo.id`,
  `user.kandelo.source`, `user.mime_type`, `user.xdg.origin.url`,
  `user.kandelo.original_name`, `user.kandelo.index`). Removing the batch
  directory settles the batch with its last `user.kandelo.status`. A source
  is released when no name or open description holds its file any longer;
  the host learns of it after the settlement that caused it.
- **Stream inputs.** A host `ReadableStream` becomes a FIFO in the batch
  (`crates/runtime-core/src/exchange/streams.rs`): `st_size` 0, `lseek`
  ESPIPE, read once. The host holds its writer from the moment the batch
  appears, so opening it never blocks, and no guest may open it for
  writing (EPERM, root included). The host writes only what the 64 KiB
  FIFO has room for and is told of more room as readers drain it, which is
  the backpressure. The end of the host stream is end-of-file; a host
  stream error makes reads fail with EIO once the buffered bytes are read,
  so a truncated input never looks complete. When no name and no reader
  remain, the host cancels its stream.
- **Outputs.** Opening `work/clone` creates a session directory `work/<n>/`
  owned by the opener, removed with everything unpublished in it when the
  description's last reference goes. Renaming a regular file from a session
  to a direct child of `outbox/` publishes it. Publishing fails with `ENXIO`
  without a host output listener, `EBUSY` while anything has the file open or
  mapped, `EEXIST` for a name already in `outbox/`, `ENOSPC` beyond 64
  outputs (or beyond 8 unfinished streams), and `EPERM` for directories and
  symlinks. A published output is frozen (`EPERM` on any change) and gets its
  own `user.kandelo.id`; its `user.kandelo.derived_from` lists the input IDs
  it came from. Unlinking it withdraws it.
- **Streamed outputs.** A FIFO published from a session is read by the host
  once, as it is written. Its writer opens it only after publishing; the
  open blocks until the host starts reading (`O_NONBLOCK`: ENXIO), as for
  any FIFO without a reader. Before closing, the writer declares how it
  ended by setting `user.kandelo.end` once, to `complete` or
  `aborted <reason>`; later writes fail with EPERM. The host's stream closes
  only for `complete`; `aborted` and no declaration at all are errors, so a
  crashed writer never looks finished. If the host's lease ends first,
  writers get EPIPE and SIGPIPE.
- **The host interface** (`host/src/exchange-controller.ts`) is the same on
  Node and in the browser. `offer()` resolves once the batch is visible to
  the guest, or rejects with a reason (`consumer-timeout` after 30 s by
  default, `quota`, `invalid-name`, `aborted`, `failed`); its batch exposes
  `settled`, `released`, status changes and `cancel()`. `onOutput()`
  registers the single output listener for as long as its `AbortSignal` is
  live. An output's lease lasts until the listener's promise settles and
  every stream from `read()` has closed, so an ignored output is released at
  once. A stored output may be read any number of times, by range; a
  streamed one once. Nothing in the platform turns an output into a file or
  a download. The browser app opens an output of type
  `application/x-kandelo-terminal-command`, emitted by the shell
  `kandelo-page-terminal` helper, as a terminal running the command it carries instead of offering it in its tray (see "Terminal
  requests" in `docs/browser-support.md`); that is the app's use of an
  output, not a platform behavior.
- **Quotas.** `work/` and `outbox/` together hold at most min(256 MiB, a
  quarter of the kernel's maximum memory), because those bytes live in
  kernel memory; past it writes fail with `ENOSPC`. The kernel stages at
  most 16 batches of at most 1,024 entries, 16 directories deep, and 32
  work sessions.
- **Activation.** The kernel starts the image's agent,
  `/usr/libexec/kandelo/exchange-agent`, when a batch waits for a consumer
  and nothing holds `events` (`crates/runtime-core/src/exchange/activation.rs`).
  It checks the path by ordinary resolution and exec permission at every
  offer. It creates the agent's process record itself: a child of init, root
  with no supplementary groups, cwd `/`, its own session, stdio on
  `/dev/null`, environment `PATH` and `KANDELO_EXCHANGE`. The host launches
  it through the same exec-target and Worker path as a `posix_spawn` child.
  The kernel asks for that by queueing an activation-check notification; the
  host answers by calling `kernel_exchange_activate` with the time, which
  returns the pid to launch. The agent is `starting` until it opens `events`
  and `ready` after. Exiting first, or an exec failure, is a failure: the
  kernel backs off 250 ms, doubling to 5 s, and resets once a consumer has
  been ready for 2 s. Init reaps the agent and reports how it ended. With no
  executable at the path and no consumer, an offer fails at once as
  `unavailable`. The embedder option `exchange: { activation: "off" }`
  (default `"on-demand"`) stops the kernel from ever starting it; batches
  then wait for whatever consumer comes. `host.exchange.consumer`,
  `consumerState()` and `onConsumer()` report the state, the activation
  setting and the last failure.
- **Guest userland** (`kandelo-exchange` package, sources in
  `programs/kandelo-exchange/`, part of the base rootfs). `kxchgd` is the
  agent at the agent path. It switches to the account named in
  `/etc/kandelo/exchange.conf` (`user maker`; it must be in the `exchange`
  group, GID 120) before it opens `events`, because batches belong to the
  consumer's credentials as of that open. For each batch it re-reads the
  rules in `/etc/kandelo/exchange-handlers.d/` (owned by the handler
  account) over `/usr/share/kandelo/exchange-handlers.d/` (vendor), merged
  by file name, an empty file masking. A rule owned by anyone else, or that
  others may write, is ignored. The first rule, in file-name order, that
  matches every top-level entry runs in a fresh work session with the batch
  directory as `argv[1]`. Its outcome becomes the batch status (`done`,
  `failed: exit N`, `no handler: NAME`, or the handler's own), and the
  batch is removed. `kxchgd` exits after 60 s idle. The vendor catch-all
  `99-save` (`exchange-save`) copies entries into `~/Downloads`, reads
  streams to end-of-file, and names collisions `name (2).ext`.
  `kandelo-exchange` runs a command in a session, acknowledges batches and
  manages rules; `kandelo-publish` publishes stored and streamed outputs.
  `<kandelo/exchange.h>` spells the paths, attribute names and session and
  publish helpers, and the `attr` package's `getfattr` and `setfattr` let
  shell handlers read and set attributes.

Gated by `host/test/exchange-node.test.ts` with
`programs/exchange-consumer.c`, `host/test/exchange-agent.test.ts` (the
userland), `host/test/exchange-controller.test.ts`,
`host/test/exchange-host.test.ts` and the `exchange` tests in
`crates/runtime-core`.

## Audio output (`/dev/dsp`)

Kandelo separates the Unix compatibility API from its physical audio
transport. OSS is the first frontend; the state below it is an
implementation-neutral, playback-only PCM stream rather than an ALSA or Web
Audio model.

```text
 SDL2 / SDL3 / Unix application
       open, ioctl, write, poll
                 |
          OSS /dev/dsp frontend
                 |
        Kandelo PCM stream core
   format + geometry + monotonic cursors
                 |
       shared bounded PCM transport
          /                    \
 Browser AudioWorklet      Node clocked sink
```

The PCM core owns requested and actual format, sample rate and channel count;
fragment geometry; 64-bit monotonic producer, consumer, and discard positions;
started, stopped, and draining state; reset generation; underrun count; and
write/drain waiters. The OSS frontend translates fixed-width `soundcard.h`
arguments into that model. No Web Audio concept appears in the guest ABI.
Configuration fields are published under a configuring flag and become visible
as one generation. Finishing a drain also advances the generation, so host
resamplers reset their phase before the next logical playback stream.

There is one physical/default playback device and, initially, one exclusive
stream. Ownership belongs to the open file description (OFD): `dup()` and
descriptors inherited through `fork()` share the stream, while a distinct
`open()` returns `EBUSY`. A surviving non-`CLOEXEC` descriptor keeps the same
stream across `exec`. There is no kernel mixer, routing policy, capture stream,
or concatenation of data from unrelated writers.

The transport reserves one 64 KiB PCM ring plus a 128-byte fixed-width control
header in the kernel's shared Wasm memory: 65,664 bytes total. The active queue is latency-sized:
four 1024-byte fragments (4096 bytes) by default, and `SETFRAGMENT` may select
another geometry up to the 64 KiB physical bound. At the default 48 kHz,
stereo S16 configuration, 4096 bytes are about 21.3 ms of queued audio. The
Node's sink receives a descriptor for this same memory. Browser presentation
uses an independent bounded mirror with the same absolute cursors and queue
capacity, as described below. Browser-engine Float32 render buffers are
transient.

Writes form one continuous byte stream and never discard previously queued
audio. Bytes from an incomplete PCM frame remain queued across later writes.
`SYNC` or final OFD close pads only a terminal incomplete frame with format
silence (`0x80` for U8 and zero for S16_LE/S16_BE) before draining; `POST` does
not fabricate padding. A frame-aligned blocking request no larger than the
active capacity waits until the entire request can be accepted, which covers
normal SDL periods. If an earlier unaligned write has left the ring ending in
an incomplete frame, a later blocking write may return the prefix that
completes that frame rather than deadlocking behind bytes the audio clock
cannot yet consume. Larger requests and nonblocking requests may likewise
report partial progress; a nonblocking write with no capacity returns
`EAGAIN`.
`poll(POLLOUT)` becomes ready only when at least one fragment is free. When the
host audio clock advances the consumer position, the kernel reconciles the
monotonic cursors and wakes writers, poll waiters, and drain waiters. Running
out of queued frames is an underrun and produces silence; it does not move the
producer or overwrite old frames.

An explicit final `close()` drains to the audio clock before releasing the
exclusive device. `SNDCTL_DSP_RESET` is the explicit discard operation for an
application that does not want to drain. Exit, `CLOEXEC`, and forced teardown
cannot keep a syscall alive, so a queued tail becomes an orphan drain: the
device remains exclusive until the host consumes that tail, then releases
automatically. This prevents a final buffer from being truncated or joined to
the next opener's stream. Caught signals interrupt a blocked write, `SYNC`, or
explicit final close through the ordinary `EINTR` path. `SA_RESTART` restarts
write and `SYNC`; an interrupted close leaves the descriptor valid for an
explicit caller retry.

In browsers an `AudioWorkletProcessor` consumes and converts PCM in render
quanta (normally 128 output frames), advances the shared consumer cursor, and
emits silence on underrun. The main thread creates/resumes the `AudioContext` and forwards a
MessagePort to its node. The kernel worker sends an independent 65,664-byte
PCM mirror over that connection. Neither browser main nor the persistent
AudioWorklet receives the kernel's shared memory (including the filesystem).
A kernel-worker relay copies newly produced ring bytes and producer metadata
into the mirror, and returns worklet-owned cursor/error publications to the
canonical transport. Seqlocks, generation fences and monotonic discard floors
preserve the single queue's capacity and reset semantics. The relay never
republishes unchanged producer/discard cursors: leaving their sequence locks
readable avoids silent quanta during idle relay ticks. If a new producer
publication overlaps rendering, the worklet can consume PCM up to its last
confirmed producer position within the current generation. Discard reads and
configuration/generation fences remain mandatory; reset invalidates that cached
bound. The relay never
advances playback; the worklet remains its clock. Audio demand reaches the UI
as a plain notification sampled in the kernel worker. Main is not the audio
clock and does not drain through a timer. At 48 kHz one render quantum is about 2.7 ms; browser
device `baseLatency`/`outputLatency` is additional and platform-dependent.
The browser host's demand-driven preparation leaves the worklet
unattached at kernel ready until native generation/state records guest audio
activity. A user gesture can prime and resume the shared context first, with
no kernel backing passed to a processor; later demand binds the normal sink
to that same context. Explicit preparation remains immediate. This preserves
browser activation separately from transport ownership and does not change
Node's clocked sink or native PCM semantics. Unused primed contexts can shut
down without a nonexistent processor acknowledgement; attached processors
still require exact detach. Module preparation has a bounded close wait,
terminal late continuations and context quarantine. Neither the module-load
activation nor public Promise-returning wrappers retain a descriptor across an
unresolved await.
After machine teardown drains the shared ring, driver close first refuses new
audio control operations and bounds settlement of admitted context transitions.
Resume and suspend each retain at most one in-flight operation; stale
continuations cannot reopen a closed driver. A still-pending transition blocks
reuse of the page-shared audio context. A missing processor detach acknowledgement
blocks subsequent shared audio attachment until reload. Both failures are
reported, but neither retains kernel memory through the independent PCM mirror,
so neither blocks replacement kernels or independent persistent-storage shutdown.
The connected processor is asked to detach before context suspension, so the
acknowledgement does not depend on post-suspension scheduling. A running
browser context is then suspended to hand already-rendered blocks to the
output device and retained for a bounded base/output-latency-plus-quantum
settlement interval. A page-shared
context survives machine switches for the suspected runtime defect recorded in
[`WEBKIT-AUDIOWORKLET-CLOSE-LEAK`](../tests/runtime-workarounds/WEBKIT-AUDIOWORKLET-CLOSE-LEAK/entry.md);
an explicitly supplied private context is closed. Before disconnecting its node
and closing the message port, the driver waits for the processor to clear both
mirror views, close its kernel connection and acknowledge detach. Later render
callbacks return false. Disconnecting alone does not end a source processor
that keeps returning true. The independent mirror bounds retained wrappers
even before collection in the persistent worklet realm.
Detach is bounded; a missing acknowledgement is reported, not proof of release.
Storage acknowledgement remains a separate ownership fact.
Preparation retains the node immediately after construction. A later connection
failure must retire that owner too; a missing detach acknowledgement cannot be
hidden by forgetting the node. State observers cannot interrupt ownership
transitions. Closing during module loading prevents subsequent node construction.
Teardown never resumes a suspended or interrupted context, preserving the
browser's user-activation boundary. Host memory admission and actual process
memory validation must still include this cross-realm transport ownership.
Native resume is requested on the trusted-gesture stack even while worklet
module preparation is pending. The render thread makes at most eight attempts
per split 64-bit cursor read; an unstable or abandoned odd sequence yields
silence for that quantum without advancing consumption. It must not spin
forever and prevent terminal detach messages from being serviced. Settled
cursors permit playback on the next quantum. This prevents an independently
reproducible worklet hang class, not proof of the cause of an application
checkpoint's missing acknowledgement.
Node uses the same cursor and wakeup contract with a wall-clock-paced null sink
for headless execution, so callbacks cannot run at CPU speed. Its running tick
follows the negotiated fragment duration, preserves fractional-frame drift,
and falls back to 10 ms polling while idle.

A permanent sink failure is distinct from recoverable browser suspension. The
host latches a shared fatal flag and wakes the kernel: writes and drains fail
with `EIO`, polling reports `POLLERR`, and final close discards the unplayable
tail, releases ownership, and returns `EIO`. If the failure arrives after an
implicit close has orphaned a tail, reconciliation discards that unplayable
tail and releases ownership; no descriptor remains to receive `EIO`. A
suspended or interrupted `AudioContext` does not set that flag; it stops the
consumer clock and applies normal queue backpressure until resume.

The AudioWorklet/shared-ring transport builds on the exploration in PR #698,
while deliberately omitting that experiment's ALSA state machine and
`/dev/snd` ABI. OSS command details are documented in
[POSIX status](posix-status.md#oss-playback-compatibility).

### Measured PCM footprint

The following historical measurements were recorded for the original PR #947
implementation. They compare its clean starting commit
`92d5940f7e0107514ea12ab813d395257678377e` with that branch's ABI 40 result.
They establish the footprint of the audio architecture in that source branch;
they are not a current ABI 43 artifact-size claim. The ABI 43 integration must
be remeasured after its package artifacts are finalized. Compressed sizes use
`zstd -19`; JavaScript totals cover the same ten existing ESM entry files on
both sides, with the new worklet shown separately.

| Artifact | Before raw / compressed | After raw / compressed | Delta |
|---|---:|---:|---:|
| Kernel Wasm | 532,311 / 143,233 B | 612,569 / 147,554 B | +80,258 / +4,321 B |
| Host ESM entries | 3,711,675 / 634,586 B | 3,771,682 / 644,709 B | +60,007 / +10,123 B |
| PCM AudioWorklet | absent | 8,863 / 2,462 B | new |
| `audiotest.wasm` | 30,180 / 13,092 B | 30,365 / 13,183 B | +185 / +91 B |
| `dsp_signal_test.wasm` | absent | 32,355 / 13,890 B | new |

The upstream integration artifacts measure as follows:

| Artifact | Raw / compressed (`zstd -19`) |
|---|---:|
| SDL2 2.32.10 `libSDL2.a` | 1,192,694 / 322,705 B |
| SDL3 3.4.10 `libSDL3.a` | 1,970,446 / 513,937 B |
| SDL2 DSP fixture Wasm | 1,573,606 / 391,329 B |
| SDL3 DSP fixture Wasm | 2,470,559 / 521,937 B |
| SDL_mixer 2.8.2 `playwave` Wasm | 1,800,045 / 434,029 B |

The installed regular-file totals are 3,864,113 bytes for the SDL2 package,
5,545,678 bytes for SDL3, and approximately 4.04 MB for the combined fixture
package. Deterministically staged package archives measured approximately
0.66 MB, 0.95 MB, and 0.70 MB respectively after `zstd -19`; exact published
archives vary slightly with provenance strings. The test-only `playwave`
package contains one 1,800,045-byte regular file; its compressed size is the
434,029-byte value above.

Steady-state transport memory is the fixed 65,664-byte allocation described
above, versus a growable old queue whose maximum occupancy was 262,144 PCM
bytes. The default active queue is 21.333 ms. A normal 128-frame browser
quantum adds 2.667 ms at 48 kHz, for 24 ms of configured software buffering
before platform-specific `baseLatency` and `outputLatency`. Node advances in
the default 256-frame (5.333 ms) fragment cadence against the same 21.333 ms
bounded queue. These are footprint and configured-buffer measurements, not a
throughput or performance claim.

## DRM/KMS (`/dev/dri/card0`, `/dev/dri/renderD128`)

Graphics execution currently remains synchronous on the kernel worker.
The maintainer's revised D-54 requires guest-local GL authority (Stage B),
Rust asynchronous scheduling and fences (C1), executor separation (C2), and
a dedicated GPU worker (C3) in the current baseline. These are planned
changes, not the architecture implemented here. Each stage must preserve
kernel ownership, ordering, mapped-buffer publication and Node/browser
parity. See the [current shipping targets](graphics/compatibility-v1.md#current-shipping-priority-2026-11-03)
and [migration plan](future-improvements.md#move-gl-authority-into-the-guest-library-and-the-rust-kernel-current-iteration).

Kernel BO references, not the host mapping inventory, own DRI pixel
backing. Unmapped PRIME imports and selected cursors retain storage after
the allocator exits. Normal OFD close and process removal share the same
DRI release collector: kernel references retire synchronously, then the
owning adapter drains final BO, framebuffer, GL, and master notifications.
Failed spawn rollback drains those effects too. GEM names and their allocator belong to the DRM open description: dup,
fork, vfork and spawn aliases share one namespace. Each entry owns one BO
reference; final namespace close releases its remaining entries. Fork
settles the deserialized snapshot's duplicate references before publishing
the shared namespace. Spawn adds references only for copied PRIME and
cursor sidecars; GEM and framebuffer tables retain their existing holds.
PRIME reimport returns an existing live handle on the same DRM file.
KMS master, cursor and event inheritance still have separate gaps; see
[graphics compatibility v1](graphics/compatibility-v1.md).

The worker's DRI registry merges changed byte runs relative to a private
snapshot of each mapping. It uses the same merge primitive as anonymous
`MAP_SHARED` publication. Allocator and importer writes both publish at
mapping, readiness, successful receive/child-wait completion, texture
submission, and cursor/scanout presentation boundaries; unchanged readers do not
overwrite newer bytes. A readiness wake is insufficient when a producer
stores pixels and sends another commit while the consumer is draining its
socket. Successful `read`, `readv`, `recvfrom` and `recvmsg` completions
therefore refresh live imported BO mappings after their output writes land
and before the guest resumes. Successful `wait4` and `waitid` completions
refresh after status/siginfo and shared-map materialization too: child exit
can publish BO bytes while leaving the parent's independent view stale.
Both ordinary/frozen retries and kernel-decided parked waits refresh before
completion publication. `waitid` succeeds with zero; a successful WNOHANG
zero may refresh without claiming a child event. Failed waits preserve their
errno and pending readers. EOF, failed receives and unrelated calls do not
perform this scan; a process without mapped imports does not copy BOs.
Refreshing a reader also refreshes its snapshot. A pending reader remains eligible for
refresh after the last writer unmaps, exits, or replaces its address space.
Publication scans retain the independent baseline without copying it when
no changed runs are found. A changed publication advances only its copied
runs, using the exact bytes that reached canonical storage, and marks
readers pending. It never rereads the live producer to advance that
baseline: stores made during the scan must remain detectable at the next
publication, including stores to an earlier byte the scan already passed.
Each reader records the canonical revision it has imported. A current
reader needs no copy; a stale reader imports only changed byte runs and
advances its baseline from canonical bytes, so a concurrent guest store
remains detectable. Unrestricted mutable `pixelView` access permanently
disables that revision shortcut for the BO. Internal read-only consumers
borrow `readPixelView`; device writes use `publishDevicePixels`.

A mapping comparison can be reused only when the existing process mutation
epoch proves every thread is parked and no vfork alias can write. The proof
is checked against the original mapped memory, before and after the scan;
unknown or running address spaces always scan. Host imports invalidate the
same epoch. A prefix comparison proves only that prefix.

Large mappings with authenticated constructor metadata use the existing
read-only Wasm comparator on 64 KiB blocks. Each mapping owns an independent,
nonshared baseline memory whose initial and maximum sizes both equal the
rounded allocation. Instances and exports exist only during a synchronous
borrow of the original process memory. Dirty blocks still use exact
changed-byte publication; small mappings, unavailable native capabilities,
and JavaScriptCore hosts (WebKit and Bun) use the JavaScript comparison with
owned-array baselines. Fixed Wasm baselines spend additional reservation
capacity on JavaScriptCore; optional comparison bookkeeping must not reduce
the capacity available to guest processes. Splits allocate independent baselines, and
retirement releases them with their mappings. No guest memory is sent to a
persistent browser realm, and no ABI or memory-budget ceiling changes.
This remains boundary synchronization, not live aliasing between Wasm memories. A snapshot is bounded by the
mapping length and BO size and retired with its mapping; backing is retired
only by the kernel's final-reference destroy notification. Partial DRI
`munmap` trims or splits that ownership instead of revoking the whole
mapping. Each surviving fragment retains its canonical BO byte offset and
one kernel reference; fork registers those offsets before priming the
child's memory. A replaced hole no longer participates in device coherence.
Split metadata and additional references are acquired before destructive
cleanup, so reference overflow leaves the mappings unchanged. Pending
reader refresh survives alias retirement, including publications made by
that retirement itself. GPU textures follow the same final destruction
event. All guest mappings and snapshots stay inside disposable workers.
The host bind import includes the canonical offset; it ships with the
matching kernel within the single program ABI 56 / host-adapter 4 family.
Fixed anonymous, private-file and new device mappings retire the affected
device interval before the host populates replacement bytes. DRI admission
stages new metadata, flushes the old aliases, then commits clipped views
with their canonical offsets. This preserves dirty storage when the same
BO is remapped through a PRIME descriptor. Allocation or bind rejection
returns temporary references and restores the old allocator and device
bindings; accepted retirement cannot revoke the newly installed view.
Framebuffer and GL command replacements install their new owner after
retiring old device bindings. Device `mremap` shrink retires only its tail through
that same plan, and an unchanged-size remap retains the existing binding.
GEM mappings cannot expand: growth, including `MREMAP_MAYMOVE`, fails with
`EFAULT` without changing the mapping or storage references, following
Linux GEM's fixed-size VMA model. The fixed framebuffer/GL command mappings
also reject expansion. Ordinary moved mappings preserve their protection
and shared-publication metadata. Broader remap flag/partial-file coverage
remains separate work; see the
compatibility ledger.

The host's independent display statistics buffer publishes the current
DRM master PID in slot 8 (zero when unowned), alongside presentation and
scanout counters, and the scanout state in slot 9 (1 while the CRTC scans
out a framebuffer, 0 while it shows nothing). The dedicated kernel worker snapshots this state on
vblank even when no framebuffer is bound. Node stats-only consumers and
browser canvas consumers observe the same owner; no guest memory is
exposed. This is host display metadata, with no kernel/guest ABI change.
Browser presentation uses ownership to hand an exited graphical
application back to its terminal while retaining the display capability
and canvas sizing for subsequent applications.

This section is the implementation walk-through; [Linux-compatible graphics devices](#linux-compatible-graphics-devices) states the device-level contract.

`crates/runtime-core/src/dri/ioctl_kms.rs` (with the device state in `dri/kms.rs`, the commit engine in `dri/atomic.rs` and the buffer registry in `dri/bo.rs`; the shared render-node ioctls stay in `syscalls.rs`) handles DRM_IOCTL_VERSION, GET_CAP, SET_CLIENT_CAP, GET_MAGIC / AUTH_MAGIC, SET_MASTER / DROP_MASTER, MODE_GETRESOURCES, MODE_GETCONNECTOR, MODE_GETENCODER, MODE_GETCRTC, MODE_SETCRTC, MODE_GETPLANERESOURCES, MODE_GETPLANE, MODE_OBJ_GETPROPERTIES, MODE_GETPROPERTY, MODE_GETPROPBLOB, MODE_OBJ_SETPROPERTY / MODE_SETPROPERTY, MODE_CURSOR / CURSOR2, MODE_ADDFB / ADDFB2 / GETFB / GETFB2 / RMFB / CLOSEFB, MODE_DIRTYFB, MODE_GETGAMMA / SETGAMMA, MODE_CREATEPROPBLOB / DESTROYPROPBLOB, GET_UNIQUE, MODE_PAGE_FLIP, MODE_ATOMIC, WAIT_VBLANK, GEM_CLOSE, PRIME_HANDLE_TO_FD / FD_TO_HANDLE, and the dumb-buffer create / map / destroy path. These are the legacy and atomic KMS interfaces a wlroots compositor such as cage or sway drives:

- **Mode objects.** One CRTC (id 1), one virtual encoder (2), one virtual connector (3) and one primary plane (4). Linux allocates every mode object and property from one id space, and libdrm clients read properties with `DRM_MODE_OBJECT_ANY`, so no two objects share an id (`crates/runtime-core/src/dri/kms.rs`). The primary plane is listed by MODE_GETPLANERESOURCES only after `DRM_CLIENT_CAP_UNIVERSAL_PLANES`, and reports the formats ADDFB2 accepts (XRGB8888, ARGB8888, RGB565, ABGR8888, XBGR8888, R8, GR88, the four 2101010 orders, ABGR16161616F and XBGR16161616F). R8 and GR88 show their channels with the channels they lack zero; 10-bit and half-float planes are reduced to 8 bits per channel (see the scanout formats below). The legacy cursor ioctl is available separately; the general plane list contains the primary plane.
- **Capabilities.** GET_CAP answers every capability Linux defines and fails with `EINVAL` for an unknown one, as `drm_getcap` does. `CRTC_IN_VBLANK_EVENT` and `TIMESTAMP_MONOTONIC` are 1 (flip events carry the CRTC id and a `CLOCK_MONOTONIC` timestamp); `ADDFB2_MODIFIERS` and `ASYNC_PAGE_FLIP` are 0; `SYNCOBJ` and `SYNCOBJ_TIMELINE` are 1 on both nodes (see [explicit synchronization](#explicit-synchronization-fences-sync_file-and-drm-sync-objects)). SET_CLIENT_CAP accepts `STEREO_3D`, `UNIVERSAL_PLANES`, `ASPECT_RATIO` and `ATOMIC` (0, 1 or 2, as `drm_setclientcap` takes it; it sets universal planes alike), and `WRITEBACK_CONNECTORS` only after `ATOMIC` (there are no writeback connectors to list). The atomic cap is advertised as soon as atomic commits are implemented (decision D-13), so a compositor that probes it takes the atomic path by itself.
- **Properties.** The planes carry the immutable `type` enum (Primary, Cursor). The connector carries `EDID` (an immutable blob, below), `DPMS`, `link-status` (Good) and `non-desktop` (0). The CRTC carries `GAMMA_LUT` and the immutable `GAMMA_LUT_SIZE` (256). The atomic properties are attached as Linux attaches them and, as Linux does, listed by OBJ_GETPROPERTIES and GETCONNECTOR only to a file that enabled `DRM_CLIENT_CAP_ATOMIC`: each plane's `FB_ID`, `CRTC_ID`, `SRC_X`/`Y`/`W`/`H` (16.16), `CRTC_X`/`Y` (signed), `CRTC_W`/`H`, `IN_FENCE_FD` and `FB_DAMAGE_CLIPS`; the CRTC's `ACTIVE`, `MODE_ID` and `OUT_FENCE_PTR`; the connector's `CRTC_ID` (one property shared with the planes). They carry `DRM_MODE_PROP_ATOMIC` and Linux's types (object, signed range, range, blob). There is no `IN_FORMATS`: no format modifiers are advertised (decision D-15, below). Any file can still read a property by id, and the master can set any mutable one through OBJ_SETPROPERTY, which becomes a one-property commit (below).
- **Legacy gamma.** The CRTC has a 256-entry gamma ramp per channel, as common 8-bit legacy drivers report through MODE_GETCRTC's `gamma_size`, following `drivers/gpu/drm/drm_color_mgmt.c`. The ramp (`gamma_store`) starts as the identity `i << 8`. MODE_GETGAMMA copies it to anyone; MODE_SETGAMMA needs the master. Both fail with `ENOENT` for another CRTC and `EINVAL` for another size, and copy red, green and blue in turn, so a fault is `EFAULT` after the channels before it moved. A complete SETGAMMA then does what `drm_atomic_helper_legacy_gamma_set` does: it makes `GAMMA_LUT` a new kernel-owned blob of 256 `drm_color_lut` entries (no file may destroy it), which `kms_color`'s legacy-gamma-reset reads back. `OBJ_SETPROPERTY` sets `GAMMA_LUT` to 0 (no LUT) or to any blob of exactly 256 entries (`EINVAL` otherwise) without touching the ramp. The CRTC holds a reference on the blob it uses, so it outlives its creator's DESTROYPROPBLOB or close and is freed when replaced. Each change of the LUT reaches the host through `host_kms_set_gamma(crtc, lut, entries)` (0 entries: none).
- **Scanout state.** SETCRTC validates its connector list as Linux does and records the mode and framebuffer, which MODE_GETCRTC and MODE_GETPLANE report. The mode lives in a kernel-owned `MODE_ID` blob (a new one only when the mode changes), as `drm_atomic_set_mode_for_crtc` keeps it.
- **One commit path.** Every change to the CRTC, its planes and its connector is a commit (`dri/atomic.rs`): a copy of the device state is staged, the whole result is checked once, and only then is the device state replaced and the host told. WHY: on a Linux atomic driver the legacy ioctls are helpers that build an atomic state, so one check gives SETCRTC, PAGE_FLIP, SETPLANE, CURSOR/CURSOR2, DPMS, SETGAMMA, OBJ_SETPROPERTY and MODE_ATOMIC the same rules and errnos, and a rejected request can never leave half of its change behind. Nothing after a successful check may fail: an internal failure there (a blob or BO that vanished) is a kernel fault that stops the kernel, never a partial commit. Legacy commits take effect when the ioctl returns, as before; PAGE_FLIP and atomic commits on a lit CRTC are pending until the vblank that completes them.
- **Event storage.** Event-requesting legacy flips, atomic commits and
  WAIT_VBLANK reserve pending metadata and completion bytes before native
  or guest-visible effects. Vblank delivery consumes that owned capacity;
  it cannot fail allocation after a successful commit promised an event.
  Operations that request no event do not reserve event storage. Fixed BO
  replacement admits its new binding in the survivor table it will publish,
  while final whole unmap needs no extra binding slots.
- **Atomic commits.** MODE_ATOMIC needs the current master and the atomic cap (`EINVAL` without it, `EACCES` on the render node). It copies each element of the request arrays into the kernel once and parses that copy, in the order Linux's `get_user` loop reaches the elements (in bounded chunks, falling back to the one element a chunk past the caller's memory would hide), so a fault or an invalid object or property id reports Linux's errno at the same element (`EFAULT`, `ENOENT`). Values are checked as `drm_property_change_valid_get` checks them (`EINVAL` for an immutable property, a value out of range, or an id that is not a live object of the property's type), then staged as `drm_atomic_set_property` stages them, and the result is checked as `drm_atomic_check_only` checks it: plane `CRTC_ID` and `FB_ID` together or not at all, formats, coordinates (`ERANGE`), sources inside the framebuffer (`ENOSPC`), damage rectangles, `ACTIVE` only with a mode, an enabled CRTC driving its connector and showing a mode the connector advertises, the primary plane present while the CRTC has a mode, and `DRM_MODE_ATOMIC_ALLOW_MODESET` for any mode, active or routing change. `TEST_ONLY` runs the check and nothing else: no host effects, events or fences (and `TEST_ONLY` with `PAGE_FLIP_EVENT` is `EINVAL`). `NONBLOCK` is `EBUSY` while the previous commit is pending. A blocking commit waits for the previous commit, applies, then waits for its own flip, and neither wait is interrupted by a signal. WHY: Linux's `drm_atomic_helper_commit` swaps in the new state at its point of no return and waits for the previous commit (`drm_atomic_helper_wait_for_dependencies`) and its own flip (`drm_atomic_helper_wait_for_vblanks`) with uninterruptible waits, so a blocking commit never fails with `EINTR` and never runs twice. Kandelo applies after the previous commit completes rather than before, so that commit's frame still gets its vblank, as Linux programs the hardware only then. Both waits park the caller on the host's ordinary EAGAIN retry path under a per-thread wait record; while the record exists the kernel leaves the thread's caught signals pending (`kernel_dequeue_signal` delivers none), as in `TASK_UNINTERRUPTIBLE`, and delivers them when the ioctl returns; default actions such as termination still apply. The parked thread cannot issue another system call, so the host's retry of its ioctl is the only call that finds the record: the retry of an applied commit only waits. `PAGE_FLIP_EVENT` reserves event space (`ENOMEM` when full; `EINVAL` when no CRTC is in the commit) and queues `DRM_EVENT_FLIP_COMPLETE` with the request's `user_data`, the CRTC id and the real vblank sequence and time when the host's vblank pump completes the commit, or at once when the commit turns the CRTC off. `PAGE_FLIP_ASYNC` is `EINVAL` (`DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` is 0). WHY the hot path stays allocation-free: a compositor issues one atomic commit per frame plus TEST_ONLY probes for direct scanout, so staging copies fixed-size state, the arrays are copied through stack buffers, and the mode list and blobs are read only when a commit changes them.
- **Planes (decision D-12).** The CRTC has a primary plane and a cursor plane and no overlay planes, and neither plane scales. WHY: the DRM uAPI leaves the plane set and each plane's limits to the driver, the host presenters show exactly an unscaled primary that covers the CRTC plus a positioned cursor, and no program Kandelo runs needs overlays or scaling. The check refuses the rest the way Linux drivers with the same planes do through `drm_atomic_helper_check_plane_state` with no scaling: scaling is `ERANGE`; positioning, partial coverage or a sub-pixel source origin of the primary, a primary on a disabled CRTC, and no primary on an enabled CRTC are `EINVAL`. The cursor plane is positioned freely (negative and off-screen positions included) but takes only a packed, zero-offset ARGB8888 image of up to 64×64, uncropped (`EINVAL`). A larger primary framebuffer still pans by whole pixels through `SRC_X`/`SRC_Y`, which GETCRTC reports as `x`/`y`.

Immediate GPU flips and the vblank pump use the same checked primary-plane
scanout helper. Both force only the displayed alpha to one, preserving BO
alpha for EGLImage siblings and restoring native framebuffer selectors,
scissor, color mask and clear color. Copying alpha only on the immediate
path would expose the browser page between otherwise opaque presentations.

- **Modifiers (decision D-15).** Framebuffers are linear, and no plane carries `IN_FORMATS`. WHY: CPU buffers are linear by definition and GPU-tier buffers are opaque native textures, so advertising a tiled layout or modifier list would describe a layout that does not exist (the same reason `DRM_CAP_ADDFB2_MODIFIERS` is 0).
- **Fences.** `IN_FENCE_FD` takes -1 (no fence) or a `sync_file` fd, whose fence the plane waits for; any other fd is `EINVAL`, as `sync_file_get_fence` fails on Linux, and so is a second `IN_FENCE_FD` on one plane in one commit. A nonblocking commit with an unsignaled in-fence swaps its state in at once (GET reports it) but latches its host effects (scanout, cursor, color stage, and the releases that follow them) at the first vblank after the fence signals; its flip events and out-fence complete at that vblank, and the CRTC stays busy (`EBUSY` for another nonblocking commit) until then. A blocking commit waits for its in-fences before its state is swapped in, interruptibly, as `drm_atomic_helper_commit` does, so it parks with no commit record and a signal can end it; legacy `OBJ_SETPROPERTY` commits do the same. A nonzero `OUT_FENCE_PTR` receives -1 when staged (`EFAULT` for a bad pointer). A TEST_ONLY commit makes no fence. A real commit creates the CRTC's next fence (one fence context per CRTC, `drm_crtc_create_fence`), installs a close-on-exec `sync_file` for it and writes the fd once the commit is certain to apply (after its check and busy test; a fault fails the commit untouched); the vblank that completes the commit signals it with that vblank's time, a commit that leaves the CRTC dark signals it at once, and a CRTC turned off by removing its framebuffer signals it with the last vblank's time. See [explicit synchronization](#explicit-synchronization-fences-sync_file-and-drm-sync-objects).
- **ACTIVE and DPMS.** `ACTIVE` off keeps the mode and planes but scans out nothing: the host is told to show no framebuffer, the cursor transport reports no image, and the vblank counter stops. A dark CRTC's output is black on every presenter (the 2D blit, the WebGL2 scanout presenter, direct GPU scanout and a GL session that owns the canvas, whose window frames do not reach a dark CRTC), cleared once per dark period, and the stats buffer's slot 9 reads 0 on Node and in the browser alike; a CRTC whose scanned framebuffer was removed is dark too. WHY: a display that is off shows nothing, so keeping the last frame on screen would present a state the system is not in. Legacy DPMS is an `ACTIVE` commit, as `drm_atomic_connector_commit_dpms` makes it: On lights the CRTC, Standby, Suspend and Off darken it and read back as Off, and after every modeset DPMS follows `ACTIVE`. Atomic writes to `DPMS` are `EINVAL`, as on Linux.
- **EDID (decision D-14).** The connector's `EDID` is a Kandelo-identified E-EDID 1.4 base block (`dri/edid.rs`) with a stable identity: manufacturer `KDL` (a code chosen for Kandelo, not an assigned PNP ID), product code 1, product name `Kandelo`, serial 1 and serial string `0001`. WHY: compositors name outputs by EDID make, model and serial, and their configuration matches on that name, so a stable identity lets a user's output configuration keep applying. Its preferred detailed timing is the connector's first mode exactly as GETCONNECTOR lists it, a display range limits descriptor (no timing formula) bounds every advertised mode, and its sizes are the connector's `mm_width`/`mm_height` (undefined when the host reports none). It claims no established or standard timings, because those name VESA timings that differ from the virtual modes. `KDL` is an unregistered virtual-device identity: EDID parsers accept any three-letter code and show an unknown one as it is, so a registered ID is not needed for correct parsing; registration guarantees uniqueness among physical products, and `KDL` is unassigned in the UEFI PNP ID registry today. Probing the connector (GETCONNECTOR, or OBJ_GETPROPERTIES on it) rebuilds the blob when the host's preferred mode or size changed, as `drm_connector_update_edid_property` replaces it, and keeps the same blob otherwise. A preferred mode that cannot be a detailed timing is a host fault (the host bounds it at 3840×2160) and stops the kernel.
- **Damage.** `FB_DAMAGE_CLIPS` is a hint: its rectangles are validated (`EINVAL` for a blob that is not whole `drm_mode_rect`s, or an empty or negative rectangle) and the blob is held by the plane state, but the host presents the whole plane each vblank.
- **Framebuffers.** RMFB of the framebuffer on the CRTC disables the CRTC, as on Linux. CLOSEFB drops the fd's framebuffer id but leaves a scanned-out framebuffer on the CRTC until the next SETCRTC or PAGE_FLIP replaces it; wlroots closes its framebuffers this way. Framebuffer ids are device-wide. Framebuffers belong to the open file: a child that inherits it through `fork()` or `posix_spawn()` shares the parent's framebuffers, and they are removed only when the last process closes the open file, as Linux does with a `drm_file`. A compositor's child that closes its inherited `O_CLOEXEC` `card0` fd at `exec` leaves the compositor's scanout framebuffer on the CRTC.
- **Cursor.** MODE_CURSOR and MODE_CURSOR2 retain main's negotiated 64×64 ARGB cursor implementation and BO references. Hosts without that transport report zero cursor capacity and reject cursor operations with ENOTSUP.
- **Master.** The first open of `card0` while no file is master becomes master, as Linux's `drm_master_open` does, so a compositor that never calls SET_MASTER (wlroots over libseat's noop backend) can modeset. DROP_MASTER and the master's last close release it; a later SET_MASTER from another file then succeeds.
- **Authentication and leases.** GET_MAGIC issues a per-open-file token and AUTH_MAGIC lets the master accept it (`EACCES` from a non-master, `EINVAL` for an unknown token such as the 0 that libdrm's `drmIsMaster` probes with). Kandelo does not gate primary-node ioctls on authentication. MODE_CREATE_LEASE fails with `EOPNOTSUPP`: DRM leases are not implemented.

Nested KMS query outputs are preprobed together before any write. DRM
leases are not implemented. The DRM
nodes report char devices 226:0 and 226:128 and are described by sysfs.
CPU-tier PRIME fds map their BO at offset zero; GPU-tier mappings fail
with EINVAL. PRIME fstat reports the BO size and anonymous-inode mode.

The connector's first mode is flagged PREFERRED so KMSDRM's mode-selection loop picks it up. The kernel derives it (`preferred_mode_size` in `crates/runtime-core/src/dri/modes.rs`) from the display the embedder reports through the `kernel_kms_report_display` export (`setKmsDisplaySize`, fed by the pane's ResizeObserver): device pixels, or a reference grid with the image's maximum. The mode follows the reported dimensions, even-aligned and scaled uniformly into [640, 3840] × [480, 2160] (or the image's maximum) so it keeps the pane's aspect; an aspect the range cannot hold is clamped per axis without scaling, and the maximum always wins. So a mode-picking client (wlcompositor, SDL2 KMSDRM) fills the pane with no letterbox; without a reported size (Node hosts, headless) it stays the historical 1920×1080@60. The preferred mode is sampled per GETCONNECTOR call and clients generally cache it at startup; resizing the pane afterwards changes presentation rather than switching the guest mode. The kernel also advertises 17 standard 60 Hz modes from 640×480 through 3840×2160, deduplicating the preferred size. Only the derived first mode is preferred. Both hosts expose this same catalog through the existing DRM ioctl. A count query reports the full list length; an undersized modes buffer is left untouched so libdrm can retry. The guest can switch modes using ordinary SDL or libdrm APIs, and the browser fits the selected scanout with letterboxing. The connector-id parameter is plumbed through but v1 advertises a single connector. `libc/glue/libgbm_stub.c` implements a 2-BO scanout ring (lock_front_buffer / release_buffer / has_free_buffers / destroy) on top of the dumb-buffer surface so KMSDRM's swap chain has somewhere to hand off frames. The `libEGL.a` / `libGLESv2.a` stubs (in `libc/glue/`) route GLES commands through the `/dev/dri/renderD128` cmdbuf to the host's WebGL2 bridge.


The EGL library imports single-plane linear dma-buf images and the GLES
library binds them to textures or renderbuffers. The image handle and its
GL siblings have independent lifetimes. The implementation and evidence
ledger is [graphics compatibility v1](graphics/compatibility-v1.md);
these interfaces do not establish complete EGL1.5 or GLES2 conformance.

GLES vertex-array buffer identity and format are tracked independently of
native WebGL state. Clearing an attribute uses a native null ARRAY binding
and `vertexAttribPointer` with offset zero, as WebGL permits. The logical
size, type, stride and original offset remain available to GLES queries;
no temporary native buffer is allocated merely to represent null. Native
changes and their inverses are checked before logical publication. A
restoration a live renderer refuses is a fatal host fault (see native
retirement below).
Deleted buffer names and backing-storage retirement remain separate, so
another context or an unbound vertex array can retain the old storage.


Compressed texture uploads use checked opaque staging rather than texture
row bands. A context admits the original signed metadata and a monotonic
upload token, copies consecutive chunks into independently owned host bytes,
then consumes that token for one full native compressed image/subimage call.
The staging acknowledgement does not promise native storage acceptance;
format-specific sizing, level and block rules remain native COMMIT checks.
The selected context, logical texture, view, storage revision and unit must
still match. Cancellation drops bytes, and an uncertain COMMIT is never
replayed. Context retirement releases staged bytes before native retirement.
The resource policy bounds one staged upload to 16 MiB per context; larger
uploads or allocation failure report `GL_OUT_OF_MEMORY`, not success or
truncation. Empty uploads still validate through the full native operation.
Positive-size NULL compressed sources are refused without synthesizing data;
ES2 defines no compressed NULL-allocation counterpart to `TexImage2D`.
Actual native compressed-format enumeration is unchanged, and no compression
extension is enabled merely by this transport. Normal rebuilt guests and
native browser compressed-format validation remain separate evidence gates.

`DRM_IOCTL_WPK_BIND_FOREIGN_TEXTURE` (a WPK extension, `'d'` nr `0xE1`) bridges the two tiers: it (re)uploads a CPU-tier bo's current pixels into a `WebGLTexture` in the calling fd's GL context — the host reads the bo's canonical SAB storage directly, so window-sized textures never squeeze through the 64 KB-capped cmdbuf TLV records. The bo handle and the GL session must live on the same fd; `libEGL` exposes the flow as `wpkEglImportDmabufHandle(prime_fd, fourcc)` (PRIME import on the EGL fd, refused with `EINVAL` when a GPU-tier bo was made in storage `fourcc` does not name, by the same `DRM_IOCTL_WPK_CHECK_BO_FORMAT` check an `EGL_LINUX_DMA_BUF_EXT` import applies) + `wpkEglBindBoTexture(handle, GL_TEXTURE_2D)` (idempotent per bo; re-call to refresh after the producer commits). Texture lifetime is tied to the bo: the last GEM_CLOSE deletes it.

`DRM_IOCTL_WPK_CREATE_GPU_BO` (`'d'` nr `0xE0`) allocates host-native
texture/FBO storage without CPU-mappable bytes. The virtual GPU has one
native renderer, independent of DRM master and of whichever process first
creates an EGL context. It prefers an already registered WebGL2 display
context and otherwise creates an offscreen resource context. A render-node
file may therefore create GPU resources before any primary-file context.
Logical GL object groups, context state and file authority remain separate;
the shared native context does not grant another context's public names or
KMS controls. Node without a configured WebGL backend returns ENOSYS from
GPU allocation and retains the existing CPU-buffer fallback.

A client can target a retained GPU BO through its window surface or import
its dma-buf as an EGLImage and attach a logical renderbuffer/texture view.
The kernel resolves per-file GEM handles to backing storage. Surface targets
and image siblings retain their own references; public image/handle deletion
does not authorize deletion of a surviving sibling's storage. GPU BOs include
color, 24-bit depth and 8-bit stencil attachments.

`GL_OES_EGL_image_external` gives every texture unit a third binding,
`TEXTURE_EXTERNAL_OES`, whose textures take only EGLImages and are sampled
through `samplerExternalOES` (wlroots samples external-only dma-bufs this
way). WebGL 2 has no such target, so the host
(`host/src/webgl/external-texture.ts`) keeps each unit's external binding in
its shadow state, separate from the unit's TEXTURE_2D binding, and an
external texture's storage is an ordinary native 2D texture (the image
sibling view) that only the draws of a program sampling it bind, to that
unit's native TEXTURE_2D, restoring the unit's 2D binding after the draw.
Why: one native binding point cannot hold both of a unit's bindings, and
binding per draw only for programs that sample external textures costs
every other draw one lookup. When `glShaderSource` gives the host a
shader that names the extension, the host compiles a rewrite once: the
shader's own `#extension GL_OES_EGL_image_external` directive defines a
private type macro as `sampler2D` (`disable` undefines it), so the type
exists exactly where the extension is enabled, even under conditional
compilation, `GL_OES_EGL_image_external` is defined as 1, and `#line`
keeps the guest's line numbers; `glGetShaderSource` still returns the
guest's text. Reflection reports `SAMPLER_EXTERNAL_OES` for those samplers.
Because WebGL then sees sampler2Ds, the rewrite also checks sampler flow
the way a conforming compiler types it, through global uniforms, array
elements, struct members and function parameters: a lookup the extension
does not define for an external sampler (any Lod, Grad, projective-Lod,
cube, 3D or shadow lookup, or `texture2D`/`texture2DProj` with a bias) and
an external sampler given to a parameter of another sampler type (or the
reverse) become calls to an undeclared function named for the misuse
(`samplerExternalOES_cannot_use_texture2DLodEXT`), so the compile fails
with that name in the info log; overloads that differ only between
sampler2D and samplerExternalOES are renamed per sampler signature and
each call to the overload its arguments select, so they stay distinct.
A sampler2D and a samplerExternalOES reading one unit are two sampler
types on one unit, which ES 2.0 section 2.10.4 makes `INVALID_OPERATION`
at draw and a `glValidateProgram` failure; WebGL compiles both as
sampler2D, so the host checks that itself, from sampler units cached per
link and per `glUniform1i`. An external texture starts with LINEAR
filters and CLAMP_TO_EDGE wraps, accepts only NEAREST or LINEAR filters
and CLAMP_TO_EDGE wraps (`INVALID_ENUM` otherwise), takes no image or
mipmap command, and its object keeps the external target
(`INVALID_OPERATION` for a 2D or cube bind, and the reverse). It samples
one RGBA image, so `REQUIRED_TEXTURE_IMAGE_UNITS_OES` is 1 for every
target and no texture unit or uniform is taken from the advertised
limits. Its sibling view copies the image only when the image's storage
write count moved (`host/src/webgl/image-writes.ts`), as 2D siblings do.

Targeting a texture at the image it is already a sibling of keeps its
sibling view: `glEGLImageTargetTexture2DOES` then refreshes the view's
copy if the image was written since, and advances the object's image
revision, as any accepted respecification does. It allocates a new view
only when the texture is not exactly that image's sibling (another image,
other levels, or a respecified texture). WHY: wlroots makes a new
`wlr_texture` over its cached EGLImage and GL texture name on every commit
of a client dmabuf, and so targets the same image at the same texture once
per client frame. Natively the texture keeps the image's storage; a new
view each time cost a texture, a framebuffer, a full copy, a retarget of
every container and two deletions per client frame.

GLSL ES 1.00's built-in limit constants (`gl_MaxVertexAttribs` through
`gl_MaxDrawBuffers`) must equal the values the guest queries, but WebGL's
compiler gives them native WebGL 2 values. Those differ where the host
reserves private uniform rows from the advertised limits (one fragment
row for the blend-fold variant; one vertex row on Firefox for the
depth-range workaround; `host/src/webgl/limits.ts`), and for
`gl_MaxDrawBuffers`, which is 1 because ES 2.0 has one color output and
Kandelo does not advertise `EXT_draw_buffers`, while WebGL 2 compilers
report the native draw-buffer count. GLSL ES reserves `gl_` names, so
the constants cannot be redefined; when `glShaderSource` gives the host
an ESSL 1.00 shader that names one, the host compiles a rewrite, made
once, in which each use in code or in a `#define` body becomes
`int(N)`, N the queried value. `int(N)` is, like the built-in, a
constant expression, not an l-value and not a macro, so other
preprocessor directives still treat the name as the engine does.
`glGetShaderSource` returns the guest's text.

OpenGL ES 2.0 has one shading language, GLSL ES 1.00, and the context
reports `OpenGL ES GLSL ES 1.00` as `GL_SHADING_LANGUAGE_VERSION`. WebGL 2
also compiles ESSL 3.00, so `glCompileShader` refuses a shader whose
leading `#version` directive names any other number (`#version 300 es`,
`#version 110`, ...) before any rewrite or translation
(`unsupportedShaderVersion` in `host/src/webgl/essl3-translation.ts`). The
shader object then fails natively, as on an ES 2.0 driver:
`COMPILE_STATUS` is `GL_FALSE`, the info log reads `unsupported shading
language version 300 es; this OpenGL ES 2.0 context supports GLSL ES 1.00
(#version 100) only` at the directive's line, a program linking it fails,
and `glGetShaderSource` still returns the guest's text. Why: compiling the
guest's ESSL 3.00 as written gave an ES 2.0 context ES 3.0 shaders
(integer types, `texture()`, `in`/`out`, ES 3.0 sampling of cube maps and
depth textures) that no ES 2.0 driver offers, and let them link with the
host's translations of ES 1.00 partners. A version that is not a decimal
number (`#version AAA`, `#version 100.0`) and a `#version` that is not
first stay with the ES 1.00 compile, which rejects them with its own log.
The ESSL 3.00 that WebGL compiles is therefore always the host's own
translation of an ES 1.00 shader.

OpenGL ES 2.0 compiles all of GLSL ES 1.00, but WebGL holds ESSL 1.00
shaders to the "minimum functionality" of GLSL ES 1.00 Appendix A: no
`while` or `do`-`while` loops, `for` loops only with a constant-bounded,
constant-stepped index, and temporary arrays indexed only by constants and
loop indices. GLES 2 drivers accept more, and guest software (and
dEQP-GLES2, e.g. `functional.shaders.indexing.tmp_array.*` and about 830
performance and stress shaders) relies on it. WebGL does not apply
Appendix A to ESSL 3.00, whose language is a superset of ESSL 1.00, so the
host compiles such a shader as an ESSL 3.00 translation with the same
meaning (`host/src/webgl/essl3-translation.ts`). The engine's own ESSL
1.00 front end stays the judge of ES 1.00 validity: `glCompileShader`
first compiles the guest's 1.00 source, and translates only when the
compile fails with nothing but Appendix A errors. ANGLE (the front end of
Chromium, Firefox and WebKit) runs its Appendix A pass only after a shader
has parsed and type-checked without error, and each of its messages is
unique to that pass, so such a shader is otherwise valid ES 1.00, while
every other failure, its info log included, reaches the guest unchanged.
Why: a translator that also had to reject everything ES 1.00 rejects but
ESSL 3.00 accepts (bitwise and modulo operators, `switch`, `uint`, array
constructors, `.length()`, `in`/`out` globals, ...) would need a complete
ES 1.00 front end of its own; asking the engine needs none, and leaves
every shader WebGL already compiled exactly as it was, at no extra cost.
The one ES 1.00 rule ANGLE checks after Appendix A, that a fragment shader
cannot use both `gl_FragColor` and `gl_FragData`, the translation reports
itself. A translated shader costs the rejected 1.00 compile, the
translation (about 0.1 to 0.8 ms for a 4 KB source in Chromium, Firefox
and WebKit) and the 3.00 compile, once per `glCompileShader`; no draw pays
anything. ES forbids linking shaders of different language versions, so
`glLinkProgram` compiles a 1.00 partner of a translated shader as its own
translation (its meaning, and `COMPILE_STATUS`, are unchanged; its info
log is now the 3.00 compile's).

A failed native ES100 compile now also retries two source normalizations,
still through the same ES100 syntax/type validator. Macro-produced `defined`
in conditional expressions is evaluated against the current macro table;
WebGL deliberately rejects that otherwise undefined GLES preprocessing
choice. Only affected conditionals change, while other directives and
malformed operators remain visible to native validation. ES100 function
bodies receive a child compound statement so their locals can shadow
parameters as §4.2.2 requires. The ES300 translation preserves that child
scope too. Same-scope duplicates remain invalid. Original guest source
bytes still serve GetShaderSource; retained private executables rebuild
the exact normalized ES100 source that passed validation. This is
compile-only work and introduces no draw/frame cost for unused features.
See the standalone WebGL scope control in
`tests/runtime-workarounds/WEBGL-ESSL100-PARAMETER-SCOPE/`.

Firefox also rejects a local that hides a global structure type when the
initializer uses a dynamic constructor. A failed-native-compile retry
alpha-renames only the proven local binding and its lexical references.
Each initializer sees the preceding binding; publishing an alias sooner
would turn its constructor into a variable reference. Same-scope duplicates
reuse the alias so they remain invalid. Member selectors and public types
retain their own namespaces. Conditional/macro bindings, local structures,
arrays and colliding parameter names remain unchanged when this lexical
proof cannot establish ownership. The standalone reproduction and removal
criteria are in `tests/runtime-workarounds/FIREFOX-ESSL100-STRUCT-HIDING/`.
This adds compilation work, with no per-frame feature bookkeeping.

A native expression-complexity rejection can also decompose a long flat
float/vector product into bounded local prefixes. The proof requires
unambiguous identifier operands with the same explicit type and precision.
Only standalone local declarations in proven function compound blocks are
split: for headers, unbraced controlled statements and initializer ranges
containing directives remain intact. In addition,
macro-expanded operands, calls, const results and self-shadowing
initializers remain with native validation. Every prefix is the original
left fold, placed first in the next expression. Multiplying independently
computed chunks would reassociate operations and change rounding. Private
names cannot capture guest identifiers, and subsequent source lines retain
their numbering. The same ES100 compiler validates the transformed full
shader; its accepted source also supplies private executable rebuilds.
The native ES100 retry runs only after an expression-complexity rejection;
ES300 output also applies the decomposition because an Appendix A rejection
can precede the native expression-budget check. Private variants therefore
receive the same bounded expressions. This adds compile-time work, with no
new per-draw/frame lookup. No application or compile-time performance
improvement is claimed.

The translation works on the shader after preprocessing
(`host/src/webgl/essl-preprocessor.ts`, ES 1.00 rules for input ANGLE has
already accepted), so each decision is about code the compiler parsed, not
text in an inactive `#if` group or an unused macro, and it emits one
output line per guest line with `#line`, so info logs and `__LINE__` keep
the guest's numbering. `#version 300 es` comes first; `attribute` becomes
`in`, `varying` becomes `out` or `in`; `gl_FragColor` and `gl_FragData`
become declared mediump outputs (`gl_FragData` an array of one, ES 2.0
having one draw buffer, so `gl_FragData[1]` stays an error); the ES 1.00
lookups take their 3.00 names where that stage has them (`texture2D` to
`texture`, `texture2DLod` to `textureLod`, ...). Identifiers that ESSL
3.00 reserves or names but ES 1.00 does not (`sample`, `layout`, `uint`,
`texture`, `round`, ...) are renamed `kandelo_essl1_<name>`, and guest
identifiers beginning `kandelo_essl` are escaped the same way, so the
renaming is injective. Uniform and attribute names are API-visible:
reflection, location queries and `glBindAttribLocation` of a translated
program translate them both ways, so the guest only ever sees its own
names. ES 1.00 lets a shader overload a built-in function; ESSL 3.00 does
not, so the name is renamed and private forwarders with the ES 1.00
signatures call the built-in, except inside constant expressions, where
the built-in is the only possible meaning. ANGLE accepts non-constant
global initializers only for ES 1.00, so the translation runs them, in
order, at the start of a new `main`. ESSL 3.00 fragment inputs cannot be
invariant and `#pragma STDGL invariant(all)` is vertex-only, so the
fragment qualifiers go and an invariant varying is renamed in both
stages: an invariance mismatch, a link error in ES 1.00, then still fails
to link. Draw-time variants (reversed depth, depth sampling, blend
folding, attribute aliasing) rewrite the ES 1.00 source as before and are
then translated the same way, so each of those rewrites stays ES
1.00-only.

`GL_OES_standard_derivatives` is advertised because WebGL 2 has the
derivatives, but WebGL 2 enables no ESSL 1.00 extension, so `#extension
GL_OES_standard_derivatives : require` failed and `dFdx` was undeclared.
Every ES 1.00 source now gets the extension the way
`GL_OES_EGL_image_external` is provided: uses of the macro name read a
private macro defined as 1, each `dFdx`, `dFdy` and `fwidth` token is a
macro that names the guest's own identifier until the shader's own
`#extension` directive (rewritten on its line) makes it the built-in, so
the functions exist exactly where the extension is enabled. The validity
compile declares them with the extension's genType signatures, so calls
type-check as against the real built-ins, and a fragment shader that
enables them is compiled as ESSL 3.00, where they are the core functions.
They do not exist in vertex shaders.

Known gaps in translated programs: a fragment shader's `invariant
gl_FragCoord` no longer requires an invariant `gl_Position` in the vertex
shader (ES 1.00 makes that a link error); a dynamically indexed
`gl_FragData` is still rejected, as ESSL 3.00 requires constant output
indices; and a sampler array indexed by a loop index (ES 1.00 Appendix A
allows it; ESSL 3.00 requires a constant expression) fails to compile.
Headless Chromium also loses the WebGL context when it
links an ESSL 3.00 program that overloads a function by array size (a
suspected engine defect, reproduced without Kandelo code; the ES 1.00
form links), so such a shader that also needs the translation loses the
context. ANGLE's own failures stay what they are in either language:
"Expression too complex" for very long expressions, a `defined` produced
by macro expansion in `#if`, and a local variable that hides a function
parameter (valid ES 1.00, where the function body is a new scope).

OpenGL ES 2.0 samples a cube map one face at a time (sections 3.7.5 and
3.7.7): the major axis of the direction selects a face, and that face's
(s, t) are wrapped and filtered within the face alone. WebGL 2 follows ES
3.0, where cube-map sampling is always seamless: linear filtering near an
edge mixes texels of the adjacent face, and no WebGL state turns that off
(reproduced in Chromium, Firefox and WebKit without Kandelo code). So a
guest cube map is stored as a native six-layer `TEXTURE_2D_ARRAY` (layer i
is face `TEXTURE_CUBE_MAP_POSITIVE_X + i`, `host/src/webgl/cube-storage.ts`),
each layer wrapped and filtered by itself exactly as ES 2.0 samples a
face, and every shader that uses `samplerCube` is compiled as its ESSL
3.00 translation, even when ES 1.00 accepts it, because ESSL 1.00 has no
`sampler2DArray`. There `samplerCube` becomes `sampler2DArray` (with
`samplerCube`'s default `lowp` precision) and `textureCube` and
`textureCubeLod` become private functions that select the face by ES 2.0
table 3.21 and sample its layer. A fragment lookup passes explicit
gradients: the derivatives of the selected face's (s, t), computed from
the derivatives of the direction in that face's frame by the quotient
rule. Why: ES 2.0 derives the level of detail from the selected face's
u(x, y) and v(x, y); `texture()` on the array would differentiate the face
coordinates themselves, which jump where neighbouring fragments select
different faces, and pick a far too small level along every edge. A bias
scales the gradients by 2^bias; a vertex lookup uses level 0 or the given
level. Reflection reports `SAMPLER_CUBE` for those uniforms. Every cube
image command (`TexImage2D`, `TexSubImage2D`, `CopyTexImage2D`,
`CopyTexSubImage2D` and the compressed commands on a face,
`GenerateMipmap`, `TexParameter`, `GetTexParameter`) works on that
storage; `FramebufferTexture2D` of a face attaches its layer; an EGLImage
exported from a face (`KHR_gl_texture_cubemap_image`) is its layer and is
orphaned on respecification as a 2D source is. `MAX_CUBE_MAP_TEXTURE_SIZE`
reports what that storage can hold: the smaller of the native cube and 2D
limits (array layers are 2D-limited; WebGL 2 guarantees at least 256
layers).

A 2D array level has one size and format for all six layers, while ES 2.0
lets each face of a level have its own while the cube is incomplete, and
every face image stays an image that can be attached, copied from or
updated. So a cube owns one or more arrays, each face image lives in
exactly one at its own layer, and images of one size and format gather in
one array: a cube specified in the usual ways (six faces per level in any
order, `GenerateMipmap`, every face respecified at a new size) has all its
images in its own array, while a face respecified apart from its siblings
moves to a second array instead of destroying their images, taking its
framebuffer attachments along. When the images a complete cube samples
are spread over arrays they are copied into the array holding the base
level; that copy goes through a framebuffer, so a format that cannot be
attached (luminance, for one) reports `GL_OUT_OF_MEMORY` there, as
orphaning a linked EGLImage source already does. A draw samples the array
holding all six base images only while the cube is complete under ES 2.0
rules; otherwise no texture, which samples (0, 0, 0, 1), because the
array allocates all six layers of a level and would otherwise accept
faces never specified (likewise, an attached face never specified is
`FRAMEBUFFER_INCOMPLETE_ATTACHMENT`). That array is bound to the unit's
`TEXTURE_2D_ARRAY` for the draw only when it differs from the unit's
guest binding; a complete cube in its own array costs a cached comparison,
and a program without cube samplers keeps the one per-draw lookup it
already made for external textures.

ES 2.0 section 3.7.9 makes the minification/magnification switch-over
point c = 0.5 when the magnification filter is `LINEAR` and the
minification filter is `NEAREST_MIPMAP_NEAREST` or `NEAREST_MIPMAP_LINEAR`
(ES 2.0's initial pair is `NEAREST_MIPMAP_LINEAR` with `LINEAR`), so a
level of detail lambda in (0, 0.5] magnifies: `LINEAR` on level 0. ES 3.0
dropped that case, and Chromium, Firefox and WebKit minify there (c = 0,
reproduced without Kandelo code), returning `NEAREST` from level 0 or a
`NEAREST` blend of levels 0 and 1. The host emulates c = 0.5
(`host/src/webgl/lod-switchover.ts`). It records each 2D and cube
texture's filters at `TexParameter`, and each context keeps the traits of
its unit bindings (and texture zero) in the summary depth-texture sampling
already kept (`samplingUnits` in `host/src/webgl/depth-sampling.ts`), so a
bind looks up only the texture it binds and a draw while no unit holds a
depth texture or a texture with the pair makes the one comparison it made
before. Otherwise the program's sampler units (cached per link and
`Uniform1i`) name the samplers that read such a texture, and the draw runs
a private variant,
built once per program and sampler set like the reversed-depth and
depth-sampling variants. In it the lookups through those samplers compute
lambda as ES 2.0 section 3.7.7 does (log2 of the larger derivative length
of (s, t) times the level-0 size, plus the bias; for a cube map from the
selected face's (s, t), as the per-face lookups do; in a vertex shader the
`texture2DLod`, `texture2DProjLod` or `textureCubeLod` argument) and call
`textureLod` at lambda when lambda > 0.5 and at 0 otherwise. Why that is
exact: `textureLod(..., 0.0)` has lambda 0 <= c = 0 in WebGL 2, so it is
the magnification ES 2.0 makes for lambda <= 0.5 (same `MAG` filter, level
0, since ES 2.0 has no base level or LOD clamps); above 0.5 both rules
minify, and `textureLod` at lambda makes ES 2.0's level choice and blend at
that lambda. A vertex shader's implicit lookups have level of detail 0 and
magnify under either rule, and ES 2.0 fragment shaders have no explicit
level of detail, so neither changes. The rewrite works on the
translation's preprocessed tokens (`textureSize` and fragment `textureLod`
exist only in ESSL 3.00, so the variant of an ES 1.00 program is its
translation): a uniform sampler, a member or constant-indexed element of
one, an element indexed by an expression (a per-index function) and a
sampler parameter of a user function (an added `bool` parameter every call
passes) are resolved; other lookups (a sampler inside a struct parameter,
an array parameter, overloads of one arity with different sampler
positions, an index containing a call) keep c = 0, as does a draw whose
variant does not compile (a sampler array indexed by a loop index, which
ESSL 3.00 rejects): those are the remaining gap, never a refused draw.
They are not silent (decision D-55): the translation returns each
unattributed lookup that may read an affected sampler, and the variant
builder reports it, or a variant that did not build, as a host diagnostic
(`host/src/webgl/diagnostics.ts`, source `GLES texture switch-over
point`) naming the process, the guest program id, the samplers and the
reason, once per linked executable, reason and sampler, at build time
rather than per draw. Compositors such as wlroots set
`LINEAR` or `NEAREST` filters, and imported foreign textures start
`LINEAR`, so their draws never select the variant; costs are measured in
`docs/measurements/2026-11-02-gles2-lod-switchover.md`.

GBM, `DRM_IOCTL_WPK_CREATE_GPU_BO` and dma-buf import share one set of
single-plane formats, each stored exactly: R8, GR88, RGB565, the four
8888 orders, the four 2101010 orders, and ABGR/XBGR16161616F. A GPU-tier
BO is a WebGL 2 texture of the format's own internal format (R8, RG8,
RGB565, RGBA8, RGB10_A2 or RGBA16F; RGBA16F renders only with
`EXT_color_buffer_float`, which the device context enables, and
allocation fails without it), with a LINEAR-equivalent stride of the
format's bytes per pixel rounded to 4 bytes. A GPU BO has no CPU bytes,
so ARGB and ABGR orders share storage; a format without alpha keeps a
stored alpha of 1.0 that rendering never writes. A CPU-tier BO imported
as an EGLImage is mirrored in a texture of the same internal format, with
an exact byte conversion each way (`host/src/webgl/cpu-image-codec.ts`:
10-bit fields swap for the ARGB order, half floats read back as float32
and convert to the same half, padding bits are preserved). An exported
GLES image's BO is described in its format's bytes per pixel. The kernel
records each GPU-tier BO's format (the allocation's fourcc, or the DRM
format naming an exported image's internal format), and libgbm and libEGL
check a dma-buf import's claimed fourcc against it with
`DRM_IOCTL_WPK_CHECK_BO_FORMAT`: a GPU BO is a texture of that format, so
a claim naming other storage (GR88 over RGB565, ABGR8888 over
ABGR2101010) or a format without alpha over storage with alpha fails
(`EINVAL`; `EGL_BAD_MATCH`), while channel order alone (ARGB over ABGR) is
not observable on a GPU BO and is accepted. CPU-tier BOs are bytes that
any format may describe, as on Linux. EGL window
surfaces, and therefore `gbm_surface`s, remain 8888 only, because
Kandelo's EGL configs are 8888 configs. General CPU/GPU coherence,
format reinterpretation and native GBM ring posting remain incomplete;
see the graphics compatibility ledger for the exact implemented scope.

Every layer sizes a pixel format from one table: the planes, bytes per
sample and chroma subsampling of each format, Linux's `drm_format_info`
for R8, GR88, RGB565, the 8888, 2101010 and 16161616F orders, and the YUV
formats NV12, NV21, YUV420, YVU420, YUYV, UYVY and P010, with each RGB
format's GPU-tier storage (its WebGL 2 internal format, which the GPU
buffer allocator, the dma-buf format check, the CPU mirror codecs and the
scanout presenters all read) and whether its alpha is padding. The kernel
(`wasm_posix_shared::dri::DRM_FORMATS`), libgbm and libEGL
(`libc/glue/drm_format_info.h`) and the host
(`host/src/webgl/drm-format-info.ts`) carry the same rows, and
`host/test/webgl-drm-format-info.test.ts` fails if they differ. Why: a
plane that the allocator, the importer, the kernel and the host size
differently is read out of bounds or misread, so the layout has exactly one
definition. MODE_ADDFB2 runs Linux's `framebuffer_check` over every plane
of the format first (a missing handle or short pitch of any plane is
EINVAL, a plane extent past 32 bits is ERANGE) and only then refuses a
format no plane of this device scans out (EINVAL, as i915 and amdgpu do at
framebuffer creation): the primary plane scans out RGB only, so a
well-formed YUV framebuffer is refused there. `DRM_IOCTL_WPK_IMPORT_IMAGE`
takes a plane of any single-plane RGB format at that format's own bytes
per pixel; the dumb buffer's allocation bpp plays no part, because a
dma-buf is bytes whose meaning the importer names.

GBM allocates a YUV buffer (NV12, NV21, YUV420, YVU420, YUYV, UYVY, P010)
as one linear CPU-tier dumb object holding every plane, as Mesa's drivers
lay planar images out: each plane's rows hold its subsampled samples
(rounded up; a packed YUYV/UYVY row ends with a whole pixel pair) rounded
to 4 bytes, one plane after another, reported through the per-plane
accessors. A YUV buffer is sampled, never rendered to or scanned out: no
WebGL 2 texture format stores YUV planes as a render target and no KMS
plane scans YUV out, so `GBM_BO_USE_RENDERING`, `_SCANOUT` and `_CURSOR`
fail with EINVAL and `gbm_device_is_format_supported` reports 0 for them
(`gbm_bo_create_with_modifiers`, whose implied usage is scanout and
rendering, therefore fails too). `gbm_bo_get_bpp` is 0 for YUV, as Mesa
reports. `GBM_BO_IMPORT_FD_MODIFIER` takes one fd, stride and offset per
plane of the format (one object or several), checks each plane against
its own object's size, and `GBM_BO_IMPORT_FD` names one plane, so it
takes packed YUYV/UYVY but not a planar format. A plane may also be a
GPU-tier object whose storage is the plane's own format (NV12's luma R8
and chroma GR88; each YUV420/YVU420 plane R8), at offset 0, since a
texture has no byte addressing; `DRM_IOCTL_WPK_CHECK_BO_FORMAT` checks it
against that plane format (EINVAL otherwise), and an import with any
GPU-tier plane refuses `GBM_BO_USE_WRITE`, whose bytes it does not have.
P010 and the packed formats have no GPU-tier plane: no GPU buffer has
R16, GR1616 or YUYV storage.

`EGL_EXT_image_dma_buf_import` imports those YUV formats with one fd,
offset and pitch per plane (planes 0 to 2; a plane the format lacks is
`EGL_BAD_ATTRIBUTE`, a missing attribute of a plane it has
`EGL_BAD_PARAMETER`, a pitch shorter than a row or a plane past its
dma-buf `EGL_BAD_ACCESS`, and every plane that names a modifier must name
plane 0's, as Mesa requires). The color-space, sample-range and siting
hints select the conversion; absent hints are BT.601, narrow range and
siting 0, Mesa's defaults. `eglQueryDmaBufModifiersEXT` reports the YUV
formats `external_only`: a YUV image is the sibling of an external texture
only (`GL_OES_EGL_image_external`), and a TEXTURE_2D or renderbuffer
target is `GL_INVALID_OPERATION`. A plane is CPU-tier bytes or GPU-tier
storage of the plane's format at offset 0 (as for GBM above; another
format is `EGL_BAD_MATCH`, an offset `EGL_BAD_ACCESS`), and
`GBM_BO_IMPORT_EGL_IMAGE` of a YUV image yields a bo with all of its
planes. Binding the image through `DRM_IOCTL_WPK_IMPORT_PLANAR_IMAGE`
gives the host the planes' bo ids and the conversion; the kernel checks
each plane against its object first (CPU bytes against the object's size,
GPU storage against the plane format it recorded and the plane's size).
The host (`host/src/webgl/yuv-convert.ts`, `yuv-gpu-convert.ts`,
`cpu-image-storage.ts`) converts the planes to an RGBA texture (RGBA8 for 8-bit formats, RGB10_A2 for P010, so
no sample loses precision) with the BT.601, BT.709 or BT.2020 matrix and
narrow or full range, reconstructing chroma by linear interpolation
between the samples where the siting hints place them, and no transfer
function (the extension keeps the source's color space). Why convert, and
when: sampling RGBA keeps an external texture to one texture unit and no
private uniforms, so `REQUIRED_TEXTURE_IMAGE_UNITS_OES` is 1 and no
advertised limit shrinks; converting only when a plane's canonical bytes
were written (each BO's write count, advanced when a CPU writer's mapping
is merged or a device writes it) means no draw and no unchanged frame
pays for it. An image with a GPU-tier plane is converted on the GPU, so
those pixels never leave it: each plane is copied (GPU planes) or
uploaded (CPU planes) into a private texture of its plane format only
when its write count changed (a GPU plane's storage write count, advanced
by every draw, clear, texture command or copy into it), and a fragment
shader computing exactly the CPU converter's arithmetic writes the RGBA8
image in a private native pass after which the guest's context is
replayed; a native error in that pass is a fatal host fault. The
converted texture's own write count then lets sibling views copy it only
after a conversion. With the image write-count audit
on (the graphics test gate), an unchanged count with changed plane bytes
is a fatal fault.

`EGL_MESA_image_dma_buf_export` describes any image with a DRM format as
dma-bufs: `eglExportDMABUFImageQueryMESA` reports the format, its plane
count and each plane's modifier, and `eglExportDMABUFImageMESA` returns a
caller-owned PRIME descriptor, pitch and byte offset per plane (one per
plane even when planes share a dma-buf, as current Mesa exports them).
A plane of CPU bytes reports LINEAR; GPU-tier storage (an exported GLES
image or a GPU BO) reports `DRM_FORMAT_MOD_INVALID`, an implicit layout,
because a native texture has no byte layout to name; importing either
works. An image no DRM format describes (for example an RGBA32F texture
image) cannot be exported: `EGL_BAD_MATCH`, where Mesa returns
`EGL_FALSE` with no error, so a caller can tell why.

In the image-backed producer path, rendering resources and presenting them
are separate operations. Authorized KMS operations select a framebuffer;
the vblank pump presents its retained GPU BO even when the producer uses
an independent render file. On the same native display context it blits
the selected FBO, with KMS row zero at the top. Primary scanout forces only
its displayed alpha to one, matching both CPU presenters; source BO alpha
remains available to image siblings. Native color masks and clear values
are restored through the same checked inverse journal. A 2D display or
a different native canvas receives an independent RGBA readback. GPU access
is synchronous inside the kernel entry while the latched framebuffer owns
its BO; only owned pixel bytes survive into detached presentation.

Native device blits/readback restore their selector, scissor and packing
inverses through the shared checked journal. They retain native handles and
scalars rather than guest memories or bindings. CPU WebGL scanout also resets
its complete draw/upload dependencies on each accepted frame. Every utility
captures the outgoing logical owner's errors before native work. Generic
presenter callbacks invalidate the muxer so later GLES work restores that
context's state. A reviewed already-current drawable release/rebind may instead
retain the exact selected owner with only its read/draw framebuffer selectors
marked unknown only if the pure synchronous logical commit changes those
references. Comparing its two local pre-commit references can add dirtiness,
never clear an earlier dirty bit. Before that owner executes again, a private checked sequence
rebinds both selectors from desired logical state; a failed prefix invalidates
and refuses dependent work. This does not treat a mutated shadow as proof of
physical selector values. First-current viewport/scissor initialization,
new surfaceless allocation, owner-dead surface collection, pending repair or
execution cleanup and client-array restoration retain full invalidation.
A forwarded drawable mark follows only its acknowledged successful pure logical
commit. Peer selection and full invalidation discard the partial witness;
a thrown full-replay prefix also revokes the previous owner's identity. The fixed GPU cursor readback, scanout and GBM front-copy/readback
helpers may preserve its selected owner after their complete checked selector
inverse succeeds. Front export retains its own errno and private errors; CPU
front bytes are published only after the final error, context-loss and pending
repair checks succeed. Failed native export or publication revokes selection
reuse. Shared query, submit, import and front-copy preparation invalidates
before pending native cleanup can change selectors. Resize invalidates before the first drawing-buffer
dimension write. Failure
or context loss also invalidates, and private device errors remain separate
from the guest's pending flags. This is selector validity, not content
immutability. Package-private immutable
graphics access exposes these native operations separately from raw kernel
memory authority. Context loss stands GPU scanout down; complete restoration
of lost resources remains an ordinary implementation gap.

The vblank pump observes every GPU-tier CRTC and the cursor plane at every
vblank (about 60 times a second), idle or not. An observation that would return what the previous
one returned is not repeated; anything that could change the result makes
the next observation do the full native work. A GPU cursor readback is
reused while the BO, its native storage, the renderer's loss count and that
storage's image write count (`host/src/webgl/image-writes.ts`) are all
unchanged and no native repair is pending. Every image write path advances
that count: draws and clears into the BO or an EGLImage sibling of it, image
commands through a sibling, a sibling view's refresh of its private copy
(the storage of a GLES image exported from that sibling), GBM front copies,
multisample resolves, mirror uploads and foreign-texture uploads. GPU-tier BOs have no CPU mapping, and
CPU-tier cursors are still read from their mapping on every observation.
Same-BO writes without another cursor request are therefore still observed.
The graphics test gate turns on the write-count audit, under which every
reuse reads back anyway and a change behind an unchanged count is fatal.
A direct GPU scanout is not blitted again while the canvas provably still
shows it: same storage, framebuffer, kernel commit count and viewport,
the canvas at the framebuffer's size, the same color-stage LUT and cursor
when a stage is in use, an unchanged loss count, no pending repair, a
context created with `preserveDrawingBuffer`, and an unchanged write epoch
of the native context (`host/src/webgl/context-writes.ts`). That epoch
counts every call on the context except a fixed list of calls that cannot
change any pixel (state, binds, queries, buffer data, object creation,
program work, `readPixels`), so writes to the source storage and every
other writer of the canvas (a GL session presenting to it, a dark CRTC's
clear, any host utility) invalidate it without being enumerated. WHY: on
an idle labwc or sway desktop in Chromium the pump otherwise issued about
3,300 WebGL calls a second, half of them `getError`, to redraw and re-read
unchanged pixels. A
reused observation issues no native call, so it neither borrows device
state nor reads the selected owner's error flags; the stats slots still
report each presented vblank.

`gbm_bo_create` treats SCANOUT as CPU-facing. Modifier-aware rendering
allocators, including wlroots' SCANOUT|RENDERING allocations, request GPU
storage. GBM native-window ring storage/posting still needs repair: its
current lock/release bookkeeping does not establish a faithful rendered
front/back-buffer contract. This limitation is not a browser boundary.

The absolute pointer defaults to a fixed 0–65535 device range on both hosts.
Display pixels are converted to these device units by the KMS session
bridge, and SDL/libinput map them into the selected output. Mode changes
and pane resizing never alter the device range cached by those clients.
The low-level `setInputCanvasDims` API remains available for embedders
that explicitly configure a different input producer's coordinate range.
Display setup, pane resizing, and guest modesets preserve that range too;
`setInputCanvasDims` is not a scanout-size notification.

Canvas-backed GL sessions draw into a host-owned offscreen framebuffer and
blit it to the canvas at presentation.
The SDK's GBM/EGL handoff reads dimensions from a registered live native
GBM window, without interpreting another backend's opaque window pointer.
EGL surface dimensions are stored independently of the current CRTC:
when SDL replaces its context before latching the new scanout, that old
scanout cannot override the new drawable and clear its completed frame.
Destroying a guest context retires its owned GL objects and shadow state,
including its current program, while preserving an independent EGL
surface and BO-owned GPU textures. The shared native WebGL context can
then serve a replacement context without replaying deleted objects. Recreating an EGL window surface
rebuilds that target before the guest's next draw, including when the GL
context survives. The shared-context multiplexer invalidates its cached
binding so the next submission binds the replacement target. GPU-backed
buffer producers retain their own targets. Node has no WebGL context and
continues to use the CPU scanout path.

The cursor plane accepts Linux's 28-byte `drm_mode_cursor` and 36-byte
`drm_mode_cursor2` layouts. Requests require DRM master and CRTC 1;
unknown flags, oversized images, and undersized buffers
fail before changing state. Images are tightly packed CPU-shared premultiplied ARGB8888
buffers, up to 64×64, independent of the allocation's original pitch,
matching [Linux's legacy cursor layout](https://github.com/torvalds/linux/blob/v6.6/drivers/gpu/drm/drm_plane.c#L959). The cursor plane is device state,
as Linux plane state is: its framebuffer, position, hotspot and one
reference on the image's buffer belong to the plane, not to the master
grant or the installing file. Dropping master neither hides nor clears it,
a new master sees it through `GETPLANE` and inherits it until it changes
it, and closing the installing descriptor leaves a legacy cursor image
alive and visible (an image that is one of the file's own framebuffers is
removed with that framebuffer, as Linux's `drm_fb_release` does).
Replacing or hiding the image releases the plane's reference. No DRM file
carries a cursor reference across fork or exec; the fork-state cursor slot
is always zero.

DRM cursor positions locate the image origin. Signed hotspot values are
virtualization hints and do not offset the image, following the
[Linux cursor contract](https://www.kernel.org/doc/html/v6.6/gpu/drm-kms.html).
SDL's KMS backend converts pointer coordinates to image coordinates on
motion, warp, and shape changes. This keeps nonzero-hotspot cursors aligned
without changing DRM semantics for other clients.

Cursor transport adds no required Wasm import. The
`kernel_kms_cursor_configure(version)` export accepts protocol 4 and returns
4, or negative `ENOTSUP` for other versions. Until negotiation, cursor
capabilities report zero and valid master cursor requests that reach the
kernel fail `ENOTSUP` before retaining a buffer. Both Node and browser hosts
negotiate support; a visible display is not required. The two cursor exports
were optional in ABI 50 and became required in ABI 51 through the export
lifecycle table. Current hosts refuse a mismatched protocol acknowledgment.

`kernel_kms_cursor_read(out, capacity)` returns 0 when unchanged, 40 after
copying one complete state, or negative `EINVAL` for a null/short output.
The 40-byte protocol-4 record contains eight reserved zero bytes (protocol 3
carried the master grant there), then eight 32-bit words: buffer ID, width, height, signed x/y, signed hotspot
x/y and actual framebuffer ID. Offset 36 is framebuffer identity, not a
reserved word. A displayed image has nonzero buffer and framebuffer IDs;
a disabled image has zero buffer, framebuffer, dimensions and hotspot.
Shared Rust constants generate the host values and the kernel-host snapshot.

Image and motion requests coalesce without losing framebuffer identity.
Before draining, the kernel reads the actual cursor plane under its global
lock; a master change does not alter the record. An authoritative disabled plane replaces a stale pending
or cached image once. A nonzero framebuffer mismatch returns `EIO` without
writing output or consuming pending state; no missing image is fabricated.
The host drains inside the vblank kernel entry before reading pixels, using
a scratch lease and owned copies, and rejects a record with nonzero reserved
bytes. Same-buffer, same-geometry images with different framebuffer IDs
are distinct replacements. The plane's reference keeps the presented image
alive; when the kernel destroys a buffer the host is still presenting (the
replacement record is already pending), the host stops presenting it rather
than read retired storage.

`KmsRegistry` refreshes the packed cursor image from its producer mapping
at vblank, using the shared GBM coherence boundary. It retains an owned
RGBA snapshot until pixels change; position-only updates reuse it. The
copy is bounded to the cursor image rather than the allocation size.
The worker composites this state
on a separate transparent canvas at vblank, independently of CPU, GPU,
or application-owned scanout, while the CRTC has no color stage.

The CRTC color stage is the legacy gamma LUT, which Linux applies to the
CRTC output after the planes are blended. The host reduces each 16-bit
entry to 8 bits as `drm_color_lut_extract` does; a table that maps every
value to itself is no stage at all, and the presenters then do exactly
what they do without a LUT. With a stage, every presenter shows the
blended, corrected frame. The 2D blit already converts each pixel on the
CPU, so it blends the cursor and looks each channel up in the 8-bit
table there (`host/src/dri/kms-gamma.ts`). Every WebGL presenter applies
the stage on the GPU instead (`host/src/webgl/kms-color-stage.ts`): the
table is a 256x1 texture uploaded once per LUT change, the cursor image
a texture uploaded once per image, and a fragment shader blends the
cursor and indexes the table per pixel with the same integer arithmetic
as the CPU stage, so both produce identical bytes and no frame is read
back to the CPU. The WebGL2 scanout presenter draws its raw scanout
texture through the stage at framebuffer size and then scales that
output as usual. A CRTC whose canvas a GL session owns (a direct GPU
scanout, a SETCRTC flip onto the session's canvas, an EGL window
present, or a frame drawn straight to the canvas) copies the frame into
a texture with a GPU blit and draws it to the canvas through the stage.
That texture keeps the frame before correction, so a new LUT or a moved
cursor is shown at the next vblank even when the guest presents nothing
more, and the frame is restored as presented when the LUT is cleared.
The cursor overlay shows nothing while the stage is active. Node and
browser run the same code. It never reads live guest memory during
that detached presentation phase and never exposes a partially drawn
application frame. Node retains the same state without a canvas.

Host address-space retirement distinguishes exec from process exit. Exec
flushes and removes old buffer mappings but retains buffer ownership and
DRM master state for open descriptions the kernel kept. The replacement
can map a retained handle into its new memory and recover its pixels.
Kernel close-on-exec and final-reference callbacks still destroy buffers
and release master state; trap/exit cleanup retains its process teardown
backstop. Both Node and browser use this same path.

Those kernel callbacks must finish, or the kernel stops. The kernel
retires a DRM buffer, framebuffer, master grant or GL session immediately:
`close`, `munmap`, `_exit` and `RMFB` have no POSIX failure for a host that
cannot release its copy, and the kernel goes on to reuse the address range
or file the object named. It then calls `host_gbm_bo_unbind`,
`host_gbm_bo_destroy`, `host_kms_rmfb`, `host_kms_drop_master` or
`host_gl_unbind`, which run synchronously in the kernel worker. Each either
completes (`dri_cleanup_status::COMPLETE`) or reports a fatal host fault:
the unmapped range must detach and its final writeback must reach the
buffer, the buffer's backing and every native GL view of it must be
deleted, and no GL execution may still hold a retired context. Whatever the
host failed to release could never be released again (a detached mapping's
lost bytes, a binding that would copy a reused range into the buffer, a GPU
object nothing will delete), so it is treated as the system breaking down,
not as a loss to record. The host reports the fault through the kernel
callback `onHostFault` with a message naming the operation, object, pid and
reason (`DriCleanupFault`, or `GbmMappingFault` from the buffer registry),
then throws out of the import. `CentralizedKernelWorker` turns
`onHostFault` into the same fatal shutdown as a trapped kernel export
(`onKernelFatal`, a `kernel fatal` diagnostic and worker termination), on
Node and in the browser alike. A host that returned anything but `COMPLETE`
would make the kernel trap (`syscalls::apply_dri_release_effect`). The exec
and exit backstop (`WasmPosixKernel.releaseProcessViews`) and the buffer
registry's own publication paths follow the same rule: a primed mapping
that has lost its address space or baseline cannot publish, and is fatal.
Native GL deletions are not deferred past these calls: the host keeps no
journal that would retry a refused deletion before later GL work, which
nothing guarantees will ever come.

The browser's optional image-owned `presentation.displayScale` advertises
a readable virtual monitor for bitmap interfaces. `displayMaxSize` selects
a CSS-reference grid without HiDPI supersampling and bounds its preferred
pixel dimensions, preserving aspect within connector bounds; the kernel
derives the mode, and the maximum wins over the minimum's scale-up. An explicit
scale applies before this maximum. The guest mode, 96-DPI reference size,
scanout, input range and cursor use one grid; this bounds real guest
framebuffers rather than only enlarging their CSS presentation. Cage's
profile opts into a 1280×720 maximum for demo responsiveness. Removing or
changing the preference invalidates a preserved pane's size report before
another client starts. Other images retain the native-device-pixel and
physical-size path when neither setting is declared. Higher standard guest
modes remain available, and this does not add live mode-switch notifications.
See [display presentation](browser-support.md) for bounds and resampling
limitations.

KMS display stats distinguish scene presentations from page flips. Cursor-plane updates do not increment scene presentation counters. Slot 0 counts
canvas presentations from the CPU/scanout presenters and successful direct
GL presents; slot 5 remains the kernel's `MODE_PAGE_FLIP` queue count. A
first frame drawn during `MODE_SETCRTC` need not issue a page flip. The
browser's restart indicator therefore samples the live presentation count
after stopping the old program and completes on a new presentation, including
for static menus. Cancelled progress subscriptions cannot revive the indicator
with late terminal output. These are host/UI changes; guest imports, the
stats buffer layout, and ABI 50 are unchanged.

`MODE_PAGE_FLIP` latches the new framebuffer as the host-side scanout immediately (`host_kms_set_fb`, same call `MODE_SETCRTC` makes, carrying the CRTC's viewport: the mode's active area at its panning offset; `host_kms_addfb` carries the plane offset, and every presenter shows exactly that region of the BO); the flip completes at the next vblank of the host's vblank pump (described below), which retires a `DRM_EVENT_FLIP_COMPLETE` into the fd's event ring only when the caller passed `DRM_MODE_PAGE_FLIP_EVENT`. Until that tick the CRTC is busy (`EBUSY`) whichever file queued the flip. Two consequences: libdrm's `drmModePageFlip → poll → drmHandleEvent` loop runs at refresh rate rather than ioctl rate, and any host-side consumer of the current scanout (the vblank pump's WebGL2 scanout presenter or the legacy 2D canvas blit used by CPU-rendered demos) always reads the most recently flipped buffer, never a double-buffered client's back buffer. The immediate latch is race-free because a well-behaved client fully paints a bo before flipping to it and only reuses the old bo after the flip-complete event.

The same tick drives `DRM_IOCTL_WAIT_VBLANK`. The kernel keeps a 64-bit vblank counter for the one CRTC, stamped with each vblank's `CLOCK_MONOTONIC` time, and follows `drm_wait_vblank_ioctl`: `RELATIVE`, `ABSOLUTE` and `NEXTONMISS` resolve a target once; a blocking wait returns `EAGAIN` onto the host's ordinary blocking-retry path, and the kernel keeps the resolved target per waiting task so the host's retries of the unchanged request continue the same wait; `_DRM_VBLANK_EVENT` queues a `DRM_EVENT_VBLANK` for the target vblank within the file's 4 KiB event space. When a tick queues an event or reaches a parked waiter's target, the kernel raises a coalesced flag that the host takes with `kernel_kms_take_vblank_wake` and wakes its parked retries at that vblank (Node and browser run the same pump). The counter runs only while the CRTC is lit (a mode set and connector DPMS On); turning it off sends queued vblank events and ends parked waits successfully, as `drm_crtc_vblank_off` does. Like Linux, the parked attempt leaves the request rewritten to its absolute target (`RELATIVE` cleared). When a handler signal ends the wait, the host's `EINTR` completion publishes that in/out argument (as it publishes every failed ioctl's argument), so libdrm's `drmWaitVBlank` retry, or an `SA_RESTART` resubmission, waits for the same vblank; the kernel forgets the task's record, so a later identical request is a new wait.

**When a vblank happens** (`host/src/dri/vblank-clock.ts`). Every mode the connector advertises refreshes at 60 Hz, and the pump in the kernel worker gives the kernel about 60 vblanks a second while it runs (from the first canvas or stats attach, or the first scanout; a kernel that never touches KMS has no pump). In Chromium and Firefox the kernel worker's `requestAnimationFrame` is the display: each vblank lands on a display frame and the host calls `kernel_vblank_elapsed` with the frame's age, so the kernel stamps flip events, `WAIT_VBLANK` replies, vblank events and out-fences with the frame's time (its `CLOCK_MONOTONIC` minus that age, never before the previous vblank). Frames are decimated to the mode's cumulative 60 Hz schedule: a 60 Hz display gives a vblank on every frame, a 120 Hz display on every other frame, and other faster rates a mix of frame spacings averaging 60 Hz (100–120 Hz panels give every other frame, 110 Hz 55 Hz, since no two vblanks come closer than 0.6 periods); a display a little faster than 60 Hz skips a frame now and then (60.05 Hz about one in 1200) so the counter keeps the mode's rate; a display or browser delivering fewer frames (a low-power 30 Hz throttle, a 50 Hz panel) gives one vblank per frame it shows, because a frame the browser cannot show is not a vblank. When no frame arrives for 2.5 periods (a hidden page: browsers stop or throttle animation frames there) and on Node, which has no display, a timer gives vblanks at the mode's rate, stamped when it fires, until frames resume. WHY frames: a free-running `setInterval(1000 / 60)` ran every 16 ms in Chromium at a phase unrelated to the display's, so about one display frame in 24 got two vblanks and under load composed frames were replaced before they were shown; Firefox ran the same timer at 58–59 Hz on the labwc desktop (about 52 Hz in an idle worker). WHY a hidden page keeps 60 Hz: the guest turned the CRTC on and only the guest turns it off (`ACTIVE`/DPMS, which stops the counter); a page nobody looks at is a monitor nobody watches, which on Linux keeps scanning out at its mode's refresh, and slowing or stopping vblanks there would make vblank counts disagree with the advertised mode or stall clients waiting for flips. The advertised mode stays 60 Hz on a 120 Hz display: the mode list does not follow the measured display rate, because the rate can change while a compositor holds a mode and Kandelo reports no connector hotplug to make it re-probe. Per engine (checked with Playwright's Chromium 153, Firefox 155 and WebKit 26.6, headless): Chromium and Firefox call a dedicated worker's animation frames on the display's frames, without any `OffscreenCanvas`, with the page's frame timestamps; WebKit's worker animation frames come from a 15 ms timer (`WorkerAnimationController`) stamped with the callback time, not from the display (the HTML standard leaves a worker's frame cadence to the browser), so a WebKit kernel worker (`isJavaScriptCoreUserAgent`) keeps the timer: following those frames ran the counter at 63 Hz undecimated and, decimated to 60 Hz, gave more doubled display frames than the timer on the labwc desktop in Playwright WebKit (39 and 60 per window against 21 and 42). Display-aligned vblanks on WebKit would need the page's own animation frames relayed to the kernel worker, which this does not do. A worker that cannot animate (the HTML standard has `requestAnimationFrame` throw `NotSupportedError` there) keeps the pump on the timer. While frames flow the pump's watchdog timer is re-armed at each frame and never fires, so the kernel worker wakes once per display frame (twice per vblank on a 120 Hz display) rather than once per 16 ms timer tick.

### Explicit synchronization (fences, `sync_file` and DRM sync objects)

Explicit synchronization lets independent programs order their GPU work
without implicit kernel bookkeeping: a Wayland client hands the compositor a
point on a timeline that becomes complete when its rendering is done
(`linux-drm-syncobj-v1`), and the compositor hands back a release point.
Every interface involved (`sync_file`, DRM sync objects, the dma-buf
implicit-fence ioctls, `EGL_ANDROID_native_fence_sync`, KMS in/out fences)
is defined over one Linux kernel object, the `dma_fence`, and two shapes
built from it: the fence array a `SYNC_IOC_MERGE` produces and the fence
chain a timeline sync object grows. `crates/runtime-core/src/dri/fence.rs`
reproduces those three shapes rather than modelling each interface, so the
cross-interface behavior programs rely on (merge a timeline point with
another fence, import that into a dma-buf, wait on it through a syncobj
eventfd) follows from one model.

Final-reference release walks owned fence containers iteratively. A long
sync-object timeline or nested array therefore uses bounded call-stack
space when retired. Shared children keep their other owners, weak poll
references do not retain the payload, and each pending host GL leaf queues
its native release exactly once when its last strong reference disappears.
Leaf-only release keeps the direct path and allocates no traversal storage.

**Fences and their sources.** A leaf fence is pending on one source until
it signals once, with an error (a negative errno) or without. A second
signal is a kernel invariant violation and stops the kernel. Sources:

- *Software*: signaled by a kernel operation. `DRM_IOCTL_SYNCOBJ_SIGNAL`
  and `TIMELINE_SIGNAL` attach already-signaled stubs, as Linux does; the
  kernel's software timeline (`SwTimeline`, Linux's `sw_sync`) is the shape
  a CRTC's out-fences use.
- *KMS*: a commit's completion at the vblank that retires it
  (`OUT_FENCE_PTR`), on the CRTC's own fence context; see the atomic
  **Fences** notes above for in-fences and latching.
- *Host GL*: a GL fence. Decision D-17 makes a fence on the virtual GPU's
  shared native context complete in submission order: every Kandelo
  consumer of its results (another session on that context, the KMS
  presenter) runs later in that same command stream, exactly as
  `eglWaitSync` already treats it, so it is created signaled and costs
  nothing. A fence on a *separate* native context has no shared command
  stream; the host retains it under a kernel-issued export id and the fence
  stays pending until the host observes its native status. The host polls
  only fences a waiter has enabled (poll/epoll, a parked wait, an armed
  eventfd), once per worker turn, because WebGL updates a sync's status
  only between tasks. Enabling is sticky, as Linux's
  `dma_fence_enable_sw_signaling` is, so a fence that a timed-out waiter
  enabled is still polled until it completes. That is deliberate: Linux
  never disarms a fence's completion path once a waiter armed it, the next
  waiter would have to arm it again at once, and the cost is bounded
  because a GL fence completes as soon as its already submitted work does
  (decision recorded with the maintainer, 2026-11-01). A context loss completes the
  fence with `-EIO`, as a device loss completes Linux fences with an error.
  The host learns of new work, and of fences the kernel released, only from
  the coalesced `IDX_FENCE_HOST_WORK` wake event, so a machine with no
  waited separate-context fence does no fence work at all.
- *kgpu*: a kgpu submission (Rust GPU slice 5, ruling G8). The new stack's
  driver turns a point of a context's work into a fence with
  `KGPU2_OP_FENCE_EXPORT` (`crates/runtime-core/src/dri/kgpu`). Each kgpu
  context has its own fence context, its seqnos the submissions', and
  `SYNC_IOC_FILE_INFO` names the driver `kgpu` and the timeline
  `kgpu-<context>`. **D-17 does not apply**: a kgpu fence is pending
  until its submission retires, which the executor reports only once the
  GPU has completed it (protocol 2), and the kernel signals it then from
  the completion, stamped with the time the kernel learned of it. A
  context loss or device reset fails it with `-EIO`. Only the executor's
  own consumers may treat it as complete earlier, by ring order: a display
  record or later submission queued behind its submission in the device's
  one FIFO outbox runs after it (`Fence::ring_ordered_for_kgpu`). Every
  other consumer -- `poll`, a `sync_file` merge, sync-object waits, the
  implicit-sync gates, KMS on a machine whose presenter is the kernel
  worker's, the CPU -- sees it pending until retirement. A submission whose
  BOs carry pending fences of another source parks its thread before it
  commits (see "kgpu buffer objects" below): a committed submission
  takes its place in the single FIFO, so holding one back there would
  stall every context and display record behind it. That park cannot
  deadlock for a reason of its own, not the GL gate's "no queue" one
  below: on a kgpu display machine the only pending fences of another
  source are KMS out-fences (sync objects attach signaled stubs, and
  old-stack GL, the only producer of host GL fences, is refused there), and
  an out-fence completes at a vblank, from the GPU worker or, while the
  device is down, from the timer clock (G6, Task 8a), never from a guest
  thread. `out_fence_completes_from_the_vblank_pump_alone` pins that the
  out-fence depends on nothing of the GPU device; Task 8a's
  `submit_parked_on_out_fence_completes_while_device_down` and
  `flip_completes_while_device_down` drive it with the device down, and
  the GPU hang watchdog (ruling F17, "Loss, status and restart") bounds a
  hung worker that is not detected as down.

**Waking waiters.** A signal (or a sync object gaining a fence) queues one
coalesced `TYPE_READABLE` wake record with the reserved index
`IDX_FENCE_READY`, which names no pipe; the host's existing broad retry then
re-runs parked sync-object waits and poll/select/epoll calls. It also
notifies epoll interests on `sync_file` and dma-buf descriptions and fires
armed sync-object eventfds. Nothing here runs while no fence changes.

**`sync_file`.** A read-only anonymous descriptor holding one fence:
`poll` reports `POLLIN` once it has signaled (a poller enables it);
`SYNC_IOC_MERGE` makes a new close-on-exec file whose fence completes when
both inputs have (signaled leaves drop out, one fence per context
survives, an all-signaled merge is a stub carrying the latest timestamp);
`SYNC_IOC_FILE_INFO` reports the file's name and status and, on request,
each unwrapped fence's timeline, driver, status and timestamp;
`SYNC_IOC_SET_DEADLINE` records a hint that no Kandelo source can act on.
`read` is `EINVAL`, `lseek` `ESPIPE`, other ioctls `ENOTTY`, and `fstat`
reports mode `0600` with no type bits, as for Linux's anonymous inode. The
descriptor shares its object across `dup`, `fork`, `posix_spawn` and
`SCM_RIGHTS`; the fork wire carries only the object's identity.

**DRM sync objects.** Every sync-object ioctl is render-allowed and works
on both nodes: `CREATE` (optionally signaled), `DESTROY`, `HANDLE_TO_FD`
and `FD_TO_HANDLE` (a close-on-exec syncobj fd, or `sync_file`
export/import at a point), `WAIT` and `TIMELINE_WAIT` (`WAIT_ALL`,
`WAIT_FOR_SUBMIT`, `WAIT_AVAILABLE`, `WAIT_DEADLINE` as a hint),
`RESET`, `SIGNAL`, `TIMELINE_SIGNAL`, `QUERY` (`LAST_SUBMITTED`),
`TRANSFER` and `EVENTFD`. Handles belong to the DRM open file description
(lowest free handle first, like Linux's idr) and are shared by its
aliases. A timeline point completes once it and every earlier point have
signaled; an unordered point starts a new chain context, as
`dma_fence_chain_init` does. Every pointer member is a `__u64`, so one
layout serves wasm32 and wasm64; the shorter encodings that older headers
produce (before `drm_syncobj_handle.point` and the waits' `deadline_nsec`
were added) are accepted too, zero-extended as `drm_ioctl` does. A blocking wait parks on the host's EAGAIN retry path
with Linux's snapshot rule: the fences a wait observes are those its
objects held when it began, or, with `WAIT_FOR_SUBMIT`, the first fence
attached afterwards. The kernel keeps that snapshot per waiting task across
retries and drops it when the call completes, its absolute deadline passes
(`ETIME`), a handler signal interrupts it, or the task or process goes
away. `TRANSFER` with `WAIT_FOR_SUBMIT` parks the same way for at most
five seconds. `EVENTFD` holds a reference on its eventfd and adds one to
its counter when the point's fence signals (or, with `WAIT_AVAILABLE`,
when it is attached).

**dma-buf implicit fences.** A PRIME descriptor's buffer carries its
reservation (`dma_resv`) for its lifetime. `DMA_BUF_IOCTL_IMPORT_SYNC_FILE`
adds a `sync_file`'s fences as writers or readers;
`DMA_BUF_IOCTL_EXPORT_SYNC_FILE` returns, as a new close-on-exec
`sync_file`, what an access must wait for (a read waits for writers, a
write for every fence; a stub when nothing is pending); and dma-buf `poll`
reports `POLLIN` once writers have signaled and `POLLOUT` once every fence
has. A KMS plane update without an explicit `IN_FENCE_FD` waits for its
framebuffer buffer's unsignaled writers, as `drm_gem_plane_helper_prepare_fb`
does (an explicit in-fence overrides them); while no buffer holds a fence
that costs one integer test per commit. Old-stack GL rendering adds no
implicit fences: under D-17 it is complete in submission order. A kgpu
submission adds its own kgpu fence to every BO it lists: as the exclusive
writer for a WRITE entry, as a reader for a READ one.

GL work waits for implicit fences too, as a Linux driver makes a job that
reads a buffer wait for its writers and a job that writes it wait for every
fence (`crates/runtime-core/src/dri/implicit_sync.rs`). Kandelo's GL runs
synchronously, so there is no job queue to wait in, and deferring the work is
not truthful (the host reads the commands from the guest's own buffer, and
every later command, query and presentation depends on them). The GL entry
points that can read or write buffer contents (command and query submission,
presentation, image import and export, foreign-texture upload) therefore
wait before reaching the host until every fence of every buffer the process
names through its DRM files has signaled; fence queries, server waits and
surface limits do not wait. Draw sampling, EGLImage sibling copies, CPU-tier
mirror uploads and publication, and readback all happen inside those entry
points, so none of them can observe a buffer whose writers are unfinished or
overtake its readers. KMS scanout waits through the plane rule above. The
grain is coarser than Linux's (the kernel cannot see which buffers a
command buffer touches, so a process waits for any buffer it names, as a
writer would), which can only delay work, never reorder it. The wait cannot
deadlock: the only fences that can be pending are a GL fence on a separate
native context (the host observes its completion) and a KMS out-fence (the
vblank pump completes it); neither depends on a guest thread. It is
uninterruptible, because on Linux the call never waits and so never fails
with `EINTR`: caught signals stay pending until it proceeds, default
actions still apply. While no buffer holds a fence it is one integer test.

**EGL_ANDROID_native_fence_sync.** `eglCreateSync(KHR)` with
`EGL_SYNC_NATIVE_FENCE_ANDROID` creates a GL fence (condition
`PRIOR_COMMANDS_COMPLETE`), or, given `EGL_SYNC_NATIVE_FENCE_FD_ANDROID`,
takes ownership of that `sync_file` (condition
`NATIVE_FENCE_SIGNALED_ANDROID`; a descriptor that is not a `sync_file` is
`EGL_BAD_ATTRIBUTE` and stays the caller's). `eglDupNativeFenceFDANDROID`
exports a GL fence once through the private render-node ioctl
`DRM_IOCTL_WPK_EXPORT_FENCE` (the kernel asks the host with the
kernel-only query `QOP_EXPORT_FENCE` whether the fence is on the shared
context or must be retained) and returns close-on-exec duplicates.
Client waits and status on an imported sync poll its descriptor.
`eglWaitSync` on an imported sync sends `QOP_SERVER_WAIT` with the
descriptor and token 0: the kernel answers itself when nothing is pending
(`ORDERED`) or when a pending fence has no native command stream to wait in
(`CLIENT_SIGNAL`, after which the caller waits on the descriptor), and
forwards exactly one pending host fence to the host, which issues the
native `waitSync` when the destination shares that fence's context.

## Wayland kiosk compositor (`cage`)

`packages/registry/cage/` builds upstream cage 0.3.1 on upstream wlroots
0.20.2. cage runs one application as its whole session: it forks and execs
the client, shows its toplevel fullscreen on the one output, and exits with
the client's status. It reaches the platform the way a Linux compositor does:

- **Seat.** libseat's `noop` backend (`LIBSEAT_BACKEND=noop`) opens
  `/dev/dri/card0` and the evdev nodes directly. The first open of `card0`
  takes DRM master, so wlroots can modeset without SET_MASTER.
- **Device discovery.** libudev-zero walks `/sys` (see "Sysfs" in
  `docs/posix-status.md`) to find the card and the input devices, and
  watches an `AF_NETLINK` `NETLINK_KOBJECT_UEVENT` socket that never
  reports a hotplug.
- **Display.** The card advertises `DRM_CLIENT_CAP_ATOMIC`, so the wlroots
  DRM backend drives the atomic interface described above: one MODE_ATOMIC
  commit per frame (TEST_ONLY probes included) and CLOSEFB.
  `WLR_DRM_NO_ATOMIC=1` selects its legacy path (SETCRTC, PAGE_FLIP).
- **Rendering.** The card has a render node, so wlroots chooses its GLES2
  renderer. It opens `/dev/dri/renderD128`, creates a gbm device on it, and
  reaches EGL through the GBM platform (`eglGetPlatformDisplayEXT` with
  `EGL_KHR_platform_gbm`). cage and sway link `kandelo-gl`, the Rust
  EGL/GLES2 driver, and reach the GPU only through kgpu
  (`kandelo.kgpu.v2`), as members of the machine's memory group. The gbm
  allocator gives wlroots kgpu BOs for its scanout and cursor buffers
  (`gbm_bo_create_with_modifiers`); wlroots binds each one as a dma-buf
  EGLImage renderbuffer, renders into it, and commits it with atomic KMS,
  which on a kgpu display machine becomes display records queued in the
  kgpu ring behind the rendering they show (ruling G8). Each frame's render
  pass exports a native fence (`eglDupNativeFenceFDANDROID`) into the
  output's timeline syncobj, and the commit names that point, exported as a
  sync file, as the primary plane's `IN_FENCE_FD` (explicit sync, ruling
  J4). A client's `wl_shm` buffer is uploaded as a texture with
  `GL_EXT_texture_format_BGRA8888` and `GL_EXT_unpack_subimage`; WebGL 2
  stores RGBA8, so kandelo-gl swizzles and repacks the rows while it copies
  them into upload staging. A readback into an XRGB8888 or ARGB8888 buffer
  (screencopy, for example) uses `glReadPixels` with `GL_BGRA_EXT`
  (`GL_EXT_read_format_bgra`), which the driver converts after the RGBA
  read under the caller's pack alignment. A GL client's `linux-dmabuf`
  buffer (a `libwayland-egl` front, an XBGR8888 kgpu BO) is imported with
  `EGL_EXT_image_dma_buf_import` and sampled in place through
  `GL_OES_EGL_image_external`; the compositor's submissions name it READ
  only, so its read never serializes the client's next frame (ruling F19).
  A CPU-tier dma-buf import is `EGL_BAD_MATCH` (ruling J14), which the
  client sees as a refused `linux-dmabuf` buffer. `WLR_RENDERER=pixman`
  composites into DRM dumb buffers, which the GPU worker's presenter scans
  out from the CPU, and reads a client's `wl_shm` pool by mapping the pool
  fd, a PRIME fd or a memfd. The Node smokes run pixman on ordinary
  machines; `host/test/kgpu-desktop.test.ts` runs the GLES2 renderer on a
  Node display machine against the WebGL 2 test double.
- **Input.** libinput's udev backend reads the evdev devices, and cage
  routes keys and buttons to the focused toplevel.

cage offers no layer shell, data-control, tiling or multi-window layout, so
the desktops (`wldesktop`, `omarchydesktop`, `hyprdesktop`) and their shell
clients (Waybar, mako, quickshell, kclipd, qtgallery) stay on `wlcompositor`.

The browser shell image carries cage as a lazy file, and its `cage` machine
runs `cage -- foot`. The machine is a kgpu display machine (`kgpu-display`,
with `memory-group` and `evdev-input`; slice 7 ruling J2): the GPU worker's
presenter shows every display record on the pane's sink canvas, GLES2 frames
and pixman's dumb buffers alike. Cage 0.3.1 has no renderer-lost listener,
so after a kgpu device reset a Cage session stays black until it is
restarted; that is Cage's boundary, not a platform one. The connector's
preferred mode follows the containing layout viewport's device pixels (or
its explicit bitmap render scale). The fitted guest canvas is not display
authority: changing a guest framebuffer's backing size or aspect must not
withdraw the monitor mode that the guest selected before its first page
flip. `LiveKernelHost.attachKmsDisplay` accepts a host-local
`displayViewport` element for this purpose, observes genuine viewport
resizing, and never sends that DOM element to a worker. Standalone canvas
embedders may retain the canvas itself as their physical surface. Closing or
remounting a pane retires or replaces the observation target. Terminal and
demo dock controls reserve the same row height, so switching views does not
invent a monitor resize while a hidden KMS pane is being measured.

Gates: `host/test/cage-smoke.test.ts` (a raw libwayland client gets a
configure, a presentation feedback after a real page flip, the keymap, a key
and a button), and foot, GTK3, libkwl and wlterm as session clients
(`host/test/{foot,gtk3,libkwl,wlterm}-smoke.test.ts`), all on the pixman
renderer. The tests share the session root in `host/test/wlroots-session.ts`.
`apps/browser-demos/test/kandelo-cage.spec.ts` gates the GLES2 renderer in
the browser. It uses the shared persistent-page fixture to exercise the
storage-backed computer bootstrap. A failure to open the browser's OPFS
root reports the native operation, error name/message and retained cause
before any guest worker starts; it is not evidence of a compositor crash
or of memory exhaustion. Repeated Cage checks cover keyboard repaint,
host viewport resizing, clean client/display release and live machine
restarts. The retained terminal fits after observed visibility and the
following animation frame, allowing xterm's hidden renderer to resume
before it measures the new scroll range. Each terminal cancels its own
visibility observer and scheduled fit when disposed. See the
[Cage follow-up PR](https://github.com/Automattic/kandelo/pull/1678) for scope and
current validation.

## Wayland tiling compositor (`sway`)

`packages/registry/sway/` builds upstream sway 1.12 on the same wlroots
0.20.2 and seat, discovery, display and input path as cage, plus json-c for
its IPC. The package also ships `swaymsg`, `swaybar`, `swaynag` and the
upstream default config at `/etc/sway/config`; it is built without the tray
(no sd-bus provider), gdk-pixbuf or man pages.

On top of cage's path, sway forks and runs each config `exec` through
`/bin/sh`, tiles toplevels, and serves i3 IPC on a Unix socket
(`$SWAYSOCK`). It sets `SIGCHLD` to `SIG_IGN` and relies on the kernel
reaping its children.

Static linking puts sway's own `expand_path` and `list_insert` in the same
module as libxkbcommon's and libinput's internal functions of those names.
`wasm-ld` links such a signature mismatch with only a warning and replaces
the library's calls with traps, so the build renames sway's two symbols.

sway starts `swaybar` and `swaynag` itself: it forks, keeps one end of a
`socketpair` open across `exec`, and passes its number in
`WAYLAND_SOCKET`. Each client maps a layer-shell surface that reserves an
edge of the output. swaybar forks the bar's `status_command` through
`/bin/sh` and reads its stdout; a swaynag button runs its action through
`/bin/sh`. Upstream swaynag fills its unused Wayland listener slots with one
unprototyped function, and a WebAssembly indirect call traps on the type
mismatch, so `patches/0001-*` gives each slot a function of its event's
prototype.

Gate: `host/test/sway-smoke.test.ts`, on the pixman renderer in Node: two
clients from the config tile side by side in `swaymsg -t get_tree`, a click
focuses each and it receives a button and a key, and `swaymsg exit` ends the
session with status 0. A config `bar` block starts swaybar, which reserves
the bottom of the workspace and runs its `status_command`. A config error
starts swaynag, which reserves the top of the workspace, and a click on its
"Exit sway" button ends the session with status 0.

The browser shell image carries sway, swaybar, swaynag, swaymsg and swaybg
as lazy files, and its `sway` and `sway-sfwbar` machines run sway on the
GLES2 renderer. Like the `cage` machine they are kgpu display machines, so a
sway started again from the machine's shell on the pixman renderer still
reaches the sink canvas, as CPU scanout. wlroots learns of a lost context
through `glGetGraphicsResetStatusKHR` and emits its renderer-lost event, on
which sway makes a new renderer (ruling J5); a context create made while the
device restarts waits for the new executor, within the kernel's bound
("Loss, status and restart"). SFWBar draws through GTK's `wl_shm` path. Its
installed binary, plain and grouped, imports no kgpu interface, so it does
not link kandelo-gl; old-stack GL leaves no import, and while SFWBar runs in
the browser no old-stack refusal line appears, so it created no old-stack GL
context in that run. SDL2 clients started from sway are sway's children in
its memory group and draw through kandelo-gl: Freeciv asks for a fixed
640x480 window, so sway floats it, and ScummVM's resizable window is tiled
and redrawn at each new tile size. A client takes sway's configure only when
its event loop runs, and a hidden one gets no frame callbacks, so it resizes
once it is shown. Sway's IPC `geometry` is the view's natural size, fixed
when it maps (sway 1.12 `desktop/xdg_shell.c`), not its committed size, so
the gate reads the picture. `apps/browser-demos/test/kandelo-sway.spec.ts`
gates the GLES2 renderer, swaybar, workspaces, tiling, swaynag's exit button
and that restart; `apps/browser-demos/test/kgpu-desktop.spec.ts` gates the
display machine (the presenter, aims through the published KMS geometry,
recovery after a GPU reset, Freeciv floating in sway and taking an aimed
click, ScummVM redrawn at a halved tile, no old-stack refusal while SFWBar
runs, and the GPU worker's retirement at a switch), and
`host/test/kgpu-desktop.test.ts` the GLES2 path on Node and SFWBar's import
list.

## Wayland compositor (`wlcompositor`, `wlterm`)

The upstream Foot, mako, GTK and Qt clients use ordinary shared-memory
pool allocation. Their former Kandelo DRM-pool rewrites have been removed.
The compositor owns fd mapping, buffer offsets and texture upload; clients
need no renderer-specific pool allocator. Node exercises the same pool
protocol through CPU compositing, while browser specs exercise GPU drawing.

On top of the DRM/KMS + evdev surfaces above sits a real Wayland stack that runs entirely in-kernel — no host-side Wayland. `programs/wlcompositor/` is a Wayland server (a desktop machine's launcher script, `wldesktop` or `omarchydesktop`, starts it in the background and waits for its socket) built against a wasm32 port of `libwayland-server`: it owns the `card0` scanout (via the same KMSDRM/`libgbm` path SDL2 uses), reads input from `/dev/input/event0` (keyboard) and `event1` (pointer) through a real `libinput` 1.28.1 port, and exports the core protocol plus `wl_shm`, `xdg_shell`, `wl_seat`, `wl_output`, `zwp_linux_dmabuf_v1`, and `wp_presentation` (clock_id `CLOCK_MONOTONIC`; `presented` feedback carries the PAGE_FLIP timestamp, refresh interval, and flip sequence — the frame-pacing signal `foot` and other upstream clients consume), plus the logical-output/scale surface GTK3, Waybar and mako query: `wl_output` at v4 (`name`/`description` — mako binds v4 unconditionally), `zxdg_output_manager_v1` (v3; the single virtual output at (0,0), logical size = the mode), `wp_fractional_scale_manager_v1` (fixed `preferred_scale` 120 = scale 1), and `wp_viewporter` (per-surface crop + scale, honored by both compositing paths — nearest-sampled in the CPU blit, a uv sub-rect on the GPU quad; gated by `host/test/wlcompositor-protocols-smoke.test.ts`). Clients connect over a Unix socket at `/tmp/wayland-0` (`/` is a read-only rootfs and `/var/run` is `EACCES` for non-root, so the well-known runtime dir is `/tmp`). A `wl_shm` pool is any mappable fd the client passes over `SCM_RIGHTS` — a memfd, a `/dev/shm` file, or a `gbm` dumb BO's prime-fd — and the compositor maps it `PROT_READ`/`MAP_SHARED` at `create_pool` (remapping on `resize`, refusing a shrink, as libwayland's `wl_shm` does), so each buffer is read at its offset in that mapping and the kernel's shared-mapping coherence (see `mmap()` in `docs/posix-status.md`) carries the client's later stores into it at the compositor's syscall boundaries (`host/test/wlcompositor-shm-memfd-smoke.test.ts`). A dumb BO's prime-fd can also arrive over `zwp_linux_dmabuf_v1` (advertised at version 3, `XRGB8888`/`ARGB8888`/`XBGR8888`/`ABGR8888` + `LINEAR` only, no feedback; a GL client's buffer from `libwayland-egl` is `XBGR8888`, because a WebGL RGBA texture stores `[R,G,B,A]` bytes, and the compositor samples it without the red/blue swizzle it applies to `XRGB8888` `[B,G,R,X]` buffers): `zwp_linux_buffer_params_v1.create[_immed]` first imports the plane with `gbm_bo_import` as the claimed fourcc and refuses a buffer no import can sample (`failed`, or `invalid_wl_buffer` for `create_immed`): a plane outside its dma-buf, or a GPU-tier buffer made in storage that fourcc does not name. `add`/`create[_immed]` wrap the plane fd in a synthetic single-ref `shm_pool` so the resulting `wl_buffer` reuses the exact `shm_buffer` import/composite/destroy path — for a GPU-tier bo the downstream `BIND_FOREIGN_TEXTURE` is zero-copy. Compositing is GPU-first: at boot the compositor probes the renderD128 GLES bridge (shader compile via sync queries — they fail cleanly on hosts without WebGL2) and, when available, imports each client bo as a texture (`wpkEglImportDmabufHandle` with the buffer's real fourcc + `wpkEglBindBoTexture`, re-bound only for buffers dirtied by a commit) — a `wl_shm` buffer whose pool is no dma-buf, or that starts partway into its pool, is uploaded from the pool mapping instead (`glTexImage2D`, then `glTexSubImage2D` per dirtying commit, its bytes as `GL_RGBA` so the shader's swizzle matches an imported bo) — and renders wallpaper + z-ordered window quads + focus border in a single cmdbuf flush per frame; its GL context claims the CRTC canvas and the vblank pump's presenter stands down. Without GL (Node smokes, `WLC_NO_GPU=1`, or a runtime failure — which also terminates EGL so the pump presenter resumes), it falls back to CPU-blitting into the scanout buffer, reading `wl_shm` buffers from the pool mapping and `linux-dmabuf` buffers through `gbm_bo_import`. A lost WebGL2 context (a browser GPU-process crash) enters the same degrade chain through the present path: `host_gl_present` returns `-ENODEV` once the binding's renderer was lost (`host/src/webgl/renderer-loss.ts`; sticky across a later restoration of the same context object), `GLIO_PRESENT` propagates the errno, the guest's `eglSwapBuffers` fails with `EGL_CONTEXT_LOST`, and the compositor's repaint falls through to the CPU path and terminates EGL. An `ENODEV` reply on submit, query or make-current lets libEGL record the context reset; its failure-only checked scope receipt propagates known physical renderer loss to the share group while keeping logical A3 resets local. `glGetGraphicsResetStatus` (`GL_EXT_robustness`/`GL_KHR_robustness`) answers from the recorded state without another host request. Either way it keeps committing PAGE_FLIPs as the frame clock. Keymaps are compiled with a wasm32 `libxkbcommon` port and handed to clients as an mmap'd fd over `wl_keyboard.keymap`.

Kandelo-authored clients build on `libkwl` (`examples/libs/libkwl/`), a small toolkit over `libwayland-client` that wraps registry bind, an `xdg` CSD toplevel, double-buffered `wl_shm` back buffers, xkb keysym/UTF-8 translation, and a `kwl_dispatch` event loop; it exposes `kwl_display_fd()` so an app can `poll` the Wayland connection alongside its own fds. Drawing goes through `libwpkdraw` (`examples/libs/wpkdraw/`), a CPU rasterizer (alpha-blended clear/pixel/rect + an `stb_truetype` font engine over a bundled Inconsolata) that renders into a caller-owned ARGB buffer. `programs/wlterm/` is the first real client: a terminal that `forkpty()`s `sh` (bash, which every Kandelo image binds to `/bin/sh`), runs an in-tree VT100 core (`vt100.c`), and multiplexes the Wayland display fd and the PTY master fd in one `poll` loop — Wayland key events become PTY writes, PTY output feeds the VT100 grid and is rendered back into the libkwl window. Because `wlterm` forks, its wasm is mandatorily processed by `wasm-fork-instrument` (see [fork-instrumentation.md](fork-instrumentation.md)).

Libkwl uses libwayland's connection selection whenever `WAYLAND_DISPLAY`,
`WAYLAND_SOCKET` or `XDG_RUNTIME_DIR` is present. This lets a compositor
select a relative or absolute socket name or pass an inherited descriptor.
An explicit endpoint failure is returned to the caller; it does not connect
to another compositor. With all three variables absent, the original
in-tree desktop connection at `/tmp/wayland-0` retains its startup retry.


The terminal core honors VT100 scrolling margins (`CSI top;bottom r`),
including line feeds, delayed wraps, index, next line, and reverse index.
Only the selected region moves; fixed rows such as an editor's status line
remain intact. Valid margin changes home the cursor, invalid bounds are
ignored, and resizing restores full-screen margins. This is terminal behavior,
independent of the child program or package. The existing limited terminal
subset (including no alternate screen or VT100 line-drawing set) is unchanged.

The stack is dual-host: the Node smoke gates (`host/test/{wpkdraw,wlcompositor,wldesktop,wldesktop-liveness}-smoke.test.ts`) drive compositor+client harnesses (two-process for the single-client gates, compositor + wlclock + wlpaint for the desktop gates; `libkwl` and `wlterm` are gated under cage), and the browser demo (the `wayland` machine in the shell image, declared in `packages/registry/shell/source-rootfs-shell-demo.json`, listed in `apps/browser-demos/pages/kandelo/gallery-roster.json`, and gated by `apps/browser-demos/test/kandelo-wayland.spec.ts`) boots the compositor plus three clients — `wlclock` (animated clock), `wlpaint` (pointer painting), and `wlterm` — against `card0` mirrored to an `OffscreenCanvas`, with DOM keyboard input injected as evdev events and the pane's pointer bridge feeding `event1`. This is the same KMS-to-canvas + `BrowserInputSource` path the `modeset` and `sdl2` demos use. The pane opts into the vblank pump's WebGL2 scanout presenter (`mode: "webgl2-scanout"`: scanout-to-texture upload with shader-side XRGB→RGB swizzle, change-driven presents gated on the kernel commit count plus a ~15 Hz content-probe backstop, and GPU scaling at the pane's device-pixel resolution); in the browser the compositor's own GLES context then claims the canvas for GPU compositing (`markKmsCanvasGlOwned` — the presenter stands down, stats slot 7 flips to 3/`webgl2-gl`), while headless/Node runs stay on the CPU-composite + presenter pipeline. A legacy `mode: "2d"` putImageData blit remains available. See [browser-support.md](browser-support.md#wayland-desktop-demo).

### Tiling window manager (`WLC_LAYOUT`, workspaces, `kwlctl`, keybinds)

The same `wlcompositor` binary is also a Hyprland-class tiling WM (PR14); the floating desktop above is simply its default layout, so `/?demo=wayland` is unchanged. `WLC_LAYOUT=dwindle` selects the tiler.

- **Layout engine.** `compute_tiling(area, n)` is a pure function: it partitions the output among `n` windows by recursively splitting the remaining region along its longer side (Hyprland's dwindle default — near half to window *i*, remainder carried forward), insetting an outer gap from the screen edge and an inner gap between windows. `retile()` runs it over the mapped windows on the active workspace (in map order = z-order) and pushes each dictated size through the `xdg_toplevel.configure` path; `FLOATING` mode keeps the app_id placement rules and makes `retile()` a no-op. Because the tiler is pure, the Node gate predicts the exact partition and compares it against the emitted `TILE` markers. A surface enters that list only once it carries the `xdg_toplevel` role: a client's cursor surface (`wl_pointer.set_cursor` is accepted and ignored, since the host pointer already draws the sprite) commits a buffer under no role, and would otherwise map, take the keyboard, and claim a tile of its own. Waybar's cursor theme is the case that reaches it.
- **Workspaces.** Nine 1-based workspaces on the single output. Each surface carries a workspace id (assigned at first map); `surface_visible()` (mapped AND on the active workspace) gates compositing, input hit-testing, and tiling. `switch_workspace()` restores focus to the target's top window (z-order doubles as per-workspace focus memory); `move_focus_to_workspace()` sends the focused window away and re-tiles the remainder.
- **`kwlctl` IPC.** A control + event socket at `/tmp/kwlctl-0` (the hyprctl analog), polled in the compositor's `wl_event_loop` alongside the wayland + libinput fds. Verbs: `clients` / `workspaces` / `activeworkspace` / `activewindow` / `monitors` / `workspacerules` / `theme` (JSON queries, each also accepted behind hyprctl's `j/` prefix), `dispatch <workspace N|focusworkspaceoncurrentmonitor N|movetoworkspace N|close|exec <path…>|theme <name|next|prev>|sendshortcut MODS, KEY|kandelo:sendshortcutiftag TAG, MODS, KEY, MODS, KEY>`, and `--listen` (a newline-delimited `event>>data` stream in Hyprland's socket2 format). `dispatch exec` uses the non-forking `posix_spawnp` (`SYS_SPAWN`) — a `fork()` from inside an event-loop callback would wedge the server — and accepted control fds are `CLOEXEC` so they don't leak into spawned children. The CLI client is `programs/wlcompositor/kwlctl.c` (`KWLCTL_SOCKET` overrides the path).
- **Hyprland IPC compatibility.** The same command table and event bus are also served on Hyprland's own socket pair, where an unmodified Waybar looks for them: `/tmp/hypr/wlcompositor/.socket.sock` (request/reply) and `.socket2.sock` (the event stream, which needs no handshake — a client that connects is a listener). `main()` exports `HYPRLAND_INSTANCE_SIGNATURE=wlcompositor` and defaults `XDG_RUNTIME_DIR=/tmp`, so anything the compositor execs finds the directory. The query replies carry the `hyprctl -j` field set Waybar's `hyprland/*` modules read — window `class`/`title`/`workspace`/`floating`/`mapped`, workspace `id`/`name`/`monitor`/`windows`, and a single `virtual-0` monitor — and the events it subscribes to: `workspace`/`workspacev2`, `createworkspace`/`destroyworkspace` (+`v2`), `focusedmon`(`v2`), `activewindow`/`activewindowv2`, `openwindow`/`closewindow`, `movewindow`(`v2`), `windowtitle`(`v2`), in Hyprland's order: a new window's workspace is created, the window opens, then it takes focus. Window titles exist only for this: `xdg_toplevel.set_title` is stored on the surface and relayed, never drawn (clients keep their own CSD titlebars).
- **Keybinds.** A config-driven bind table parsed from `WLC_CONFIG` / `/etc/kandelo/wlcompositor.conf` (a hyprland.conf-shaped subset: `bind = MODS, KEY, DISPATCHER[, ARGS]`); absent config installs generic SUPER-based defaults, not demo-specific ones. Keys are intercepted in the compositor's keyboard path before the focused client: a bind matches on the pressed key's shift-independent base keysym plus an exact modifier mask. Modifiers: `SUPER` (Mod4), `SHIFT`, `CTRL`, `ALT` (Mod1) — the self-contained xkb keymap carries `Super_L`, both Shifts, `Control_L`, `Alt_L`, the four arrow keys, `F1`–`F12`, and the nav cluster (Home/End/PgUp/PgDn/Insert/Delete). `CTRL` exists because a browser reserves the Cmd/Win (`SUPER`) key, so the in-browser demo mirrors every `SUPER` bind onto `CTRL`. Dispatchers: `exec`, `workspace`, `movetoworkspace`, `killactive`, `cyclenext`/`cycleprev` (focus cycling without z-order reordering, so a tiled layout keeps its geometry). The `exec` dispatcher is how new panes are opened Hyprland-style — a per-app launch bind rather than a launcher UI: the `/?demo=hyprland` config binds `Return`→`wlterm`, `K`→`wlclock`, `P`→`wlpaint` (each on both `SUPER` and `CTRL`), and on the keypress the compositor runs `kwlctl_exec` → `posix_spawnp` of the `/usr/local/bin` binary, which connects as a new tiled client. Because bound combos are grabbed before the focused client, a `CTRL`-letter launch bind shadows the terminal's like-named control key in-browser; the clock is deliberately on `K` (not `C`) so `Ctrl+C` SIGINT still reaches `wlterm`. A real Hyprland session drives these on `SUPER` and avoids the clash entirely. `killactive` sends `xdg_toplevel.close` to the focused window; the client is responsible for tearing its surface down (the compositor retiles once the surface is destroyed). `wlterm` closes its window immediately and sends `SIGHUP` to hang its shell up. The platform also wakes blocked PTY reads and readiness waits when the final endpoint closes, so peer hangup is observable without waiting for a retry timer. The `ARGS` field is the rest of the line, commas included, as in Hyprland.
- **`sendshortcut` and window tags.** `sendshortcut, MODS, KEY` (Hyprland's dispatcher) delivers a chord to the focused surface as `wl_keyboard` events: a `modifiers` event carrying exactly the chord's modifiers, the key's press and release, then a `modifiers` event restoring the real state. The chord's modifiers replace the held ones rather than merging with them, so `SUPER+V` bound to `sendshortcut, CTRL SHIFT, V` reaches the client as Ctrl+Shift+V while SUPER is still physically down (the problem Omarchy's `clipboard.lua` works around). Hyprland's optional third argument, a target window, is not supported and must be empty. `windowrule = tag +NAME, class:REGEX` tags every window whose `app_id` the POSIX extended regex matches in full; `kwlctl clients`/`activewindow` report the tags. `kandelo:sendshortcutiftag, TAG, MODS, KEY, MODS, KEY` sends the first chord when the focused window carries `TAG` and the second otherwise. It has no Hyprland equivalent: Omarchy chooses the chord in a Lua function (`universal_clipboard_shortcut`), and `wlcompositor` has no Lua, so this dispatcher is a Kandelo stand-in for that one function, and its `kandelo:` prefix (the namespace style of Hyprland plugin dispatchers) says so in the config. Rules support only `tag +NAME` and only the `class:` matcher; anything else is refused with a message on stderr.
- **Clipboard (the selection).** `wl_data_device_manager` v3 and `zwlr_data_control_manager_v1` v2 share one selection per seat. A client sets it with `wl_data_device.set_selection` (a serial older than the current selection's is dropped, as wlroots does) or, with no window and no serial, through data-control (a clipboard tool or agent). Setting it sends `cancelled` to the source it replaces. The compositor offers the selection — a fresh `wl_data_offer`, one `offer` event per MIME type, then `selection` — to a client just before that client receives keyboard focus, again when the selection changes while it is focused, and when it creates its data device while focused; data-control devices receive every change regardless of focus. A paste is `wl_data_offer.receive(mime, fd)`: the compositor forwards the fd to the source client as `send(mime, fd)` and closes its own copy, so the two clients exchange the bytes over the pipe directly (the pipe's write end crosses the Wayland socket twice by `SCM_RIGHTS`) and the compositor never reads them. An offer whose source is no longer the selection gets its fd closed at once, so the reader sees EOF. Drag-and-drop (`start_drag` is a no-op; an offer's `accept`/`finish`/`set_actions` are accepted for v3 clients) and the primary selection (neither `zwp_primary_selection` nor data-control's `set_primary_selection`) are not implemented. Gated by `host/test/wlcompositor-clipboard-smoke.test.ts` with the `programs/wlcompositor/wlclip-test.c` client.
- **Server-side decoration.** The compositor advertises `zxdg_decoration_manager_v1` and negotiates the mode by layout: `dwindle` → `SERVER_SIDE` (a tiled window has no titlebar), `floating` → `CLIENT_SIDE` (the client keeps its CSD titlebar). A libkwl client honors the negotiated mode (`decoration_configure`): under SSD it sets its titlebar height to 0 and treats all pointer events as content, so the tiled desktop looks like Hyprland.
- **Client-side resize.** The compositor composites each surface at its **native** buffer size (`blit_surface` does not scale to the tile; the one exception is an explicit `wp_viewport` destination, which scales that surface's committed source rect), so tiling requires the *client* to resize into the size the compositor dictates. `retile()` sends `xdg_toplevel.configure(w,h)`; libkwl records it and, on the `xdg_surface.configure` ack barrier, rebuilds both `wl_shm` buffers at the new size and pushes a `KWL_RESIZE` event (new content w/h). Clients react: `wlclock` recomputes its dial geometry, `wlterm` reflows its VT100 grid (`vt100_resize` + `TIOCSWINSZ` + `SIGWINCH`), `wlpaint` reallocates its canvas (preserving the painting) so the toolbar + drawing area fill the whole tile rather than a fixed 640×420 corner. The initial `get_toplevel` `configure(0,0)` ("you decide") is ignored, so a floating client (`/?demo=wayland`) never resizes and is byte-identical to before.

These are entirely in-kernel (client↔compositor over the wayland + `/tmp/kwlctl-0` sockets) — no host-runtime change — and gated by `host/test/wlcompositor-{tiling,resize,kwlctl,keybind,decoration,clipboard}-smoke.test.ts`. The browser's Hyprland machine (the shell image's `hyprland` profile, whose `/usr/bin/hyprdesktop` launcher sets `WLC_LAYOUT=dwindle` and `WLC_CONFIG=/usr/share/kandelo/hyprland/wlcompositor.conf`; gated by `apps/browser-demos/test/kandelo-hyprland.spec.ts`) boots the same compositor plus a `wlclock` and two `wlterm` terminals, which tile into gapped borderless frames and resize into their tiles — the first end-to-end Hyprland-class desktop. `wlpaint` is in the image but not started, so the `Ctrl+P` launch bind summons it on demand. See [browser-support.md](browser-support.md#hyprland-tiling-demo).

### Desktop shell (`zwlr_layer_shell_v1`, `kbar`, `klauncher`, themes)

A tiling WM is not yet a desktop: a desktop also has a bar, a launcher, and a
theme. Those are ordinary Wayland clients, but they need a protocol that lets a
surface anchor to an output edge and reserve space from the windows — which is
what `zwlr_layer_shell_v1` is, and what Quickshell, Waybar, mako and every
other shell component speak. The compositor implements it (protocol XML
from the `wlr-protocols` package,
`share/wlr-protocols/unstable/wlr-layer-shell-unstable-v1.xml`), and the
in-tree clients below consume it. This is the **O1** milestone of
[docs/plans/2026-07-14-build-hyprland-class-compositor-plan.md](plans/2026-07-14-build-hyprland-class-compositor-plan.md).
The Omarchy machine runs Quickshell in every one of these slots instead
(see [browser-support.md](browser-support.md#omarchy-desktop-demo)); the
in-tree clients stay as the dependency-free shell the layer-shell and theme
smokes gate on.

Three more protocols carry what a Quickshell shell needs from its
compositor beyond layer-shell, each served the way Hyprland serves it:

- **`hyprland_global_shortcuts_v1`** — a client registers a shortcut by
  `app_id` and `id`, and a `bind = MODS, KEY, global, app_id:id` config
  line makes the compositor send `pressed` on the key's press and
  `released` on its release (to the shortcut the press went to, whatever
  the modifiers are by then). The key never reaches the focused client. A
  bind naming a shortcut nobody registered prints `SHORTCUT_UNBOUND`.
- **`ext_idle_notifier_v1`** (v2) — one timer per notification, restarted
  by every keyboard or pointer event; `idled` after the timeout, `resumed`
  on the next input. No idle inhibitor exists here, so both request kinds
  behave the same.
- **`ext_session_lock_v1`** — `lock` blanks the output: every frame is
  opaque black under the lock surface alone, the keyboard and pointer reach
  nothing else, and keybinds stay off. `locked` is sent from the flip
  handler, once a blanked frame is on screen. The lock surface is
  configured to the whole logical output and must commit exactly that size
  after acking (protocol errors otherwise). `unlock_and_destroy` restores
  focus; a lock client that dies leaves the session locked
  (`SESSION_LOCK_CLIENT_GONE`) until another client takes it over, and a
  second lock request while one is held gets `finished`.

- **Layer shell.** A `wl_surface` given the layer role carries a layer
  (background/bottom/top/overlay), an anchor mask, margins, an exclusive zone
  and a keyboard-interactivity mode; the surface joins `g.layers` at role
  creation, because the protocol's initial commit carries no buffer and exists
  only to fetch the configure that tells the client its size.
  `layers_arrange()` walks the layers background→overlay, anchors each surface
  inside the area left by the ones before it, and sends
  `zwlr_layer_surface_v1.configure` when the box changes. What remains after
  every **mapped** surface's exclusive zone is `g.usable`, the work area
  `retile()` partitions — so a bar shrinks the tiling area rather than covering
  a window. A surface with a role but no buffer reserves nothing, so a client
  that dies mid-handshake cannot strand a strip of the desktop. Compositing and
  hit-testing put background/bottom under the windows and top/overlay over
  them, on both the GPU and CPU paths; a layer surface shows on every workspace.
  `EXCLUSIVE` keyboard interactivity takes the keyboard for as long as the
  surface lives, and focus falls back to the topmost window when it goes away.
- **`kbar`** (`programs/kbar.c`) — the Tier-1 status bar: a
  30 px top-anchored layer surface with a matching exclusive zone, rendering
  workspace pills, the focused window's app id, the kernel's monotonic uptime,
  and a clock. Its state comes
  from `kwlctl`. It subscribes to `--listen` and waits for the server's
  acknowledgment before querying `workspaces`, `activewindow`, and `theme`.
  Changes during those queries or the first frame commit remain queued on
  the event stream, so startup cannot lose a theme switch. The stream is
  polled alongside the Wayland fd, which is
  the same feed Quickshell's Hyprland module takes from the Hyprland IPC pair
  (see the Hyprland IPC compatibility bullet above).
- **`knotify`** (`programs/knotify.c`) — the notification toast, the
  notify-send slot: one toast per process, a corner-anchored overlay surface
  (margins via `zwlr_layer_surface_v1.set_margin`) that shows
  `knotify <title> <body…>` for a moment and exits — the surface teardown is
  the dismissal. The compositor's `notify = <path>` config key spawns it on
  every theme switch. The omarchy browser demo points that key at
  `notify-send` (`programs/notify-send.c`) — a gdbus client that
  calls `org.freedesktop.Notifications.Notify` over the `dbus-daemon`
  session bus, where the Quickshell shell's notification server owns the
  name and renders the card as its own layer-shell surface.
- **`klauncher`** (`programs/klauncher.c`) — the Tier-1 launcher: a
  centred overlay-layer surface with exclusive keyboard interactivity, filtering
  a registry of `KLAUNCHER_APPS_DIR/*.conf` entries (`name` + `exec`) as
  you type. Enter hands the command to the compositor over `kwlctl dispatch
  exec` and dismisses; the launcher itself never forks. `klauncher --menu`
  opens a menu instead: a root level (Apps, Theme) that descends
  into the app list or the installed-theme list (read from `kwlctl theme`,
  switched with `dispatch theme`); ESC in a submenu returns to the root.
  The Omarchy machine's launcher is the Quickshell shell's, reading
  `.desktop` entries.
- **Themes.** A theme is a directory holding one `theme.conf` under
  `/usr/share/kandelo/themes` (`WLC_THEME_DIR` / `KANDELO_THEME_DIR` override
  the root) — the same file-based design Omarchy uses. The compositor reads the
  border colour, gaps and wallpaper; the shell clients read the bar,
  foreground, muted and accent colours; unknown keys are skipped, so one file
  serves both sides. A theme's wallpaper is either the two gradient colours or
  a `wallpaper = <file>` image in the KWLP raw-pixel format (`"KWLP"`, u32le
  width/height, XRGB pixels) that the compositor bilinear-scales to the
  output — raw pixels because nothing in the compositor decodes PNG/JPEG;
  whoever builds the theme renders the image. The themes in the shell image
  ship gradients only for now (see
  [browser-support.md](browser-support.md#omarchy-desktop-demo)). `theme = <name>` in the
  compositor config selects the
  startup theme, and `kwlctl dispatch theme <name|next|prev>` (or a `theme`
  bind) switches live: gaps re-tile, the wallpaper is re-rendered and
  re-uploaded to its GL texture, and `theme>>name` on the event stream tells
  every shell client to reload its own palette. `kwlctl theme` reports the live
  name plus the installed set, so a client that starts later still matches.

Gated by `host/test/wlcompositor-{layer-shell,theme}-smoke.test.ts` and, in the
browser, by `apps/browser-demos/test/kandelo-omarchy.spec.ts` (the Omarchy
machine).
See [browser-support.md](browser-support.md#omarchy-desktop-demo).

### Stock upstream clients (`foot` + the font stack)

Every client above is Kandelo-authored on `libkwl`. `foot` 1.17.2
(`packages/registry/foot/`) is the first upstream Wayland
client: stock `wl_display_connect()` (via `XDG_RUNTIME_DIR`), stock
xdg-shell/SSD negotiation, and a real font pipeline. Its ordinary memfd
`wl_shm` pools are mapped by wlcompositor; the earlier DRM-pool patch and
its GBM link are removed. The remaining declared patch,
`0002-serial-font-loading.patch`, serializes font loading (the recorded
concurrent `FcFontMatch` pattern-double corruption remains separate
platform work).
foot forks its shell (`slave.c`), so its wasm is mandatorily
fork-instrumented; it runs with `--term=vt100` because no foot terminfo is
staged in any VFS image.

What it took, on each side of the protocol:

- **Compositor surface for stock clients.** `wl_subcompositor` (subsurfaces
  composited glued to their parent — foot's URL/search overlays),
  `wl_data_device_manager` v3 (foot binds it unconditionally; it carries
  the clipboard between windows, see the tiling section's clipboard
  paragraph), `wl_seat` at v5 (`repeat_info` + pointer `frame` events),
  `wl_surface.enter` at map, and `wl_output` `scale`+`done` with a physical
  size of 0×0 — sending pixels as millimetres made foot derive a 25.4 DPI and
  garble its font reload. `wp_presentation` (above) is its frame clock.
- **The font stack.** Four library packages feed it: `freetype` 2.13.3
  (rasterizer), `fontconfig` 2.15.0 (font discovery — reads the config
  `FONTCONFIG_FILE` names and scans the font dirs it lists), `fcft` 3.1.9 (the
  glyph-cache layer foot draws with) and `tllist` 1.1.0, over `pixman` 0.42.2
  and `utf8proc` 2.9.0. Gates: `host/test/fontstack-smoke.test.ts` and the
  per-package `host/test/{pixman,utf8proc}-smoke.test.ts`.
- **Kernel: signals interrupt host-converted epoll waits.** foot's SIGCHLD
  reaper parks in `epoll_pwait` with the signal unblocked only inside the
  wait. The host runs epoll_pwait itself as poll retries
  (`handleEpollPwait` in `host/src/kernel-worker.ts`), so it swaps the
  thread's signal mask through the kernel exports
  `kernel_swap_poll_sigmask` / `kernel_restore_poll_sigmask` for the whole
  wait, and the wait ends with EINTR once a signal the mask allows is
  deliverable. A kernel without those exports is refused, not run with the
  mask silently ignored.

Gated end-to-end by `host/test/foot-smoke.test.ts` (foot as the session
client of cage: connect, fontconfig+fcft startup, a mapped toplevel through
the gbm pool path, keys typed into its forked `dash`, clean exit). In the
browser, foot is a launcher entry of the Omarchy machine — a lazy binary at
`/usr/bin/foot`, with the desktop's `fonts.conf` and Inconsolata under
`/usr/share/kandelo/fonts` — gated by
`apps/browser-demos/test/kandelo-omarchy.spec.ts`.

### Full libffi (generated dispatch + static closure trampolines)

The glib/gobject tier needs real `ffi_call` (doubles, i64, by-value structs)
and `ffi_closure` — which on native targets JIT-writes trampolines. wasm32
cannot generate code at runtime, so `packages/registry/libffi/` is a
from-scratch port built on two facts of clang's wasm32 C ABI lowering: a
struct whose only member (recursively) is one scalar travels as that scalar,
and every other by-value struct is a pointer at the wasm level (`byval`
argument copies, hidden leading `sret` return pointer) — so every signature
collapses to word classes {i32, i64, f32, f64}. `gen-dispatch.sh` enumerates
signature families into two generated TUs: a `switch` of `call_indirect`
shapes for `ffi_call` (every arity ≤ 8 with at most two non-i32 args, plus
all-i32 up to the Wayland ceiling of 22, times five return classes) and a
static trampoline pool for closures (N real C functions per signature class,
baked into the function table; `ffi_prep_closure_loc` binds a free slot and
pool exhaustion aborts naming the class). A signature outside the generated
families aborts printing its key — coverage is a one-line bound change in the
generator. `ffi_cif` deliberately gained no fields across the rewrite:
libwayland embeds it by value, so its cached archive stays ABI-compatible.
Gated by `host/test/libffi-full-unit.test.ts` (native + wasm-under-kernel
matrix over arities × types × call/closure via `programs/libffi_full_test.c`)
and `host/test/libffi-shim-unit.test.ts` (the PR1 Wayland arity gate, kept
green through the rewrite).

## Kernel GPU execution (kgpu)

kgpu is the foundation of the Rust GPU driver
([design](plans/2026-11-27-rust-gpu-driver-design.md)). A guest program
in a memory group creates a kernel GPU context and submits a low-level
command stream. The kernel pins the memory the submission names and queues
it. A kernel-owned GPU worker then runs it through a Rust executor on
WebGL 2, and the kernel retires it when the GPU has finished it. Programs
draw through the userspace EGL 1.5 and GLES 2.0 driver, `crates/kandelo-gl`
(see [the userspace driver](#userspace-driver-slice-2)).

Since Rust GPU slice 6 four shipped programs use kgpu: `modeset`, the
SDL2 playground (`sdl2-demo`), the Freeciv client and ScummVM (the
static build then; the plugin build since slice 7 Task 9).
Each links the driver through the `kandelo-gl` package (Known gaps, "Not
in the sysroot") and runs as a grouped program on a kgpu display machine,
whose GPU worker presents the KMS display. A shell image profile asks for
such a machine with the `kgpu-display` runtime feature. The app grants it
only when the deployment serves the GPU executor and enables a memory
group, and the KMS pane then shows the GPU worker's frames and the
device's state (see "Display machines in the session and app" and "The
device's state reaches the user" under
[The presenter and the display sink](#the-presenter-and-the-display-sink)).
Every other machine, and every other GL program, still uses the existing
graphics devices described under
[Linux-compatible graphics devices](#linux-compatible-graphics-devices).
Which kind a machine is, is chosen when it is built.

### Who owns what

| Component | Owns |
|---|---|
| Kernel device (`crates/runtime-core/src/dri/kgpu`) | Contexts, submission sequence numbers, translation and pinning, the submission outbox, completions, waits, context loss and device reset |
| Memory-group storage (`crates/runtime-core/src/memory_group`) | Which backing frames a guest range names, device pins, and refusing to reuse a pinned frame |
| Kernel Wasm boundary (`crates/kernel/src/wasm_api.rs`) | The `kernel_kgpu_*` and `kernel_device_pinned_frames` exports and the `host_kgpu_kick` import |
| Formats (`crates/shared/src/kgpu.rs`, `crates/kgpu-stream`) | Argument structs, submission and completion records (`KGPU_PROTOCOL_VERSION = 2`), and the command stream (`KGPU_STREAM_VERSION = 23`) |
| Executor (`crates/gpu-executor`, `kandelo_gpu_executor32.wasm`) | Decoding and validating every record and stream, each context's surface, texture and buffer tables, per-context isolation, backend calls, one completion per record, and when a submit retires (one fence per batch) |
| GPU worker shell (`host/src/kgpu/gpu-worker.ts`) | Transport only: rings, doorbells, the single copy of stream bytes into executor memory, the single copy of upload bytes out of the extents a record names, and posting each readback on the session port; it never writes guest memory |
| `KgpuHost` (`host/src/kgpu/kgpu-host.ts`, in the kernel worker) | The GPU worker's lifecycle, moving records between the kernel and the rings, and writing each readback at the extents of the record it forwarded before delivering the completion that covers it |
| WebGL 2 backend (`host/src/kgpu/webgl2-backend.ts`) | GL objects for each surface and texture, and each context's bound surface, viewport, clear values, scissor, write masks and dither; it decides nothing a guest can observe |
| Userspace driver (`crates/kandelo-gl`, `local-binaries/libkandelo_gl.a`) | In the guest process: the EGL and GLES2 entry points, EGL and GL state, validation and errors, each context's command buffer, and its kgpu calls |

The host moves records; Rust decides what they mean. The kernel validates a
stream's header, and the executor validates the rest, because the stream is
guest-written and only bytes copied into the executor's private memory are
safe from a group member rewriting them.

The C view of the stream, `<kandelo/kgpu_stream.h>`, is generated by
`cargo xtask dump-abi` (and checked by `dump-abi --check`) into
`crates/kgpu-stream/include`, not into the musl overlay. It is the
driver-to-executor wire format, not a guest interface, and anything in the
overlay is part of the sysroot's input hash, so a stream version bump there
would re-key every package built against the sysroot. Its C producers,
`programs/kgpu-clear.c` and the host kgpu fixtures, add that directory
with `-I`. `<kandelo/kgpu.h>`, the `kandelo.kgpu.v1` interface, stays in
the sysroot.

### The `kandelo.kgpu.v1` extension

Programs reach kgpu through the required import
`kandelo.kgpu.v1.__kandelo_kgpu_v1(arg, size, op) -> i32`, not through
ioctls, so the frozen ABI-56 base program surface is unchanged. The four
ops are create context, destroy context, submit and wait. The process
worker serves the import with kernel-host request 604
(`HOST_ADAPTER_VERSION` 49). It returns a non-negative result or a
negative errno and never sets `errno`. A task outside a memory group gets
`-95` (`EOPNOTSUPP`) from every op. A machine without a renderer answers
context creation with `-19` (`ENODEV`). The op table, staging bounds,
blocking and the host adapter contract are in
[program extensions](program-extensions.md#gpu-command-submission-version-1).
`programs/kgpu-clear.c` is the smallest complete client.

### Extents and pins

A submission names guest virtual ranges: its command stream and up to
`KGPU_MAX_BUFFERS` buffers, each read or write. In one synchronous kernel
entry, `MemoryGroups::device_translate_and_pin` translates them into
physical extents and pins those frames. Each extent is an offset into the
group's shared backing plus a length, and 64 KiB pages may be
discontiguous. A pinned frame stays allocated even if the guest unmaps or
frees the memory, so the executor never reads or writes a frame that has
been given to someone else. Pins are released when the executor retires
the submission. When the executor reports the context lost, the kernel
unpins that context's in-flight work, since the executor promises never to
touch it again. A device reset also unpins. `devicePinnedFrames` in the
memory-group usage report counts the frames still pinned
([shared memory groups](shared-memory-groups.md)).

A process that exits with work in flight is published as exited only after
that work is retired or the device is reset. The process's contexts are
destroyed at the device's next kernel entry.

### Rings and doorbells

The kernel queues encoded records in a 256 KiB outbox. When the outbox goes
from empty to non-empty, the kernel calls `host_kgpu_kick`. `KgpuHost`
answers from a later kernel entry: it calls `kernel_kgpu_drain` and forwards
the bytes through a 64 KiB shared byte ring
(`host/src/device-worker/ring.ts`). It feeds 32-byte completion records back
through a second ring to `kernel_kgpu_complete`. Payload-free
`MessagePort` messages are the doorbells in both directions.

Neither worker blocks on the other, and the GPU worker never calls
`Atomics.wait`. A full ring leaves the bytes in the kernel outbox. A submit
that finds the outbox full commits nothing and answers `EAGAIN` to the
host, which re-executes the request once a drain frees room. Only the
calling guest thread waits.

### The GPU worker

`KgpuHost` starts one disposable GPU worker per machine, on the first kick.
It gives the worker the group's shared backing, the two rings, a doorbell
port and the executor module. The worker reassembles whole records and
copies each submit's stream bytes from the backing into executor memory,
once, before the executor reads them. It then calls `ge_handle`. A control
record, or a submit that faults, is answered at once. A submit that ran
is answered later, when the GPU has completed it (see
[retirement](#retirement-on-gpu-completion)). The executor's memory is
private, with a
16 MiB ceiling that `host/src/runtime-memory-profile.ts` budgets as
`GPU_EXECUTOR_RESERVATION_BYTES`.

The executor checks every record and stream completely before running any
command. A violation faults only the submitting context: it answers
`ContextLost`, and no other context's state is consulted or changed. The
executor drives a `Backend`. It uses the WebGL 2 backend through
`kgpu_backend` imports, one import per backend call (a
[measured choice](measurements/2026-11-27-kgpu-crossing.md)). Native
`cargo test` uses a recording backend, and a host without a renderer uses
a null backend, which refuses context creation with `-19` (`ENODEV`).

**Regression replays (test-only, Rust GPU slice 7 J8).** A spec can have
the first GPU worker capture everything its executor consumes, from the
worker's start: each record with its stream and the completions it
answered at once, each flush, poll and vblank, and the guest bytes each one
read (`GpuWorkerInit.capture`, set only through a development build's spec
hook). The executor decides every captured byte and the shell only copies
them (`ge_capture`, the `capture_write` and `capture_copy` imports;
`host/src/kgpu/replay-capture.ts`). A packed replay
(`tests/graphics/replays/`, format in `crates/gpu-executor/src/replay.rs`)
runs through a fresh executor in a GPU worker with no kernel
(`GPU_REPLAY_INIT`, `ge_replay_feed`): every record must answer as it did
when recorded and every recorded frame must be drawn, and the presenter's
last frame is compared with an image reviewed for that engine. A replay
recorded at another stream, protocol or shell interface version is refused
before it runs. The shell interface is 14 from this change.

### Retirement on GPU completion

A submission retires when the GPU has finished it, so a kernel wait, and
`glFinish` with it, means completion (GLES 2.0.25 §5.1; slice 5 ruling
F13). Retiring at issue let dEQP's performance calibration queue backlogs
large enough that Chromium 153 lost its WebGL context.

- **One fence per batch.** At the end of each pump the GPU worker calls
  `ge_flush`. The submits run since the last flush form one batch, covered
  by one WebGL `fenceSync`. The backend flushes after each fence, since
  GL need never signal an unflushed fence and Firefox 155 does not.
- **Polling.** `ge_poll` answers one `Retired` per context per signaled
  batch, with the batch's highest seqno for that context, oldest batch
  first. WebGL updates a sync's status only between tasks (WebGL 2.0
  §5.15), so the worker polls after each pump and then on a
  `setTimeout(…, 1)` chain while `ge_pending` is nonzero. Every poll runs
  inside the same guard as a pump, so a renderer loss raised inside a fence
  query is reported only once the executor has returned.
- **Readbacks retire at once.** A batch whose last command was a
  synchronous readback (`ReadPixels`, or a `BufferRead` that read) gets no
  fence, and it and every earlier batch retire at the flush with no task
  hop. That is not because the read proves the GPU finished: WebGL's
  `getBufferSubData` waits only for writes to its own buffer. It is safe
  because nothing an early retirement releases is still read (uploads and
  streams were copied out of guest memory when issued, and the read's own
  bytes have arrived), and every other consumer of GPU results is ordered
  on the one renderer context. An early `Retired` shows only in timing.
- **Faults and destroys.** A context that faults loses its unanswered
  retirements: its `ContextLost` covers them. A destroyed context keeps
  them, since the kernel unpins its work only on them. A fence the
  renderer reports lost, or one it cannot make, faults every live context,
  and every destroyed one with work pending, with `EIO`.
- **Cost.** The fence latency each engine adds to `glFinish` is measured in
  [kgpu fence latency](measurements/2026-11-30-kgpu-fence-latency.md).

A new context has no surface. Its streams create surfaces by a nonzero
name the driver chooses (`kandelo-gl` creates one for each EGL pbuffer,
the first time it is made current), unique within the context, sized 1 to
`MAX_SURFACE_DIM` (4096) each way and at most 64 at once
(`MAX_SURFACES_PER_CONTEXT`). `SurfaceBind` picks the surface that clears
and reads target, and binding 0 leaves none. The executor checks each
surface command against the context's table as the stream's earlier
commands leave it, so a duplicate or unknown name, a size out of range, a
full table, or a clear or read with no surface bound faults the context
before any of its commands run. Destroying the bound surface leaves none
bound, and destroying a context releases all of its surfaces. A surface
has a depth and stencil size, 0/0, 24/0 or 24/8 (the driver's three EGL
configs); any other is `EINVAL`. Viewport, clear color and the clear-time
state are per context, not per surface, as in GL. `SetState` sets that
state: one 40-byte record whose presence bits name the fields it changes
among the scissor box and test, dither, the color, depth and stencil
write masks, and the clear depth and stencil (`kgpu_stream::StateBlock`).
Every absent field's bytes must be zero, a negative scissor size or a
clear depth outside [0, 1] is `EINVAL`, and a new context starts at GL's
initial values with the scissor box, like the viewport, at 0,0,0,0. The
WebGL 2 backend gives each surface its own framebuffer with an RGBA8
renderbuffer of its size and, for a depth config, a `DEPTH_COMPONENT24`
or `DEPTH24_STENCIL8` renderbuffer, and applies the context's state at
each clear.

Textures (stream version 4) are named the same way, within the context,
by the driver: `TextureCreate` makes a 2D or cube map texture with no
images and GL's initial parameters, and `TextureImage`, `TextureSubImage`,
`TextureCopy`, `TextureCopySub`, `TextureParam`, `GenerateMipmap` and
`TextureDestroy` name a live one. Targets, faces, formats, types and
parameters are the GLES 2.0 enumerants, and the tables both sides check
(the eight Table 3.4 format and type pairs, the parameter values, the
level and size limits) are `kgpu_stream::tex`. Upload data is a READ
entry of the submission's buffer table holding the image in tight rows,
bottom row first; `TextureImage` may name none (`KGPU_TEXTURE_NO_BUFFER`)
for unspecified contents. The executor checks each texture command against
the context's texture table in stream order, as for surfaces (at most
16,384 textures, `MAX_TEXTURES_PER_CONTEXT`): an unknown or duplicate
name, a face of the other target, a level past log2(4096), a size above
that level's maximum, a non-square cube face, an internal format other
than the format, an invalid pair or parameter value, a source buffer that
is not READ or holds fewer than the image's bytes, and a copy with no
surface bound each fault the context. It does not track image sizes: the
driver does, and a region the renderer refuses faults the context with
`EIO`. The GPU worker copies an upload's bytes out of the group backing
once, into a buffer of its own, before handing them to the backend. The
WebGL 2 backend gives each texture a WebGL texture of its target, uploads
with `UNPACK_ALIGNMENT` 1, hands packed 16-bit types on as `Uint16Array`,
copies from the context's bound surface, and leaves any refusal of an
image, copy, parameter or mipmap call to the run's check
([Error checks once per context run](#error-checks-once-per-context-run)).
Destroying a context deletes its textures.

A `TextureCopySub` (stream version 8) also names the destination image's
format and type and the bound color buffer's, as the driver models them
(an RGBA8 surface is `RGBA`/`UNSIGNED_BYTE`), and its rectangle lies
inside that buffer. GLES 2.0 allows a sub-copy that changes a component's
size, such as the RGBA8 surface into an `UNSIGNED_SHORT_4_4_4_4` image or
a 4444 buffer into a `LUMINANCE_ALPHA` one (§3.7.2). ES 3.0.6 §3.8.5,
which WebGL 2 follows, refuses one: an unsized image's type checks use its
sized effective format (Table 3.12), whose component sizes must exactly
match the source's, luminance counted as red. Firefox 155.0, Chromium
153.0.8010.12 and WebKit 26.6 (Playwright) accept these copies anyway:
`programs/kgpu-egl-fbo.c`'s copies passed on all three before the executor
converted them. The executor does not rely on that (Ruling S17). When `kgpu_stream::tex::copy_converts` finds a size
that differs, it makes the copy in steps every conformant WebGL 2 takes,
with no guest wait: into an `RGB` or `RGBA` image, a blit of the
rectangle from the bound color buffer into the image, attached for the
call to a scratch framebuffer (`texture_blit_sub`; only the scissor test
would apply, and it is disabled); into an `ALPHA`, `LUMINANCE` or
`LUMINANCE_ALPHA` image, which no WebGL 2 framebuffer holds, or an image
the backend cannot attach (`ENOTSUP`), the rows are read as RGBA8 into
executor memory (`read_rgba8`), converted with `tex::pack_rgba8` (Table
3.9's components, round to nearest) and uploaded (`texture_sub_image_bytes`),
256 KiB of RGBA8 (`COPY_CHUNK_BYTES`, 16 rows of a 4096-wide copy) at a
time. The GPU worker reads into and uploads from executor memory after
checking the range lies inside it, as it does for guest extents.

Buffers (stream version 5) are named the same way: `BufferCreate` makes a
buffer with an empty store, `BufferData` replaces its store with `size`
bytes and a GLES 2.0 usage, from a READ entry of the buffer table or
zero-filled for none (`KGPU_BUFFER_NO_SOURCE`), `BufferSubData` replaces
a region of it, and `BufferDestroy` frees it. The executor keeps each
context's buffer table with every store's size (at most 16,384 buffers,
`MAX_BUFFERS_PER_CONTEXT`, and stores of at most 64 MiB,
`kgpu_stream::buf::MAX_SIZE`, the GPU worker's staging limit for one
upload). An unknown or duplicate name, a usage other than `STREAM_DRAW`,
`STATIC_DRAW` and `DYNAMIC_DRAW`, a store past the limit, a region past
the store, and a source that is not READ or holds fewer than the size
each fault the context. `BufferRead` (stream version 10) copies a region
of a store into a WRITE entry, which the guest driver waits for: the
WebGL 2 backend reads it with `getBufferSubData` at `COPY_READ_BUFFER`,
and the GPU worker writes it across the entry's extents. GLES 2.0 lets
one buffer hold vertices and indices, while WebGL 2 fixes a buffer's type
at its first bind (WebGL 2.0, "Buffer Object Binding"):
`ELEMENT_ARRAY_BUFFER` makes it element data, and any other target,
`COPY_READ_BUFFER` and `COPY_WRITE_BUFFER` included, makes it other data,
which can never be bound as indices, and no data is copied between the
two types ("Copying Buffers"). So each kgpu buffer has up to two WebGL
buffers, its twins (Ruling S15, `gpu_executor::backend::Twin`), and the
executor, not the backend, decides which exist. A buffer has none until it
is used: its first data op makes the twin its target hint names
(`BufferData.target`, stream version 10: the element twin for a store
specified while bound as indices, else the other-data twin) unless it
already has a twin, so an index buffer needs no seed; an array (`AttribPointer`) needs the other-data twin and an
indexed draw (slice 4b Task 5) the element twin. A twin made while the
buffer has the other one is seeded from it by the GPU worker
(`seed_buffer`: `getBufferSubData` of the first, then `bufferData` of the
second) with no guest wait, from the store as the stream has left it at
that point, since the executor's per-context store table follows
execution. Every data op updates each twin the buffer has. The WebGL 2
backend binds an other-data twin to `COPY_WRITE_BUFFER` for stores and to
`ARRAY_BUFFER` for arrays, and an element twin to `ELEMENT_ARRAY_BUFFER`
with an upload vertex array object of its own bound, since that binding is
vertex array state, so no context's arrays change. A refused fill or
seed is left to the run's check. Destroying a buffer deletes its twins, each
with the vertex array object that may hold it bound (the context's for
the other-data twin, the upload one for the element twin), since a delete
detaches a buffer from the bound vertex array object only; destroying a
context deletes its buffers. An upload vertex array object that cannot be
created refuses the element twin with `ENOMEM`.

Vertex arrays (stream version 9): `AttribPointer {index, buffer, size,
type, normalized, stride, offset}` makes a generic attribute's array read
a buffer of the context, `AttribEnable` enables or disables it, and
`AttribCurrent` sets its current value, which a draw reads while the array
is disabled. The executor refuses an index past 15, an unknown buffer
(`ENOENT`), and any layout WebGL 2 refuses (`EINVAL`): a size outside 1-4,
a type other than `BYTE`, `UNSIGNED_BYTE`, `SHORT`, `UNSIGNED_SHORT` and
`FLOAT` (WebGL has no `GL_FIXED`), a stride past 255, and a stride or
offset that is not a multiple of the type's size (WebGL 1.0, "Vertex
Attribute Data Stride" and "Buffer Offset and Stride Requirements"). The
guest driver lowers every GLES 2.0 array outside these rules first. The
WebGL 2 backend gives each kgpu context one vertex array object, which
holds its arrays and enables. Current values are GL context state that all
kgpu contexts share, so the backend keeps each context's and each draw
sets the ones that differ from what GL holds before it runs.

Renderbuffers and framebuffer objects (stream version 6) are named the
same way. `RenderbufferCreate` makes a renderbuffer with no storage,
`RenderbufferStorage` gives it storage of one of Table 4.5's formats
(`RGBA4`, `RGB5_A1`, `RGB565`, `DEPTH_COMPONENT16`, `STENCIL_INDEX8`) or
of `GL_OES_rgb8_rgba8`'s (`RGB8`, `RGBA8`; stream version 7) of at most
4096 each way, and `RenderbufferDestroy` frees it.
`FramebufferCreate` makes a framebuffer object with nothing attached,
`FramebufferAttach` attaches a renderbuffer, a texture image (level 0 of
the texture's 2D target or one of its cube faces) or nothing to one of the
three attachment points, `FramebufferDestroy` frees it, and
`FramebufferBind` makes it the target of clears, reads and copies; binding
0 makes the bound surface the target again. The executor keeps each
context's renderbuffer table and framebuffer table (what each point
holds, and which framebuffer is bound), at most 16,384 of each
(`MAX_RENDERBUFFERS_PER_CONTEXT`, `MAX_FRAMEBUFFERS_PER_CONTEXT`). An
unknown or duplicate name, a format, size, attachment point, kind, target
or level outside those, and a clear, read or copy with neither a
framebuffer object nor a surface bound each fault the context. Destroying
a renderbuffer or texture first detaches it from every framebuffer that
holds it (the executor adds those detaches to the stream it runs), since
its objects die at once; destroying the bound framebuffer makes the
surface the target. The executor does not decide completeness: the driver
models it, and a clear the renderer refuses (a framebuffer object WebGL
finds incomplete) faults the context with `EPROTO` at the run's check. The WebGL 2 backend
gives each renderbuffer and framebuffer object a WebGL one, attaches with
`framebufferRenderbuffer` and `framebufferTexture2D`, and binds the
context's framebuffer object, or its surface's, before each clear, read
and copy. Destroying a context deletes them.

The executor accepts a context only from a renderer that meets every
limit behind the driver's fixed implementation values
(`kgpu_stream::REQUIRED_LIMITS`, read with `getParameter` at the first
context). Otherwise the context answers `ContextLost` with `-95`
(`ENOTSUP`): the driver would report a limit the renderer cannot honour.
The values are at or below what Firefox 155, WebKit 26.6 and Chromium 153
report on the project's test machines: textures, cube maps, renderbuffers
and viewports of 4096, 16 vertex attributes, 16 texture image units each
for fragments and vertices and 32 combined, 256 vertex (the driver
reports 254, keeping one for its depth uniform, ruling F11, and one for
its flip uniform, slice 5 ruling G9) and 224 fragment uniform vectors (it
reports 222, keeping one for its blend uniform, ruling F12, and one for
its flip uniform), 15 varying vectors, 4 subpixel bits, points from 1 to 64
(Firefox on Apple GPUs reports 64, WebKit 511) and lines of width 1.
Since stream version 21 (Rust GPU slice 6) the renderer must also expose
every WebGL 2 extension in `kgpu_stream::REQUIRED_EXTENSIONS`, today
`EXT_color_buffer_float`, which the executor enables with `getExtension`
before the first context's work (the shell's `extension` import,
executor interface 12); a renderer without it refuses contexts the same
way. Firefox 155, Chromium 153 and WebKit 26.6 expose it on WebGL 2 on
the project's macOS test machines; no iOS or Android browser has been
checked (Known gaps).

**Half floats (stream version 21, Rust GPU slice 6).** The driver
advertises `GL_OES_texture_half_float`, `GL_OES_texture_half_float_linear`
and `GL_EXT_color_buffer_half_float`; modeset's fluid simulation needs
all three. `HALF_FLOAT_OES` images of all five formats upload and filter
linearly. WebGL 2 takes half floats only sized (ES 3.0.6 Table 3.2 has
no unsized half-float row) and has no luminance or alpha float formats,
so the driver sends every half-float image as RGBA, expanding RGB,
luminance and alpha images the way a texture samples them (alpha 1,
luminance in red, green and blue) and keeping their own format in its
model; the executor spells the type `HALF_FLOAT` and stores the image as
`RGBA16F`, which `EXT_color_buffer_float` renders to, and refuses any
other half-float pair (`tex::executor_pair`). A sub-image of another type
converts through floating point in the driver. RGBA half-float
textures and `GL_RGBA16F_EXT` renderbuffers are color-renderable, and no
other half-float texture is (the extension names only "RGBA, RGBA,
HALF_FLOAT_OES" textures), so an RGB one is
`GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT`. `GL_RGB16F_EXT` renderbuffers are
attachment complete (the extension's Table 4.5), but WebGL 2 cannot
render to them, so the executor stores one as RGBA16F and a framebuffer
with it is `GL_FRAMEBUFFER_UNSUPPORTED` (§4.4.5 allows that for any
combination).
`glClearColor` stores its values unclamped, and a fixed-point buffer
clamps them when it is cleared. The fragment wrapper (F12) clamps the
color to the draw target's bounds, which the driver sends in the
draw-target uniform's `.zw` (`_gFlip`): [0, 1] for a fixed-point color
buffer (§4.1.8) and the whole float range for a floating-point one, which
the extension does not clamp (§3.8.2). The fold stays exact: the
constant factor times the color, clamped or not, is the source term GL
blends, and blending into a floating-point buffer does not clamp (WebGL
2's own rules). `glBlendColor` stores and answers its values unclamped
(§4.1.6). Every draw sends them clamped to [0, 1], since WebGL 2 clamps
`blendColor` itself (ES 3.0 §4.1.7) and the executor refuses any other
value; only a folded source factor into a floating-point buffer keeps
its value (Known gaps). `glReadPixels` of a floating-point color
buffer accepts RGBA `FLOAT` and the buffer's own pair, RGBA
`HALF_FLOAT_OES` (`GL_IMPLEMENTATION_COLOR_READ_*`); the executor reads
RGBA floats (`ReadPixels.type_`) and the driver rounds them to halves
when asked. `GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT` answers `FLOAT`
or `UNSIGNED_NORMALIZED_EXT`, and `UNSIGNED_INT` for stencil (ES 3.0.6
§6.1.13). Copies to or from half floats are refused (Known gaps).

**Red and red-green images (stream version 22, Rust GPU slice 6 Task
4).** The driver advertises `GL_EXT_texture_rg`: `GL_RED_EXT` and
`GL_RG_EXT` images of bytes and of half floats, and the `GL_R8_EXT`,
`GL_RG8_EXT` and, with `GL_EXT_color_buffer_half_float`, `GL_R16F_EXT`
and `GL_RG16F_EXT` renderbuffers, all color-renderable; they sample as
(R, 0, 0, 1) and (R, G, 0, 1). WebGL 2 has no unsized red or red-green
formats, so the executor stores the images sized (`R8`, `RG8`, `R16F`,
`RG16F`, `tex::internal_format`), which WebGL 2 samples and renders the
same way, with `EXT_color_buffer_float` for the float ones. Copies follow
Table 3.9 with the extension's rows (a red source gives luminance and red
only); a `glCopyTexImage2D` into RED or RG goes through executor memory,
since WebGL 2 copies into a sized image only from a buffer of the same
component sizes. `glReadPixels` takes RGBA and the buffer's own pair
(`GL_IMPLEMENTATION_COLOR_READ_FORMAT` is `GL_RED_EXT` or `GL_RG_EXT`).

**Red, red-green and half-float EGLImages (stream version 23, executor
interface 13, Rust GPU slice 6 Task 8).** A texture image of any pair,
and a renderbuffer of any format but `GL_RGB16F_EXT`, makes an EGLImage
of a GL object that aliases the GPU worker's object, as an RGBA one does.
The image's description keeps its own pair or format. A color
renderbuffer's storage moves into a texture of its own sized format
(`R8`, `RG8`, `R16F`, `RG16F`, `RGBA16F`; `img::texture_pair`), so one
blit copies it. A texture sibling of a red or red-green image samples
(R, 0, 0, 1) or (R, G, 0, 1), and a renderbuffer sibling takes the
matching format (`img::renderbuffer_format`). A half-float RGB, luminance
or alpha image is stored as RGBA16F; its siblings share that storage and
sample as the source does, but it makes no renderbuffer sibling, since
`GL_EXT_color_buffer_half_float` names only RGBA (and with
`GL_EXT_texture_rg` RED and RG) half-float textures color-renderable. The
executor gives a kept copy and a dead import's zero storage the format it
stores (`tex::executor_format`), spelled as WebGL 2 takes it, and the
shell's `texture_keep` takes the internal format (interface 13). A kept
red, red-green or half-float level is copied with one blit; luminance and
alpha bytes still go through a draw. dma-buf images keep their four
32-bit formats. A `GL_RGB16F_EXT` renderbuffer is refused (Known gaps).

**wlroots' extensions (Rust GPU slice 7 Task 1, ruling J3).** wlroots'
GLES2 renderer refuses to start without `EGL_EXT_platform_base`,
`GL_EXT_texture_format_BGRA8888` and `GL_EXT_unpack_subimage`, and
imports a client's dma-buf only with `GL_OES_EGL_image_external`. The
driver meets each in Rust, with no stream op and no version change:
- `EGL_EXT_platform_base` is the client extension and the EXT forms of
  the EGL 1.5 platform entry points, with `EGLint` attributes; the pixmap
  form answers what `eglCreatePixmapSurface` does.
- `GL_BGRA_EXT` (and revision 1.4's `GL_BGRA8_EXT`) images of bytes and
  BGRA renderbuffers are color-renderable, as revision 1.3 makes them on
  ES 2.0. WebGL 2 has no BGRA, so each is RGBA8 in the executor, and an
  upload's texels are swizzled in the driver's staging copy. The model
  keeps the BGRA format for its own rules; reads and copies see RGBA8.
- `GL_UNPACK_ROW_LENGTH_EXT`, `GL_UNPACK_SKIP_ROWS_EXT` and
  `GL_UNPACK_SKIP_PIXELS_EXT` are model state applied in the same staging
  copy, so the stream still carries tight rows.
- `GL_EXT_read_format_bgra`: `glReadPixels` of BGRA bytes,
  `UNSIGNED_SHORT_4_4_4_4_REV_EXT` and `UNSIGNED_SHORT_1_5_5_5_REV_EXT`
  from any fixed-point color buffer, converted from the RGBA8 readback.
  As in Mesa, these pairs are accepted whatever
  `GL_IMPLEMENTATION_COLOR_READ_*` answers (still RGBA bytes).
- `GL_OES_EGL_image_external`: the `GL_TEXTURE_EXTERNAL_OES` target and
  GLSL's `samplerExternalOES`. WebGL 2 has no external textures, and
  every image the driver makes is one RGBA plane, so an external texture
  is a 2D texture in the executor (created, bound and sampled on the
  unit's 2D target), its uniform is a `sampler2D` in the stream, and
  `kandelo-glsl` emits `samplerExternalOES` as `sampler2D`. The model
  keeps the extension's rules: its own binding per unit, LINEAR and
  CLAMP_TO_EDGE initial parameters, no image calls and no mipmaps, and a
  unit sampled by two sampler types is `GL_INVALID_OPERATION` at a draw.
- `GL_KHR_robustness` (Open decision 2): "Guest robustness" in
  `docs/program-extensions.md`.

**Readbacks travel through the kernel worker (ruling G5).** The GPU worker
never writes guest memory. A `ReadPixels` or `BufferRead` names its table
entry, and the executor hands the backend a target (`ReadTarget`: the
submission's seqno, the entry, the byte offset in it and the length), never
the entry's extents. The shell reads into a fresh `ArrayBuffer` and posts
it on the session port as `{type: "readback", context, seqno, buffer,
offset, bytes, ordinal}`, with the buffer transferred; `ordinal` is how
many readbacks it posted before this one. Each completion the shell
pushes carries in `aux` the same count (mod 2^32). `KgpuHost` parses the
WRITE extents of every submit it forwards, writes each readback across
them (refusing, as a protocol fault of the session, one whose ordinal is
not the next it expects, which catches duplicates, drops and reorders, or
one that names no forwarded submit or entry, or reaches past its entry),
and hands the kernel a completion only once it has written the readbacks
its `aux` counts. So a wait never returns before its bytes have landed,
and the pins that keep those frames are released only after. The shell
stages a context run's readbacks and posts them only once the run's
error check has passed, dropping them if it failed
([Error checks once per context run](#error-checks-once-per-context-run)).
Node uses the same transport.

When the worker exits, throws, reports a fault or breaks the protocol, the
host closes its session port and then terminates it. This includes the
loss of its WebGL context. It then calls `kernel_kgpu_reset`: on Node after
the worker's exit is observed, in browsers as soon as `Worker.terminate()`
returns. A browser worker can outlive `terminate()`, but it can no longer
reach guest memory or the kernel: it only reads the group backing, its
readbacks reach a closed port, and its completion ring is no longer read.
That closes what was the "Termination in browsers" known gap (rulings
R21/R22). The reset loses every context and unpins all in-flight work, so
those waits answer `-5` (`EIO`). It also discards the outbox and clears the
renderer. The same reset happens when the group backing the worker was
given is replaced. The kernel then decides whether and when the device
restarts ([Loss, status and restart](#loss-status-and-restart)).

In browsers, `BrowserKernelOptions.gpuExecutorUrl` supplies the executor,
and the worker draws with WebGL 2 on a 1x1 `OffscreenCanvas`, each surface
on its own framebuffer. `apps/browser-demos/test/kgpu-clear.spec.ts` runs
`programs/kgpu-clear.c` this way in Playwright's Firefox, WebKit and
Chromium builds, and `apps/browser-demos/test/kgpu-egl-clear.spec.ts`
runs the driver's `programs/kgpu-egl-clear.c` the same way.

### Loss, status and restart

A lost context, a lost renderer and a dead GPU worker are reported to the
guest truthfully and the device recovers by itself (slice 5 ruling G6).

- **Status in the kernel.** Each context keeps the errno and reset class of
  its first loss (`Context::note_loss`). A `ContextLost` with the
  executor's `-EIO` (a lost renderer) is `KGPU_RESET_UNKNOWN`; any other
  errno, a fault of the context's own work, is `KGPU_RESET_GUILTY`. The
  kernel's own conclusions (a malformed completion batch, a device reset)
  record `-EIO` and `UNKNOWN` on every context not already lost.
  `KGPU_RESET_INNOCENT` is never produced: isolation means one context's
  fault changes no other. `kandelo.kgpu.v2`'s `KGPU2_OP_CONTEXT_STATUS`
  answers this from kernel state, with no GPU work.
- **Restart, decided in the kernel.** `kernel_kgpu_reset` answers the
  restart delay: 100 ms while this is at most the third reset in the
  trailing 60 s of host monotonic time, else -1. The policy is native Rust
  with an injected clock (`restart_policy_backs_off_after_three_resets`);
  `KgpuHost` only obeys it. After the delay it starts a new GPU worker and,
  once that is ready, sets the renderer; the kernel then queues
  `restart_replay()` before any new work: contexts need nothing, since every
  context of the dead executor is lost and detached, and every live kgpu BO
  gets a `BoCreate` (re-created zeroed); Task 8a adds the display state.
  While a restart is scheduled, a context create waits for it (`EAGAIN`,
  which the host retries; a signal ends it with `EINTR`), as context
  creation waits out a recoverable Linux GPU reset; once the new executor
  serves it is created there. Only a device that stays down, or never had a
  renderer, answers `ENODEV`. WHY: wlroots makes its new renderer as soon as
  it reads the reset, usually inside the restart window, and an `ENODEV`
  there ("no GPU renderer") made Sway's re-creation fail for good ("Unable
  to create renderer"), so the desktop stayed black after the device came
  back (slice 7 Task 3,
  `create_during_a_restart_waits_for_the_new_executor`). The wait is bounded
  and interruptible (slice 7 ruling T1). From the reset until the restart
  serves, `KgpuHost` asks `kernel_kgpu_watchdog`, which then watches the
  restart: it answers the ms until the restart must have served, and once
  `RESTART_SERVE_TIMEOUT_NS` (10 s, the hang watchdog's bound) has passed
  since the reset with no replacement executor ready it declares the device
  down, writes one kernel log line, wakes the waiting creates, which answer
  `ENODEV`, and answers -2 (`RESTART_TIMED_OUT`, once). The host stops the
  worker it was starting and reports `down` with `restartTimedOut`. As for a
  hang, a call more than 2 s past the time the kernel asked for is a host
  stall (a frozen or throttled tab starts no worker either) and starts the
  bound again. WHY: a restart the host never completes (a GPU worker whose
  init never finishes) would otherwise park every creator forever. A caught
  signal ends the waiting create with `EINTR`, nothing allocated, as the
  import's other parks (`interrupt_host_park`); the driver runs the handler
  and re-issues it, as `drmIoctl` does, since the import has no libc
  `SA_RESTART` path. Only `kandelo.kgpu.v2` waits: a v1 create answers
  `ENODEV` during a restart, as it shipped, because v1's parks are never
  interrupted (ruling G7) and an uninterruptible wait would break T1. Node
  tests: `restart_that_never_serves_takes_the_device_down` and
  `signal_ends_a_create_waiting_for_a_restart_with_eintr`
  (`host/test/kgpu-host.test.ts`). A device the kernel keeps down stays so
  until `BrowserKernel.restartGpu()` or `NodeKernelHost.restartGpu()`. A
  `setRenderer` the kernel's entry gate retries is made only while the
  worker it was for is still the live one, so a worker that fails first
  never leaves the flag claiming it. `getGpuStatus()` on both embedders
  reports the GPU host's state, workers started and resets, for inspection.
- **The device's state reaches the user (slice 6 ruling H9).** `KgpuHost`
  relays each decision to the embedder as a `GpuDeviceState`: `restarting`
  with the delay `kernel_kgpu_reset()` answered, `down` when it answered -1
  or when the restart did not serve within the kernel's bound
  (`restartTimedOut`), and `up` once a restarted worker serves, each with
  the resets so far. The kernel worker posts it (`gpu_device_state`) to
  `BrowserKernelOptions.onGpuDeviceState` and
  `NodeKernelHostOptions.onGpuDeviceState` alike; nothing is reported before
  the first reset. The session keeps it on `KernelHost`
  (`setGpuDeviceState`, `getGpuDeviceState`, `restartGpu`), and the KMS pane
  shows "GPU stopped after repeated resets" with a Restart control that
  calls `restartGpu()` while the device is down (`gpuDeviceNotice`, rendered
  by the pane's `GpuDeviceToast`; a failed restart's error is cleared by the
  next state). If the kernel's reset entry throws instead of answering, the
  kernel decided nothing: the device is `down` with `resetFailed` (the
  error), the reset is not counted, and the pane says the reset failed
  rather than naming the restart limit. The policy stays in Rust; TypeScript
  reports it.
- **The GPU hang watchdog (ruling F17).** A GPU worker that hangs without
  failing would otherwise hold every waiter on its submissions forever.
  (A submission parked on another source's fence is not its waiter: that
  fence bounds it, "Implicit fences" above.) The kernel
  decides a hang: when the oldest forwarded submission has made no
  progress for `GPU_HANG_TIMEOUT_NS` (10 s), measured from the later of
  its forwarding (the host's drain) and the device's last retirement, so
  a slow but progressing device never trips it. That is the Linux DRM
  scheduler's rule: a job that does not complete within its timeout
  resets the GPU (amdgpu's `lockup_timeout` is 10 s for graphics rings),
  and each completion restarts the timer. `KgpuHost` asks
  `kernel_kgpu_watchdog` once forwarded work is pending and again when
  the kernel says (it answers -1 idle, 0 hung, or the ms until it would
  be), first pumping the completion ring so the kernel holds every
  retirement the worker wrote; a call more than 2 s past the time the
  kernel asked for is a host stall and restarts the timeout (Known
  gaps). A drain without a clock reading stamps forwarding with the last
  time read, never 0. A hang is written to the kernel log once, naming the context and
  seqno, and the host resets the device through the ordinary path: it
  fails the worker, then calls `kernel_kgpu_reset`, so contexts are
  UNKNOWN, fences fail with `-EIO` and the restart policy applies. The
  longest dEQP-GLES2 performance case measured after the F15 throttle
  took 8.6 s in all (Chromium, `blend.dst_in`), so not even a whole case
  approaches 10 s without a retirement; single submissions were not
  timed. The watchdog bounds kgpu work, the waits on submissions; the
  submit-time park on foreign fences is bounded by those fences (vblanks,
  review M6) and is interruptible ("Implicit fences" above).
- **The guest.** The driver learns of a loss at a kgpu call it already
  makes. On `-EIO` it asks the context's status once and names the
  executor's errno in its one diagnostic; with
  `EGL_LOSE_CONTEXT_ON_RESET_EXT`, `glGetGraphicsResetStatusEXT` reports the
  class once, from the driver's model.
- **Evidence.** `worker_crash_restarts_device` (Node, the GPU worker
  killed) and `apps/browser-demos/test/kgpu-reset.spec.ts` (a real
  `WEBGL_lose_context.loseContext()` in Firefox, WebKit and Chromium):
  the program reports `GL_UNKNOWN_CONTEXT_RESET_EXT`, and the next program
  renders on the restarted worker.

### kgpu buffer objects

On a kgpu display machine (slice 5 ruling G1) a GPU buffer is device
storage the executor holds, not a texture of the kernel worker's
(ruling G9).

- **The display machine.** `BrowserKernelOptions.gpuDisplay = { port }`
  (which needs `gpuExecutorUrl`) or `NodeKernelHostOptions.kgpuDisplay =
  {}` makes one; the kernel worker calls `kernel_kgpu_set_display(1)` at
  init, before any process runs. `kmsAttachCanvas` and
  `kmsAttachBitmapRelay` throw "a kgpu display machine presents through
  gpuDisplay" there, at the embedder and again in the kernel worker. The
  display port carries the presenter's frames
  ([The presenter and the display sink](#the-presenter-and-the-display-sink)).
  Every other machine keeps the old GPU tier.
- **Old-stack GL is refused there.** `GLIO_CREATE_CONTEXT` answers
  `ENODEV` before asking the host, and writes `kandelo: old-stack GL is
  not served on a kgpu display machine (pid <p>)` to the kernel log once
  per process image. The old host GL cannot reach kgpu BOs, so it would
  otherwise fail piecemeal.
- **Formats and tier.** `DRM_IOCTL_WPK_CREATE_GPU_BO` there makes a
  `BoTier::Kgpu` BO of `ARGB8888` or `ABGR8888` (RGBA8 storage) or
  `XRGB8888` or `XBGR8888` (RGB8, so sampling reads alpha 1); any other
  format, a zero size, or a width or height past `KGPU_BO_MAX_DIM`
  (4096, the executor's `MAX_SURFACE_DIM`, which `REQUIRED_LIMITS`
  guarantees of the renderer), is `EINVAL`. Live kgpu storage is bounded
  machine-wide by `KGPU_BO_BUDGET_BYTES` (256 MiB, at 4 bytes a pixel
  rounded up to 4 KiB pages: four BOs of the largest size, or a 4K
  display's three scanout buffers and a compositor's clients); past it
  allocation is `ENOMEM`, as a Linux driver answers when its memory is
  exhausted. Both are synchronous refusals, so no guest allocation
  reaches the renderer as one it refuses, which would fault the device
  for every process (Task 6 review C1). Its stride is the LINEAR
  equivalent. Storage is top row first, as a DRM buffer's is.
  `WPK_CHECK_BO_FORMAT` accepts a format of the same storage. The host
  holds nothing of it: no `host_gbm_*` call is made for it, and its
  final release sends nothing to the host
  (`BoRegistry::take_kgpu_release`).
- **No CPU storage (review I3).** `BoTier::is_device_only()` is true for
  both GPU tiers, and every test that means "has no CPU storage" uses it:
  `MODE_MAP_DUMB`, both mmap paths (a PRIME fd, and a forged DRM offset),
  the owned-resource map and its tier code, the ADDFB2 view rule (origin
  and pitch) and the legacy cursor. The tests that mean "backed by the old
  host GL" (planar image import, copy-only surface publication) refuse a
  kgpu BO with `EINVAL`. Each has a test named for its operation.
- **Device records.** The DRM ioctl and the BO registry cannot reach the
  device, so a creation and a final release are noted
  (`kgpu::note_bo_created`, `note_bo_released`) and applied at the
  device's next entry, which every syscall's settle pass and every kgpu op
  makes first: `BoCreate { bo, width, height, fourcc }` and
  `BoDestroy { bo }`, records of context 0 with 16- and 8-byte payloads
  (`kgpu::BoCreatePayload`, `BoDestroyPayload`). They have no caller to
  send back, so like exit cleanup they may wait in the outbox's backlog;
  the BO registry's memory budget bounds them. The executor answers each at
  once with a `Retired` of context 0 and seqno 0, which names no
  submission.
- **Listing BOs.** A `kandelo.kgpu.v2` buffer entry with
  `KGPU_ACCESS_BO`, READ and/or WRITE, `addr` 0 and `len` 0 names a BO by
  a DRM fd and GEM handle, or by a PRIME fd and handle 0, as a Linux
  execbuffer lists its BOs. Resolution is for the calling process: a
  descriptor that is neither is `EBADF`; a handle the file does not hold,
  or a PRIME file whose BO is gone, `ENOENT`. A kgpu BO becomes a record
  entry with its `BoId` and no extents. A CPU BO with group storage in the
  caller's group becomes the extents of that storage (another group's is
  `EACCES`); one without group storage, and an old-tier GPU BO, are
  `EINVAL`. The executor checks that each listed BO is in its device
  table (an unknown one faults the device; one without storage faults the
  submitting context with `ENOMEM`). Stream version 17's ops use them
  ("Windows, EGLImages and zero on fault").
- **Held until retired (review focus 5).** A submission takes a kernel
  reference to each kgpu BO it lists (`InFlight::bos`) and holds the
  storage of each CPU BO (so its frames are not swept), released only
  when it retires, is dropped by a loss or the device resets. So a
  `GEM_CLOSE`, or the file closing at exit, while work is in flight leaves
  the BO alive, and its `BoDestroy` follows the retirement, as the last
  record naming it. Scanouts hold their BOs the same way in Task 8a.
- **Implicit fences (ruling G8).** Before it commits, a submission waits
  for each listed BO's pending fences that ring order does not satisfy:
  writers for a READ entry, every fence for a WRITE one, skipping fences
  whose pending leaves are all kgpu (`Fence::ring_ordered_for_kgpu`). It
  commits nothing and answers `EAGAIN`, so the host re-executes the request
  when a fence signals, and only the calling thread waits: the device, its
  outbox and every other submission go on. The wait is interruptible
  (Task 6 review I2, ruled 2026-11-30), as a Linux driver's CPU wait on a
  reservation is (`dma_resv_wait_timeout(intr=true)`, ending the ioctl
  with `-ERESTARTSYS`). The kernel decides it: every `kandelo.kgpu.v2`
  op that would answer `EAGAIN` answers `EINTR` instead while a caught
  signal is pending for the caller (v1, which parks only for outbox room
  and whose callers run no signal checkpoint, keeps its park unchanged,
  ruling G7), with the targeting kernel-owned parks use
  (`ProcessTable::interrupt_host_park`, `wait_park::signal_targets_task`).
  WHY not the host's retry, which ends an ordinary syscall's park once it
  dequeues a handler: the kgpu import is completed by the process
  worker's JavaScript, not by libc's trampoline, so its requests carry
  `REQUEST_FLAG_DEFER_SIGNAL_DELIVERY` and no handler is ever dequeued
  for them (defect D1, found by `kgpu-park-signal`). The signal stays
  pending, and the driver delivers it through libc's
  `__wasm_posix_signal_checkpoint` before it looks at the answer
  (`kgpu::raw`), so the handler runs before the call returns, as on
  Linux; otherwise a re-issued call would meet the same signal and
  answer `EINTR` again. Since nothing committed, the driver then
  re-issues the request as libdrm's `drmIoctl` does
  (`kgpu::retry_interrupted`). The import has no libc restart path, so
  `SA_RESTART` does not change the answer: a raw caller sees `EINTR`
  either way, and the driver re-issues either way, as `drmIoctl` does on
  Linux. `SIGKILL` and other default actions apply as at any wait. What bounds the wait is
  the fence: on a kgpu display machine the only foreign fences that can be
  pending are KMS out-fences, which a vblank completes, from the GPU
  worker or from the timer while the device is down (review M6); kgpu
  fences never park a kgpu submission (ring order). Any other answer ends the record. After it
  commits, the submission's kgpu fence becomes each WRITE entry's
  exclusive writer and each READ entry's reader.
- **Executor storage.** The executor keeps a device table
  (`Executor::bos`) and gives each BO storage at its `BoCreate`, in a
  device run (review I1): a refusal there, a second create of one id, a
  destroy of an unknown one, a size past the kernel's bound or a
  malformed payload faults the device, never a context. A storage
  refusal for memory (`OUT_OF_MEMORY`, or the device table at the
  persistent ceiling, which counts each entry) does not: the BO is kept
  with no storage. Listing it faults nothing, and it reads as zeros to
  anyone who samples it (a sibling of it gets zero storage of its size),
  so an importer such as a compositor is never faulted; only a stream
  that writes it (renders, clears, uploads or binds it as a target)
  faults its own context, with `ENOMEM`, before it runs (Task 7 review
  M2). Faulting the device there would not recover, since the
  restart's replay sends the same `BoCreate` (Task 6 review C1). The WebGL 2 backend makes an RGBA8 or RGB8 texture,
  zeroed (`texImage2D` with no source), in no context's table, and leaves
  it unbound; the null backend keeps nothing.
- **Memory.** BO storage is WebGL texture memory, owned by the browser's
  GPU process (or the Node embedder's renderer), not WebAssembly memory or
  a `SharedArrayBuffer`. So no `host/src/runtime-memory-profile.ts`
  reservation applies, and WebKit's reservation budget is unchanged. What
  the executor's own memory keeps per BO is one table entry (a few dozen
  bytes, counted against `PERSISTENT_CEILING`); the kernel's budget
  bounds how many exist (65,536 at most, by the 4 KiB rounding). The
  texture bytes are bounded by `KGPU_BO_BUDGET_BYTES`. A texture the
  platform still cannot allocate is an `OUT_OF_MEMORY` at the device
  run's check, which leaves the BO without storage (above).
- **Evidence.** Kernel: `dri::kgpu::tests::bo_tests` and
  `syscalls::tests::kgpu_tiers`, with mutation checks of the hold, the
  ring-order filter, the replay, the fence update and each converted tier
  site. Executor: `bo_create_destroy_device_table`,
  `duplicate_bo_create_faults_device`, `bo_create_oom_fails_only_its_users`,
  `bo_create_out_of_range_is_a_protocol_violation`. Node: `restart_replays_live_bos`
  (a program keeps listing its BO across a killed GPU worker) and
  `attach_kms_canvas_throws_on_display_machine`.

### Windows, EGLImages and zero on fault

Slice 5 Task 7 (rulings G4, G9, G10) makes kgpu BOs things a stream draws
into and samples.

- **Stream version 19 (Task 12): EGLImages of GL objects.** Each
  context names images in a table of its own (`gpu-executor/src/images.rs`).
  `ImageCreate` makes a texture's image (a 2D level or a cube face's) or a
  renderbuffer the storage of a device image the executor keys itself; a
  color renderbuffer's storage moves into a texture of its format (its
  pixels blitted once), so texture siblings can share it.
  `TextureFromImage` (a 2D level 0 or a moved renderbuffer only: WebGL 2
  has no texture views) and `RenderbufferFromImage` (a renderable format)
  make siblings; the backend keeps the WebGL object while the image, its
  source or any sibling holds it. The executor does not know which
  process owns a context, so an image reaches another context only by an
  `ImageExport` naming that context, issued in a context holding it, and
  the matching `ImageImport` (from, to, image): the kernel accepts each
  half only from its context's owner, so no process can alias another's
  image without that process's export. The guest driver exports only
  between contexts of its own process; through raw streams, two owners
  that both consent may alias across processes.
  Offers are purged when either end goes and capped per offerer; an
  import with no offer is a dead image whose siblings get zero storage,
  faulting nothing (all components zero: a half-float RGB or luminance
  image's zero storage is RGBA16F, so it samples alpha 0
  where GLES 2.0 would give an RGB or luminance texture alpha 1; a dead
  image's content is a Kandelo boundary already, so the storage is not
  filled); an export to a context that is lost or destroyed
  records no offer and succeeds, so it never faults the exporter (Task 12
  review I2). `TextureOrphan` and the `TextureKeep`s after it move
  a re-specified source to fresh storage with its other images copied
  (a blit, or for luminance and alpha a draw through RGBA8); a source
  given zero storage as a sibling of a dead image, or of a BO with no
  storage, is orphaned first, so the zeros never reach the image (review
  M1). The guest driver marks each (face, level) image that is a source
  on its own and keeps the mark after `eglDestroyImage`, until the
  texture is re-specified there or deleted: under KHR_image_base the
  source stays an EGLImage sibling while siblings share its storage, so a
  new image of it is `EGL_BAD_ACCESS` and re-specifying it orphans it
  (review I1, M3). A texture sibling's sampler clamps `TEXTURE_MAX_LOD`
  to 0, so it samples only the image's level 0 of a shared mipmapped
  texture (review M2), and a renderbuffer whose storage is now an
  image's or a BO's lets go of its own WebGL renderbuffer (review M4).
  Nothing is listed (no BO), and zero on fault does not cover these
  images.
- **Stream version 18 (Task 9).** `SurfaceCreate`'s byte 14 is the
  color format (RGBA8 or RGB8, the RGB8 EGL configs' pbuffers); the
  record flag `COPY_FLIP_Y` on `TextureCopy` and `TextureCopySub` copies
  a window's rectangle with its rows reversed (a blit with reversed
  destination y for RGB and RGBA images, else through executor memory;
  every other record flag is refused); `SurfaceColor` with
  `SURFACE_COLOR_NONE` detaches a window's color buffer, which a swap's
  stream ends with (see "What the driver lists").
- **Stream version 17.** Each op names a BO by its index in the
  submission's buffer table, which must be a BO entry. `SurfaceBo`
  makes a window surface whose depth and stencil are device storage keyed
  by (its anchor BO, the bits): the window's idle back buffer, listed
  READ and never rendered to (a `SurfaceColor` naming it is `EINVAL`), so
  one depth buffer serves every frame. `SurfaceColor` makes a listed WRITE
  frame BO of the anchor's size its color buffer until the next one:
  draws, clears and reads go straight to the BO, with nothing copied at
  the swap. `TextureFromBo` and `RenderbufferFromBo` make an object an
  EGLImage sibling of a listed BO; re-specifying or destroying it ends
  the relation, a re-specified sibling being a fresh object (OES_EGL_image's
  orphaning). `GenerateMipmap` on a sibling is `EINVAL`, since its levels
  would live in the BO's shared texture.
- **Framebuffers follow storage (Task 7 review C1).** A sibling relation
  that begins or ends changes the platform object behind a texture or
  renderbuffer, while GL's framebuffer attachments name platform objects.
  So after any command that changes it (`TextureFromBo`,
  `RenderbufferFromBo`, or re-specifying a sibling), the executor emits a
  `FramebufferAttach` at every framebuffer point that names the object,
  as it emits detaches before a destroy, and GL renders into exactly what
  the executor's model says. Re-specifying a plain object keeps its
  platform object and attaches nothing again.
- **Listing (G9).** Every command that touches a BO-backed object needs
  that BO in its submission's table, checked at planning before anything
  runs, else `EACCES` faults the context: binding a window (its anchor and
  color), drawing or clearing into one or into a framebuffer object with a
  sibling attached (WRITE), reading or copying from one, binding,
  attaching, sampling (any unit's 2D texture at a draw) or setting the
  parameters of a sibling, and uploading or copying into one (WRITE).
  Binding a BO-backed target (a window, or a framebuffer object with a
  sibling at its color point) and attaching into a framebuffer object
  need WRITE for its color BO and count as writes of the run, which zero
  on fault clears (Task 7 review I3): GL renders into that BO until
  another bind succeeds, so after a refused later bind the BO is the real
  target whatever the model says.
  After a sibling relation changes, the framebuffers that hold the object
  are attached again (above), so the BO a command reaches through GL is
  always one the model names, and the kernel holds every BO a command can
  reach for as long as the command can run (review focus 5).
- **What the driver lists (ruling F19, Task 9).** `kandelo-gl` lists a
  BO only in a submission one of whose commands touches it, with the
  access that command needs, from a mirror of the executor's model kept
  per context (`gles::listing`): READ to sample, read or copy from it,
  or set a sibling's parameters; WRITE for a render, clear or upload
  target, any bind of a window or of a framebuffer object with a sibling
  color (even one bound only to read from it), and any attach of a
  sibling. WHY: each entry becomes an implicit fence (a WRITE entry the
  BO's exclusive writer, a READ entry a reader), and listing every live
  sibling READ and WRITE in every submission made a compositor that
  samples a client's buffer wait for every other reader of it, and the
  client wait for the compositor. A swap ends its stream by detaching the
  frame it hands over (`SurfaceColor` with `SURFACE_COLOR_NONE`), and the
  executor ends the run with its check after any submit that carries
  that detach, so no later bind or fault of the context names, or
  zeroes, a frame handed to the display or a compositor, even when no
  display record comes between (a Wayland commit, or a KMS program that
  flushes its next frame before it flips). A display record also ends
  the current context run, for a flip of a framebuffer-object target,
  which no swap detaches. `eglMakeCurrent` flushes the calling thread's
  context whenever its surface stops being current, including a switch
  of the same context to another surface (EGL 1.5 §3.7.3), so its draws
  into a window's reserved frame reach the ring before another context
  can take the window and swap that frame.
- **EGL on GBM (Task 9, rulings G9, G11, G12).** `eglGetPlatformDisplay`
  with `EGL_PLATFORM_GBM_KHR`, or `eglGetDisplay`, gives one EGL display
  per live `gbm_device`, each with its own initialized state and six
  configs (IDs 1-3 ARGB8888, 4-6 XRGB8888 with alpha 0; windows and
  pbuffers, without `EGL_SWAP_BEHAVIOR_PRESERVED_BIT`). The driver
  reaches libgbm through its private window hooks (`gbm_window.h`),
  declared `extern_weak`, so a program that links no libgbm links
  unchanged and the GBM platform answers `EGL_BAD_PARAMETER`. A window
  surface holds the window lease; the acquire's back frame is its anchor.
  The first draw, clear, read or copy of a frame reserves a free GPU slot
  of the ring (`_wpk_gbm_window_prepare`) and attaches it
  (`SurfaceColor`); with no free slot those commands are skipped and the
  swap is `EGL_BAD_ALLOC`. The driver renders straight into the frame,
  y-flipped. `eglSwapBuffers` waits, without the driver lock, for the
  swap two before it, detaches the frame, submits, and hands the frame
  over (`_wpk_gbm_window_finish`); nothing is copied, and the swap
  behavior is `EGL_BUFFER_DESTROYED`. Frames are listed through the
  display's alias of the device's DRM file
  (`_wpk_gbm_device_acquire_fd`). Surfaces whose flags would give a CPU
  front (`GBM_BO_USE_WRITE`, `_LINEAR`, `_CURSOR`) are `EGL_BAD_MATCH`.
  Leases are released through retirement capsules kept in a
  process-global list. A release runs without the driver lock, at the
  end of the entry that let the window go, since retiring a ring runs
  the program's `gbm_bo_destroy` user-data callbacks, which may call EGL;
  a release libgbm cannot finish yet stays marked, and each later EGL
  entry (a swap, a make-current) retries it; GL entries do not. A fork child's first EGL or GL entry releases the ones it
  inherited the same way. Pinned by `egl::window_tests`, `links_without_libgbm`,
  `gbm_frame_layout_matches_c`, `egl_gbm_window_frames_flip_through_kms`
  (Node) and `kgpu-egl-gbm.spec.ts` (three engines).
- **EGL on Wayland (Task 10, rulings G9, G11, G12).**
  `eglGetPlatformDisplay` with `EGL_PLATFORM_WAYLAND_KHR`, or
  `eglGetDisplay`, gives one EGL display per live `wl_display`
  (`_wpk_wl_display_metadata`), with six configs of its own: since
  libwayland-egl's frames are XBGR8888, IDs 1-3 (alpha 8) make pbuffers
  only, and only the alpha-less 4-6 make windows, with `XBGR8888` as
  their native visual (Task 10 review M1). The hooks of `wayland-native.h` and the client calls the
  frame callbacks need are `extern_weak`, so a program that links no
  libwayland links unchanged. A window surface takes a `wl_egl_window`;
  `_wpk_wlegl_acquire`'s idle back is its anchor, and the metadata frame
  the acquire opens is ended at once (`_wpk_wlegl_finish(lease, 0)`), as
  that frame refuses resizes. Frames are fronts of libwayland-egl's GBM
  ring, listed with the ring's own DRM file and handles, which the driver
  never imports or closes. Reserving a front
  (`_wpk_wlegl_prepare_present`) dispatches until the compositor releases
  one, and the interval-1 frame-callback wait dispatches the driver's own
  queue; both run without the driver lock, so an unreleased front blocks
  only the thread that needs a frame of that window (Review focus 2): a
  thread whose current surface is a Wayland window reserves its frame
  before each draw, clear, read or copy, and the swap reserves and waits
  before it takes the lock. `eglSwapBuffers` throttles, waits for the
  previous frame callback (interval 1), reserves a frame if none,
  detaches and submits, requests `wl_surface.frame` through a wrapper of
  the window's surface set to the driver's queue for that request alone,
  then `_wpk_wlegl_finish(lease, 1)`
  attaches and commits; a failure is `EGL_BAD_SURFACE`. A resize between
  frames calls the driver's `_wpk_egl_window_retarget`, which advances a
  process-wide epoch; the window's next use reads its idle back again and,
  if it changed, replaces the executor surface in each context (new
  anchor, new depth storage) and takes the new size. The driver's
  `_wpk_egl_request_native_drain` only sets a flag, and the next entry
  runs both drain hooks once the lock is released. Each window holds its
  lease and a hold on its `wl_surface` (`_wpk_wl_surface_acquire`), each
  in a retirement capsule of a leaked process-global node, released
  outside the lock, as on GBM, with `_wpk_wlegl_release_pending` and
  `_wpk_wl_surface_release_pending`. libwayland clears a capsule's
  `live` with the reference it drops, so a fork child that inherits a
  node in any state releases it again without dropping a reference twice.
  The child first discards the inherited frame callback and queue with
  `_wpk_wl_proxy_discard_inherited` and `_wpk_wl_queue_discard_inherited`.
  No surface wrapper is on that queue: each frame request destroys its
  own at once, since libwayland 1.26's `wl_event_queue_release` logs
  every proxy still attached to a non-default queue and the child cannot
  detach one without the inherited display mutex (Task 11 review M3). A
  release a hook refuses for good (`WPK_WL_RETIRE_ERROR`: no such lease
  or hold, or no reference left) writes one diagnostic and is never
  retried; its reference leaks (Task 11 review M5).
  Pinned by `egl::wayland_tests`,
  `links_without_libwayland`, `wlegl_frame_layout_matches_c`,
  `egl_wayland_client_presents_through_a_compositor` (Node) and
  `kgpu-egl-wayland.spec.ts` (three engines).
- **Zero on fault (G4, review C1).** Planning also finds the BOs each
  stream writes, once per stream, so a draw into a listed BO costs what any
  other draw does: the crossing bench's `pairsListedBo` variant measured
  1,780, 1,136 and 727 ns per uniform+draw pair on Firefox, WebKit and
  Chromium against 1,570, 1,098 and 706 for the same pairs into a pbuffer
  in the same pages (ranges overlap; `.context/s5t7/bench`). When a run
  fails its check, `Executor::fault_run` zeroes each of them in a device
  run before the fault is reported, and so before any other record, the
  presenter or a readback post can see them; a zeroing failure faults
  the device. Contents after a fault are undefined, as after a Linux GPU
  reset; zero is the value chosen. The WebGL 2 backend clears the BO's
  texture through a scratch framebuffer with every write mask on and no
  scissor.
- **The WebGL 2 backend.** A window surface is a framebuffer with the
  frame BO's texture at `COLOR_ATTACHMENT0` and the anchor's depth and
  stencil renderbuffer, freed with the anchor. That depth and stencil
  storage is device storage like a BO's: the executor counts it at the
  BO rate (4 bytes a pixel, page-rounded) against the same 256 MiB
  budget, with its table entry against the persistent ceiling, and a
  stream that would pass either faults ENOMEM before it runs; a later
  BO past what is left gets no storage (Task 7 review M5). A texture sibling samples
  the BO's texture through a sampler object of its own, which holds that
  texture's parameters, so two contexts' siblings of one BO keep their own
  filters; `releaseBindings` unbinds samplers too. A renderbuffer sibling
  attaches the BO's texture with `framebufferTexture2D`.
- **EGLImages in kandelo-gl.** `EGL_KHR_image_base`,
  `EGL_EXT_image_dma_buf_import(_modifiers)` and `GL_OES_EGL_image` are
  exposed. `eglCreateImage(EGL_LINUX_DMA_BUF_EXT)` takes one plane at
  offset 0, LINEAR or no modifier, and `ARGB8888`, `ABGR8888`, `XRGB8888`
  or `XBGR8888` (checked with `WPK_CHECK_BO_FORMAT`); a dma-buf of a
  CPU-tier BO (one `MODE_MAP_DUMB` accepts) is `EGL_BAD_MATCH` with one
  diagnostic (G10). `EGL_GL_TEXTURE_2D`, the six cube faces and
  `EGL_GL_RENDERBUFFER` (EGL 1.5 core; `EGL_KHR_gl_texture_2D_image`,
  `_cubemap_image` and `_renderbuffer_image` listed) take a GL context of
  the display and `EGL_GL_TEXTURE_LEVEL`, with EGL 1.5 §3.9.1's errors
  (Task 12); the image is never BO-backed and cannot leave the process.
  Any other target is `EGL_BAD_PARAMETER`. The driver
  opens its own `/dev/dri/renderD128` once per process and imports there
  (`drm::Handles`, review I4), so the caller may close its fd at once.
  Handles are refcounted: the image holds one reference and each sibling
  another, so `eglDestroyImage` right after `glEGLImageTargetTexture2DOES`
  keeps the storage, a PRIME reimport shares one handle, and `GEM_CLOSE`
  comes with the last release once no queued record can name the BO.
  Every submission of a context lists the BO of each live sibling, READ
  and WRITE, as an execbuffer lists the BOs its batch may use. The format
  queries answer from the model.
- **Y-flipped windows (G9).** A window surface's DRM buffer is stored top
  row first, so while the default framebuffer is a window surface the
  driver lowers every draw flipped: the emitter's `_gFlip`
  (`kandelo_glsl::FLIP_UNIFORM`) is `(-1, H, 0, 0)`, else `(1, 0, 0, 0)`,
  uploaded only when the orientation or height changes; the vertex
  wrapper multiplies `gl_Position.y` by `_gFlip.x`; `gl_FragCoord.y` is
  `_gFlip.y + _gFlip.x * y`; `dFdy(e)` is `_gFlip.x * dFdy(e)`;
  `gl_PointCoord.t` is mirrored about the point's center; the viewport and
  scissor box go at `H - (y + h)`; the front face is inverted, which keeps
  culling and `gl_FrontFacing` as GL defines them; polygon offset is
  unchanged; and `glReadPixels` reads at storage y, staged, reversing the
  rows. Framebuffer objects, pbuffers and siblings are never flipped
  (Open decision 8): a sibling samples storage row 0 at t = 0, as a
  dma-buf texture does on Linux, which keeps render-to-texture and
  sampling an identity (ES 2.0.25 §4.4.3). EGL window surfaces arrive with
  slice 5 Tasks 9 and 10; until then no target is flipped.
- **Evidence.** Stream: `bo_ops_round_trip`, `rejects_version_16_stream`,
  `reported_uniform_vectors_254_222`. Executor:
  `surface_color_renders_into_listed_bo`, `stream_using_unlisted_bo_faults_eacces`,
  `sibling_sampler_params_per_context`, `draw_sampling_a_sibling_needs_its_bo_listed`,
  `respecify_orphans_sibling`, `surface_color_size_mismatch_einval`,
  `depth_shared_across_frame_bos_by_anchor`, `anchor_never_written`,
  `faulted_run_bo_writes_zeroed`, `zero_failure_faults_device`. Driver:
  `gles::image_tests` and the `flip_*` cases of `gles::draw_tests`;
  emitter: `emit::tests::flip_*`, each validated by glslang, and the emit
  oracle (1,795 programs). Node: `faulted_run_bo_writes_zeroed` over the
  WebGL 2 double (another context's sampling and readback, and the BO's
  texture, all zero) and `egl_image_shares_a_kgpu_bo_between_processes`
  (`programs/kgpu-egl-image.c` on a display machine). Browser:
  `kgpu-egl-image.spec.ts` on Firefox, WebKit and Chromium.

### KMS display records and vblanks

Slice 5 Task 8a (rulings G1, G6, G8 and G13) moves a kgpu display
machine's KMS effects into the kgpu ring. The presenter that draws them
is Task 8b ([below](#the-presenter-and-the-display-sink)); no host
presenter ever sees a kgpu BO.

- **Records, not imports.** On a display machine the commit engine's
  apply step (`dri/atomic.rs`, `HostEffects::publish_display`) queues a
  `Display` record whose payload is a `kgpu::DisplayOp` where any other
  machine calls `host_kms_set_fb`, `host_kms_set_gamma` and
  `host_kms_cursor`: `Scanout` (a kgpu BO by its BO entry, or a CPU BO by
  its group storage's READ extents, laid out as ADDFB2 gave it),
  `Dark`, `Gamma` (256 entries or none) and `Cursor`. RMFB of the
  scanned-out framebuffer and closing its file queue `Dark`, a delayed
  cursor release a hidden cursor. `host_kms_addfb` and `host_kms_rmfb`
  are never called, and the cursor plane exists whatever the host's
  cursor transport (`kms_cursor_supported`). Each record's seqno is the
  kernel's display sequence, from 1, assigned when the engine notes it
  (`kgpu::note_display`).
- **Ring order (G8).** The device queues the noted records at its next
  entry (every kgpu entry, the settle pass each completed syscall ends
  with, and the end of every channel dispatch,
  `ProcessTable::kgpu_queue_noted_display`), after the BO changes noted
  with them and after every submission
  committed before the commit applied, so a flip never overtakes the
  rendering it shows. A plane's in-fence or implicit writer that is kgpu
  work is therefore satisfied by ring order for display records
  (`blocks_latch`); any other pending fence still holds the commit.
  WHY the dispatch end too (slice 7 Task 2): a blocking atomic commit
  applies and then parks its caller (EAGAIN) until the vblank that
  completes it, and the host runs no settle pass for a parked call. On a
  display machine that vblank is the GPU worker's, and the worker starts
  at the first kick, so a program whose only GPU work is its commits
  (wlroots' pixman renderer, `kgpu-atomic-dumb`) waited forever for a
  record that sat noted. `note_display` raises a lock-free flag, and the
  dispatch end takes the kernel lock only when it is set
  (`kgpu::take_display_noted`), so an ordinary system call pays one
  relaxed atomic load.
- **Vblanks.** The GPU worker runs the display's `VblankClock` (display
  frames where `vblankFrameScheduler` allows them, else its timer, and
  always its timer on Node and over the null backend) and calls
  `ge_vblank` at each, inside its one executor guard. It runs the clock
  only while the executor says so (`ge_clock`, review M4): while the
  kernel's last `DisplayOp::Clock` said on, or a record waits for the
  vblank that applies it. The kernel sends `Clock` when its need changes
  (`KgpuDevice::note_clock`): it needs vblanks while the CRTC is lit,
  since Linux's counter and `WAIT_VBLANK` run only then, or while a
  commit is pending. WHY: a display machine whose CRTC never lights (a
  GL-only program) would otherwise pay an executor call, a doorbell and a
  kernel entry 60 times a second for its whole life; the kernel worker's
  own pump starts only at the first scanout for the same reason. The executor
  applies the records received since the last vblank to its device CRTC
  (`Executor::display`) and answers one `Vblank` completion with the
  highest display sequence applied. Its `time_us` is on the kernel
  worker's `performance.now()` timeline (`kernelTimeOrigin`), and
  `KgpuHost` replaces it with the vblank's age when it delivers it, as
  the kernel worker's own pump passes `kernel_vblank_elapsed` an age.
  `dri::retire_kgpu_vblank` ticks the counter and retires flips, events
  and `WAIT_VBLANK` as `retire_vblank` does, but completes the pending
  commit only once its last record has been applied: a commit behind
  the GPU worker's backlog stays pending. A vblank for another CRTC, or
  claiming a record never queued or not yet drained, is malformed.
- **Coalescing (review M3).** Legacy commits (SETCRTC, SETGAMMA,
  `MODE_CURSOR`) apply at once, unpaced, so a master can note records
  faster than the GPU worker drains them. A record therefore replaces
  every undrained record of its plane (primary, cursor, color stage):
  the executor would only have overwritten it at its next vblank. The
  replaced record's own hold ends, the holds it was to end pass to its
  replacement, and a commit whose record was replaced completes when the
  replacement is applied. At most one record per plane waits, and each
  plane has one note slot, so noting never allocates; queueing reserves
  first, and a record that cannot get memory stays noted and is tried
  again at the next entry, its commit pending meanwhile.
- **BO lifetime (review focus 5).** A record holds the kgpu BO it shows
  (a kernel reference taken when it is noted) or the CPU BO's storage,
  until a later record of its plane has been applied. RMFB, `GEM_CLOSE`
  and exit therefore never end a BO the display may still show, and its
  `BoDestroy` follows the replacing record in the ring.
- **Down mode (G6).** While a display machine's kgpu device is down or
  resetting, `KgpuHost`'s `onDown` starts the kernel worker's own timer
  `VblankClock`, which calls `kernel_vblank_elapsed` and presents
  nothing; it completes every pending commit, since no executor exists
  to apply records, so flips, events, out-fences and `WAIT_VBLANK` keep
  completing. `onUp` stops it once a worker serves again. The kernel,
  not the host's timer, decides whether such a tick counts: on a display
  machine `retire_vblank` ignores a host vblank unless the device is down
  (`kgpu::device_down`), so a tick that races the restart (after the
  replay is queued, before `onUp`) can neither complete a flip whose
  record the executor has not applied nor count a vblank twice. The device
  queues no display record while down, and the restart replay sends the
  live BOs and then the current scanout (or dark), color stage and
  cursor before any new work.
- **No renderer (G13).** A display machine on a host with no WebGL 2
  still runs a GPU worker, over the null backend, for its records and
  vblanks; it reports itself with `kernel_kgpu_executor_ready` instead
  of setting the renderer, so context creation still answers `ENODEV`.
  The worker starts at the first kick (the first record), once the
  memory group it addresses exists.
- **Stats.** The kernel worker writes stats slots 5, 6, 8 and 9 (commit
  count, last frame interval, master pid, scanning:
  `kernel_kms_crtc_scanning`) after each kgpu or down-mode vblank, and
  retries the callers the vblank released (`kernel_kms_take_vblank_wake`).
  Slots 0 to 4 and 7 belong to the presenter (Task 8b, below).
- **Tests.** Kernel (`dri/kgpu/display_tests.rs`):
  `display_machine_queues_scanout_not_host_import`,
  `flip_record_follows_render_submit_in_ring`,
  `flip_completes_at_vblank_applying_its_seq`,
  `vblank_behind_backlog_delays_flip`,
  `vblank_for_an_undrained_record_is_refused`,
  `kgpu_writer_fence_does_not_delay_latch`, `dark_crtc_queues_dark`,
  `gamma_record_carries_lut`, `scanout_holds_bo_until_replacement_applied`,
  `restart_replays_display_state` and
  `submit_parked_on_out_fence_completes_while_device_down`. Executor:
  `display_records_apply_in_ring_order`,
  `vblank_reports_highest_applied_seq`,
  `malformed_display_record_faults_device`. Node
  (`host/test/kgpu-display.test.ts`, null backend):
  `kms_dumb_flips_at_the_gpu_workers_vblanks` (`programs/kgpu-kms-dumb.c`),
  `flip_completes_while_device_down` and
  `vblank_scheduler_skips_raf_on_webkit`.
- **The KMS test suites on a display machine (slice 6 ruling H10).**
  `KANDELO_TEST_KGPU_DISPLAY=1`, or a test's `kgpuDisplay: true`, makes
  the shared Node test helper (`host/test/centralized-test-helper.ts`)
  boot a display machine with a memory group and run each wasm32 test
  program, and each of its exec targets, grouped: the SDK translator
  converts them as the resolver makes a package's `shared_memory_from`
  output, and the image holds every target's grouped module at the path
  the shell composer uses. The GPU worker then has the group's backing,
  so its vblanks complete the programs' flips. A grouped display run
  fails if any kgpu or GPU worker diagnostic is said, or if the GPU host
  reset or kept down a worker it started. The `dri-kms-*` and other
  `dri-*` suites pass that way. That is worker-thread mode only: in
  main-thread mode (a test's `io` or `onKernelReady`) the helper still
  runs the program ordinary on a display machine with no memory group,
  so the device stays down and the kernel worker's down-mode timer
  completes flips, as before slice 6. A wasm64 program also runs ordinary
  on the display machine with its device down (memory groups and kgpu are
  memory32 only), keeping slice 5's coverage of wasm64 KMS programs
  there. Old-stack GL programs keep an ordinary machine, since a display
  machine refuses them.
  `vblanks_from_live_gpu_worker` (`dri-kms-pageflip.test.ts`) pins the
  source: 60 flips of `programs/kgpu-kms-dumb.c` complete while one GPU
  worker runs with no reset, and their median interval per vblank is
  within 0.5 ms of 60 Hz. `old_stack_gl_refused_on_display_machine`
  (`dri-kms-gl-attach-ordering.test.ts`) pins G1's refusal end to end: an
  old-stack `eglCreateContext` fails with `EGL_BAD_ALLOC`, errno `ENODEV`,
  and one kernel log record. The same program makes its context on an
  ordinary machine.

### The presenter and the display sink

Slice 5 Task 8b (rulings G2 and G13, review I7) draws the display in the
GPU worker. Rust decides every frame; the shell performs WebGL, canvas
and `ImageBitmap` effects only.

- **When a frame is drawn** (`crates/gpu-executor/src/presenter.rs`). At
  each vblank, after applying the display records, the executor draws a
  frame if the screen changed: a scanout, dark, cursor or gamma record, a
  different display size, or a context run that wrote the BO the plane
  or the cursor shows (`run_write_bos`). A CPU plane or cursor counts as
  changed at every vblank, since its bytes are guest memory that changes
  without a record (the kernel worker's presenter also reads the whole
  plane each vblank). WHY not every vblank for a kgpu scanout: a frame
  costs a draw, a `transferToImageBitmap` and two `postMessage` hops
  (Open decision 3), and an unchanged one shows nothing new.
- **One device run.** The uploads and the draw are one device run (G4):
  every context run before it has ended with its check, so nothing a
  refused call taints reaches the frame, and a refusal inside it faults
  the device, never a context. `ge_vblank` then answers the device fault.
- **CPU planes never pass through executor memory (review I7).** The
  executor passes the plane BO's extents; the shell copies the scanout
  rectangle's rows straight from the group backing into a staging buffer
  it reuses, and uploads them as `crate::scanout` decides for the fourcc:
  the four 32-bit RGB orders as `RGBA8UI`, `RGB565` as `R16UI`, `R8` as
  `R8`, `GR88` as `RG8`, the four 2101010 orders as `R32UI` and the two
  16161616F formats as their bits in `RGBA16UI`. One fragment shader
  unpacks each exactly as `host/src/dri/scanout-format.ts` does: integer
  formats, 10-bit channels and half floats in integer arithmetic (a half
  is decoded from its bits, so NaN shows as 0 without relying on `isnan`
  or on a float texture keeping NaN and Inf; `reduce_half_bits` is checked
  against the float reference for all 65,536 halfs), and `R8` and `RG8`
  from unorm texels. Every channel is reduced to 8 bits. It blends the
  cursor as premultiplied source-over (`round(src + dst * (255 - a) /
  255)`, `kms-gamma.ts` `compositeKmsCursor`), then applies the gamma LUT from a 256x3 `R16UI`
  texture as `drm_color_lut_extract` to 8 bits does. A kgpu cursor (a
  GL-rendered GBM cursor, Task 8a review C1) is sampled from its BO.
- **The display.** The frame is the GPU worker's canvas's default
  framebuffer, resized to the display size `setKmsDisplaySize` reported
  (forwarded by `KgpuHost` as `display-size`), else the mode's size. The
  mode is letterboxed into it with its aspect (`backend::letterbox`,
  computed in Rust), black around it, each pixel mapped nearest; every
  pixel of the display is drawn. The frame is taken with
  `transferToImageBitmap()` in the same call.
- **Nothing else touches the default framebuffer.** Between runs GL holds
  an incomplete sentinel framebuffer object, never the default one
  (`webgl2-backend.ts`). A guest framebuffer bind WebGL refuses binds
  the sentinel, and the binding cache records it, so the run's later
  clears, draws, reads and copies fail with
  `INVALID_FRAMEBUFFER_OPERATION`, which the run's check reports, and
  touch nothing. An attach after a refused bind is skipped, so the
  sentinel never gains an image. Deleting any framebuffer binds the
  sentinel again, since WebGL binds the default one when a bound
  framebuffer is deleted, and a failed check replaces the sentinel with
  a fresh one. Only `present` binds null, and binds the sentinel before
  it returns.
  Each present overwrites every pixel and takes the frame at once, so
  nothing persists from one frame to the next.
- **Relay and backpressure.** The shell posts `{type: "frame", sequence,
  bitmap, mode, viewport}` on the session port (bitmap transferred; null
  over the null backend). `KgpuHost` relays it to `gpuDisplay.port` and
  the sink's acknowledgement back, writes stats slots 0 to 4 and 7
  (frames, last time, width, height, draw µs, presenter 4) and drops a
  failed session's frames. Slots 10 to 15 hold the CRTC's mode and the
  rectangle of the display-sized frame it fills, as the presenter
  letterboxed it (Rust GPU slice 6 Task 4): the page maps pointer input
  through them to mode pixels (`kmsPointerGeometry`,
  `kmsClientToModePixel` in `web-libs/kandelo-session/src/kms-pointer.ts`)
  and the Modeset pane's status names the mode, so TypeScript never
  re-derives the letterbox. The slots carry no generation: an event read
  while a resize or mode change is being written can pair a new frame
  with the old rectangle (or the reverse) and land a few pixels off. The
  next event reads them whole, so this is a known one-event race, left
  without a seqlock (the 64-byte stats buffer has no free slot; Task 4
  review Minor 1). The shell tells the executor whether the last frame was
  acknowledged, and the executor draws none until it is: frames are
  skipped, never queued, and vblanks go on (review focus 4). A machine
  with no display port acknowledges each frame at once.
- **The sink.** `attachKgpuDisplaySink(canvas, port)`
  (`host/src/kgpu/display-sink.ts`) shows each frame newer than the last
  with a `bitmaprenderer` context and acknowledges it; a stale one is
  closed unseen.
- **Display machines in the session and app (Rust GPU slice 6 Task 3,
  rulings H3 to H6).** A profile asks for a display machine with the
  `kgpu-display` runtime feature, which needs `kms` and
  `executionBackend: "memory-group"` and excludes `kms-gl-scanout`. The
  request is the image's; the grant is the embedder's:
  `constructMachineKernel` (`web-libs/kandelo-session/src/kgpu-display.ts`)
  builds `BrowserKernel` with `gpuExecutorUrl` and `gpuDisplay` only when
  the deployment serves the executor (the app's
  `@kandelo-gpu-executor32-wasm` module, which a build without
  `kandelo_gpu_executor32.wasm` cannot resolve) and enables a memory
  group, and otherwise fails the boot before any kernel exists ("this
  computer needs the kgpu GPU executor, which this deployment does not
  serve"). The session keeps the channel's other port
  (`LiveKernelHost.attachKernel(kernel, { kgpuDisplay })`, then
  `kmsDisplayKind()` is `"kgpu"`). `attachKmsDisplay` attaches the sink to
  the pane's canvas once per canvas, never transfers it and mounts no
  cursor plane (the executor composites the cursor); it registers the
  pane's stats with `kmsAttachStats` and always forwards the pane's size,
  which the boot waits for as a `kms-gl-scanout` boot does. Replacing,
  detaching or halting the kernel detaches the sink and closes the port.
  Every terminal is ordinary, including the one a user lands in after the
  machine's command exits (maintainer ruling 2026-12-02, revising H6, which
  grouped the terminals: a grouped terminal can exec only programs with a
  grouped output, so `find`, `less`, `tar` and most other packages failed
  there with `ENOEXEC`). The machine's command and its dock actions start
  grouped in their own right instead: `KernelHost.startMachineProgram`
  spawns the machine terminal's login shell with the memory-group backend
  and has it `exec` the command, so no shell stays behind the program, and
  when the program exits the terminal's after-exit program, on a display
  machine the same automatic login as a new terminal's, starts ordinary
  (`applyMachineTerminalBackend`). Because the program replaced the shell
  that would have waited for it, `$?` in that after-exit shell is not the
  program's status; the boot log reports it instead (`<command> exited
  with status N`), from the status the kernel gave at the process's exit,
  which `startMachineProgram` resolves with under `untilExit`, without
  waiting for the after-exit prompt (a session longer than that wait's
  300 s still reports). The command is written as `exec <command> || exit
  $?`: an interactive shell prints a failed exec's error and a new prompt
  instead of exiting, so the shell exits with exec's status (127, 126) and
  the kernel's report covers that failure too. A dock action on the
  machine terminal stops the display's owner and starts its command that way, ending the
  shell left there if the program had already exited. Every other KMS
  launch is grouped too (`launchBackendOnMachine`: Activities, package
  sessions and `kandelo-page-terminal --display=kms` requests, each in a
  grouped terminal of its own; a dock action on such a terminal refuses
  one that is not grouped). A GL program typed in an ordinary terminal
  fails `eglInitialize` with the driver's one `EOPNOTSUPP` line, which
  names the dock and `kandelo-page-terminal --display=kms COMMAND` as the
  ways to start it grouped. Slice 7 is to let an exec of a GL program join
  a group by itself. A framebuffer
  (`/dev/fb0`) launch uses no GL and stays ordinary: fbdoom, DOSBox, the
  retro emulators and FFmpeg's fbdev output have no grouped output, and a
  grouped exec of them fails with `ENOEXEC` (slice 6 review I2). The
  Doom Activity runs on the modeset computer on Firefox, Chromium and
  WebKit (`kandelo-kgpu-demos.spec.ts`, "a framebuffer Activity runs on a
  kgpu display machine"). Activities do not cross machine kinds: a
  `kgpu-display` profile's Activity on another machine, and an old-stack
  `kms` profile's Activity on a display machine, are unavailable with the
  reason; framebuffer Activities stay available everywhere. The Modeset pane labels presenter 4
  `kgpu`. Tests: `web-libs/kandelo-session/test/kgpu-display.test.ts`,
  `apps/browser-demos/pages/kandelo/panes/kms-status.test.ts`.
- **Node and the null backend (G13).** The null backend draws nothing
  but counts a present as a frame with no bitmap, so the whole frame
  path runs on Node. A WebGL 2 factory with no presentable canvas (the
  test double) answers no frame.
- **Tests.** Executor: `presenter_redraws_only_on_change_for_kgpu_bo`,
  `sink_not_ready_keeps_the_change_for_later`,
  `scanout_decode_for_every_addfb2_format`,
  `cpu_scanout_never_copies_into_executor_memory`,
  `gamma_lut_upload_on_change_only`, `cursor_composited_with_hotspot`,
  `presenter_draws_after_the_context_run_is_checked`,
  `present_failure_faults_device`, `letterbox_keeps_the_mode_aspect`.
  Node: `refused_bind_never_reaches_the_display` (the WebGL 2 double),
  and in `kgpu-display.test.ts` `sink_backpressure_skips_frames`,
  `acknowledged_frames_keep_coming` and `hidden_page_keeps_vblank_rate`.
  Browser (`apps/browser-demos/test/kgpu-kms.spec.ts`, Firefox, WebKit
  and Chromium): the dumb buffer's colors with gamma and the cursor,
  exactly, flips at 60 Hz, and the format matrix
  (`kgpu-kms-dumb --formats`) against `scanoutRgba`. Frame pacing and
  relay cost: `docs/measurements/2026-11-30-kgpu-present.md`.

### Error checks once per context run

Every kgpu context shares the worker's one WebGL 2 context, so a GL error
flag one context's refused call leaves must never be read in another
context's work. The executor checks once per *run*: the work of one owner
since the last check (slice 5 ruling G4, F14). The owner is a context, or
the device itself (fence insertion, polls and deletion now; BO storage and
the presenter in later tasks).

- **When.** The executor calls `Backend::check` when the next record
  belongs to another owner, before `ge_flush` returns, before and after
  each device run, and after each call whose result it branches on: reads
  (`ReadPixels`, `BufferRead`, the reads of a converting sub-copy), the
  blit probe that falls back to a copy through memory, and program
  creation. No other call asks WebGL anything: a refusal stays pending as a
  GL error flag until the run's check.
- **What a check means.** `drain_errors` (`crates/gpu-executor/src/backend.rs`)
  reads `getError` until `NO_ERROR`, at most 16 times, so no flag survives
  into another owner's run; a 17th is itself a fault. Any
  `OUT_OF_MEMORY` is `ENOMEM`, any other flag `EPROTO`, and a lost renderer
  `EIO`. The policy is Rust's; the shell's `get_error` import only reads one
  flag.
- **Who is charged.** A failed context run faults its context with that
  errno, and the GPU worker's console gets one line:
  `kgpu: context <c> refused a call in seqno <a>..<b>, commands <i>..<j>: <errno>`.
  Submits of that context in the run answer `ContextLost`, not `Retired`.
  A context whose run the next record's owner change faulted is answered
  before that record (`ge_handle` writes up to two completions). A failed
  device run faults the device: `ge_handle`, `ge_flush` and `ge_poll`
  answer `GE_DEVICE_FAULT` (`u32::MAX`), the shell reports the worker
  failed, and the kernel resets the device. Device work is never charged
  to a context (review I1).
- **Nothing a refused call taints escapes before its check (review C1).**
  The backend caches the bindings GL holds (`held`), and a refused bind
  would leave that cache naming a binding GL never made. So at the end of
  every context run the executor has the backend bind nothing at every
  cached point (`release_bindings`: program, vertex array object, array
  and copy buffers, the element bindings of the default vertex array
  object and of the upload one every context stores element buffers
  through, the texture units in use, framebuffers and the renderbuffer).
  A context's own vertex array object keeps its element binding, which is
  that object's state and which only it binds. A destroy's and a fault's
  deletions bind shared objects too, so a release follows them. A refused
  bind in the next run then leaves only that run's own object, or
  nothing, bound, never another context's, and the next call binds
  afresh. After a failed check the backend also forgets its cached
  fixed-function state and current attribute values, so a refused call
  there cannot leave the next draw skipping state GL never took. A
  renderer that still answers errors after the 16 flags one check drains
  is broken: the 17th faults the device, not the run's context, and
  `checkEachCall` drains the same way. A run's readbacks are staged in the shell and
  posted only when the executor reports its check passed (`run_checked`);
  a failed run's are dropped, and `aux` counts only posted readbacks. The
  check before a write into a BO a submission lists arrives with BOs
  (slice 5 Tasks 6 and 7), and with it the zeroing of every BO a faulted
  run wrote (`Executor::fault_run` is the hook).
- **Debugging.** `GpuWorkerInit.checkEachCall` makes the backend read
  `getError` after every call and keep each flag for the executor's next
  drain, at most once, as GL itself holds a flag (so many refusals of one
  run still fault its context, not the device); a call that left one
  answers `-EPROTO`, so the executor checks
  there and the diagnostic's command range ends at that call. It changes
  only how precisely a refusal is located, never which context faults or
  its errno.

The cost: a uniform upload and a draw went from 12 to 65 µs a pair to
0.6 to 1.4 µs, within spread of no checks at all, and the null-bind costs
nothing measurable
([kgpu run check](measurements/2026-11-30-kgpu-run-check.md)).

### The Node boundary

On Node the same kernel device, `KgpuHost`, GPU worker and executor run,
with the worker on `worker_threads` (`host/src/kgpu-node.ts`). Node has no
WebGL 2. Unless the embedder passes `NodeKernelHostOptions.kgpuWebGL2Factory`,
a module whose `createWebGL2Context()` returns `{ gl, canvas }`, the
renderer is never set and context creation answers `-19`. The device does
not pretend to draw. `host/test/kgpu-host.test.ts` runs the whole path on
Node against a WebGL 2 test double. It covers backpressure, pins held
across exit, worker crash and reset, and the no-renderer answer, and runs
the userspace driver's programs: a clear and readback, a fork child that
reinitializes EGL, the no-renderer answer, a scissored and masked clear
of a depth-stencil pbuffer, a renderer below the driver's limits, and a
worker crash during `eglInitialize`'s device probe.

### Userspace driver (slice 2)

`crates/kandelo-gl` is the guest side of the Rust GPU driver: one no_std
Rust crate (core and alloc) built as one wasm32 static library,
`local-binaries/libkandelo_gl.a`, that defines both the EGL and the GLES2
entry points with the Khronos signatures. `crates/kandelo-gl/build-archive.sh`
builds it with LTO, and `scripts/build-programs.sh` builds it before linking
the `programs/kgpu-gl-*.c` and `programs/kgpu-egl-*.c` programs against it
instead of the old-stack `libEGL.a`/`libGLESv2.a`. It is not in the sysroot:
`-lEGL`, `-lGLESv2`, `egl.pc` and `glesv2.pc` still name the old stack
until slice 8. The library allocates with the program's musl `malloc`, and
a panic writes `kandelo-gl: panic: <message>` and calls `abort()`. Its only
host import is `kandelo.kgpu.v2.__kandelo_kgpu_v2` (since slice 5 Task 4;
`host/test/kgpu-gl-link.test.ts` checks the linked program's imports). The
kernel still serves `kandelo.kgpu.v1` for older programs until slice 8.

All EGL and GL state lives in the process and is validated there. The
driver calls kgpu to create and destroy contexts, submit, wait, ask a lost
context's status and export a submission's fence as a `sync_file`.
Queries (`glGet*`, `glGetError`, `glGetString`, `eglQuery*`,
`eglGetConfigAttrib`) and state setters make no kgpu call. A call waits
only where the GPU must answer or a bound requires it:
- `glReadPixels`, `glFinish`, `eglClientWaitSync` (for its timeout; a zero
  timeout only polls) and `eglInitialize`'s device probe wait for their
  answer.
- The submission throttle (ruling F15, command buffers below): a flush
  that finds eight streams, or more than 16 MiB of staging, held arms a
  wait on the newest held submission whose retirement brings both back
  under the limits, and the entry point makes it before returning. It
  takes only the throttle of its own thread's current context, so a
  throttle armed by another context's flush waits for that context's own
  next call.
- The swap throttle (ruling G11): `eglSwapBuffers` on a GBM or Wayland
  window first waits for the swap two before it.
- On a Wayland window, the swap at interval 1 waits for the previous
  frame callback, and reserving a free front (`_wpk_wlegl_prepare_present`)
  dispatches until the compositor releases one. On a GBM window a frame
  with no free slot is not waited for: its draws are skipped and the swap
  is `EGL_BAD_ALLOC`.

`glFlush`, `eglWaitClient` and a pbuffer's `eglSwapBuffers` submit and wait
for nothing but the submission throttle.

One spin lock guards the shared state, and each of those waits runs with
it released: the throttle and sync waits after the entry's locked
section, the swap throttle, frame callback and front reservation before
the swap takes it, and window releases after it (`gles::call`). A
zero-timeout poll never parks, so it may run under the lock.

One wait still happens under the lock: the kgpu submit itself. A v2
submit parks in the kernel until a foreign implicit fence of a BO it
lists signals (ruling G8: one ring order does not satisfy, such as the
KMS out-fence of a BO on screen) or until the outbox has room (Ruling
R13), and while it parks the process's other threads spin at the lock.
The submit stays under the lock because a submission takes its sequence
number, and its place in its context's order, in the locked section that
queued it: `glFinish`, fence syncs, `glReadPixels` and the throttle read
the sequence number right after the flush, and another thread may flush
the same context (`gl_image_in` flushes an image's exporter), so issuing
outside the lock could reorder one context's submissions. A non-blocking
submit the driver could retry without the lock needs a kgpu ABI flag,
which waits for slice 8's ABI batch. The park does not deadlock the
process: what ends it needs no thread of the process to take the lock.
The GPU worker drains the outbox, the kernel restarts a lost device, and
kgpu fences of any process's submissions are ring-ordered, so no submit
parks on them. A foreign fence signals from its own source: a KMS
out-fence at the vblank after a flip already queued, a software timeline
when its timeline advances, a host GL fence when the host's work ends.
None of these needs a GL call. A caught signal ends the park with
`EINTR`, and the driver runs the handler and re-issues the submit. The
driver lists no frame KMS shows for writing, since a swap detaches it.
A program could still hang this way only by making the event that
signals the fence wait for one of its own threads' GL calls: rendering
into a dma-buf image of a BO it still scans out, say, and leaving the
flip that releases it to a thread that first draws the next frame.

**EGL.** There are three kinds of display. The surfaceless platform's:
both `eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA,
EGL_DEFAULT_DISPLAY, NULL)` and `eglGetDisplay(EGL_DEFAULT_DISPLAY)` return
it. One GBM display per live `gbm_device` and one Wayland display per live
`wl_display` (slice 5 Tasks 9 and 10; see EGL on GBM and EGL on Wayland
above). Each display's `eglInitialize` probes the device: it creates one kgpu context, waits for an empty
submission on it, and destroys it. `-ENODEV` (no renderer) and
`-EOPNOTSUPP` (outside a memory group) from the create leave the display
uninitialized with `EGL_NOT_INITIALIZED` and no diagnostic. A failed wait
leaves it uninitialized with one diagnostic: the executor refuses every
context of a renderer below the driver's limits, and the kernel reports
that loss to the wait as `-EIO` (`kandelo-gl: eglInitialize: GPU context
lost`). The client
extensions are `EGL_EXT_client_extensions EGL_EXT_platform_base
EGL_MESA_platform_surfaceless EGL_KHR_platform_gbm EGL_MESA_platform_gbm
EGL_KHR_platform_wayland EGL_EXT_platform_wayland`. Each platform is served
by both forms of the platform entry points: the core
`eglGetPlatformDisplay` and `eglCreatePlatformWindowSurface`, and
`EGL_EXT_platform_base`'s `eglGetPlatformDisplayEXT`,
`eglCreatePlatformWindowSurfaceEXT` and
`eglCreatePlatformPixmapSurfaceEXT`, which take `EGLint` attributes
(slice 7 Task 1; wlroots requires them). Neither pixmap form makes a
surface: no platform has native pixmaps. The display extensions
(`egl/display.rs`) are surfaceless and no-config contexts, create-context
robustness, the three sync extensions (`EGL_KHR_fence_sync`,
`EGL_KHR_wait_sync`, `EGL_ANDROID_native_fence_sync`), `EGL_KHR_image_base`,
dma-buf import with modifiers, and the three GL-object image extensions.
Every config has the ES2 renderable type and conformance, in three depth
and stencil pairs, 0/0, 24/0 and 24/8, and a surface's executor storage
has its config's depth and stencil buffers. The surfaceless display has
three, IDs 1-3, RGBA8 with pbuffer surfaces only. A GBM display has six:
IDs 1-3 ARGB8888 and 4-6 XRGB8888 (alpha 0), each making windows and
pbuffers. A Wayland display has six too, but only the alpha-less 4-6
make windows (XBGR8888); 1-3 make pbuffers only. Only the surfaceless
configs have `EGL_SWAP_BEHAVIOR_PRESERVED_BIT` (ruling G11).
`eglChooseConfig` applies the EGL 1.5 Table 3.4 defaults, which are a
window surface and an ES 1 renderable, so on the surfaceless display a
program must ask for `EGL_SURFACE_TYPE, EGL_PBUFFER_BIT` and
`EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT` to get one; the smallest depth and stencil sort first. Pbuffers follow §3.5.2: the size defaults to
0x0, which is valid and is backed by 1x1 executor storage, and a size over
4096 is `EGL_BAD_ALLOC` unless `EGL_LARGEST_PBUFFER` clamps it. A pbuffer's
executor surface is created in the kgpu context it is first made current
with. Contexts are ES 2.0. The error, the bound API and the current context
are per thread (§3.12). Destroying a current context or surface, or
terminating the display, defers deletion until it is no longer current
(§3.7.3, §3.2). `eglSwapBuffers` on a pbuffer submits the queued commands
and has no other effect (§3.10.1). `eglWaitClient` submits without waiting:
the driver's native rendering is the kgpu ring itself, which orders it.
`eglWaitGL` is `eglWaitClient`, and `eglWaitNative(EGL_CORE_NATIVE_ENGINE)`
returns `EGL_TRUE` without a flush.

Every EGL 1.4 function is defined, plus EGL 1.5's `eglGetPlatformDisplay`.
The surfaceless platform has no native windows or pixmaps
(EGL_MESA_platform_surfaceless), so `eglCreateWindowSurface` on it is
`EGL_BAD_NATIVE_WINDOW`; GBM and Wayland displays make windows (above).
No display has pixmaps, so `eglCreatePixmapSurface` and `eglCopyBuffers`
are `EGL_BAD_NATIVE_PIXMAP`. `eglCreatePbufferFromClientBuffer` is
`EGL_BAD_PARAMETER`, since no client buffer type is supported. The config
binds to no texture, so `eglBindTexImage` and `eglReleaseTexImage` are
`EGL_BAD_MATCH` (§3.6). `eglSurfaceAttrib` sets `EGL_MIPMAP_LEVEL` (no
effect without a texture), `EGL_MULTISAMPLE_RESOLVE_DEFAULT` and either
swap behavior where the config allows it: the surfaceless configs have
`EGL_SWAP_BEHAVIOR_PRESERVED_BIT`, since a pbuffer swap changes nothing,
and the GBM and Wayland configs lack it (ruling G11). The configs lack the box-resolve bit, so
`EGL_MULTISAMPLE_RESOLVE_BOX` is `EGL_BAD_MATCH` (§3.5.6).

**GLES2.** Every function in `gl2.h` is defined, so a program that links
all of GLES 2.0, such as dEQP, links. Each context models the whole GLES
2.0.25 context state, tables 6.2 to 6.24 except the contents of objects:
every capability, blending, depth, stencil, culling, polygon offset,
scissor, viewport, depth range, write masks, clear values, line width,
hints, sample coverage, pixel store alignments, the active texture unit,
the binding points held as names, each of the 16 vertex attributes, and
the fixed implementation values. The state calls (`glEnable`,
`glBlendFunc`, `glStencilFuncSeparate`, `glVertexAttribPointer` and the
rest) validate as §2-§5 require, and `glGet*`, `glIsEnabled` and
`glGetVertexAttrib*` answer from the model with the §6.1.2 conversions: a
Z+ stencil mask of all ones reads back from `glGetIntegerv` as `i32::MAX`,
the nearest value an integer holds, and a query of a stencil reference
clamps it to the stencil bits (§4.1.4). Binding an unused name creates the
object (§2.9, §3.7.13, §4.4); a texture keeps the target it was first
bound to. A bound framebuffer object's bits are its attachments' when it
is complete, and 0 when it is not (§4.4.6 leaves them undefined).
`glUseProgram(0)` is valid; the program objects it takes are described
below (slices 4a and 4b).

Textures have their whole model (`gles/texture.rs`, `gles/format.rs`): each
object's target, every face and level's width, height, format and type,
and its four parameters, with the two default textures (name 0) shared by
every unit and the names `glGenTextures` reserved until bound. GLES 2.0.25
§3.7 defines each error but no order among them; the driver checks enums
first, then values, then operations, so a call with several faults records
the first of those that applies: an image target other than `TEXTURE_2D` and the six cube
faces, or a format or type outside Tables 3.2 and 3.3, is
`GL_INVALID_ENUM`; an internal format outside Table 3.8, a level outside
0 to 12, a size above 4096 shifted by the level, a non-power-of-two size
above level 0, a nonzero border or a non-square cube face is
`GL_INVALID_VALUE`; a pair Table 3.4 does not list, or an internal format
that is not the format, is `GL_INVALID_OPERATION`. `glTexSubImage2D` and
`glCopyTexSubImage2D` on a level never specified are
`GL_INVALID_OPERATION`, a region outside the image is `GL_INVALID_VALUE`,
and copies from an incomplete framebuffer are
`GL_INVALID_FRAMEBUFFER_OPERATION`. A copy reads the bound framebuffer's
color buffer: the default framebuffer's RGBA8 surface, or a framebuffer
object's color attachment. Its components must cover the internal
format's (Table 3.9: from an RGB source only `LUMINANCE` and `RGB`),
else `GL_INVALID_OPERATION`, and a complete framebuffer object with no
color attachment is `GL_INVALID_OPERATION` too (WebGL 2 refuses the copy;
ES 3.0 says so outright). A copied image's type follows the source, as
WebGL 2 chooses the effective internal format of an unsized one (ES 3.0
§3.8.5): `ALPHA`, `LUMINANCE` and `LUMINANCE_ALPHA` are bytes, `RGB` is
`UNSIGNED_SHORT_5_6_5` from a source of at most 5/6/5 bits and bytes from
RGBA8, and `RGBA` keeps the source's type (4444, 5551 or bytes). A copy
into the image the bound framebuffer has attached would read itself, which
§4.4.4 leaves undefined and WebGL 2 refuses: `glCopyTexImage2D` then
re-specifies the image without contents and `glCopyTexSubImage2D` leaves
it. `glCopyTexSubImage2D` clips its rectangle to the color buffer: texels
whose source lies outside are undefined (§4.3.1) and are left as they
were, which WebGL 2's copy does and every step the executor takes for a
copy between component sizes does too. There are no compressed formats, so both
compressed calls are `GL_INVALID_ENUM`. `glGenerateMipmap` is
`GL_INVALID_OPERATION` for a cube map that is not cube complete, and for a
level 0 that is missing, empty or not a power of two in both dimensions;
it gives levels 1 to q level 0's format and type. Deleting a texture
unbinds it from every unit that has it bound. Completeness (§3.7.10) and
§3.8.2's rule that a non-power-of-two texture samples only with
`CLAMP_TO_EDGE` and a filter without mipmaps are computed from the model
for slice 4's draws; neither is queryable. `glGetTexParameter*`,
`glIsTexture` and `glGenTextures` make no kgpu call.

What a texture call encodes is lowered by the driver. A texture gets an
executor name the first time the executor must hold something for it (an
image with an area, or a copy), and only the parameters that differ from
the initial ones follow its `TextureCreate`, so dEQP's per-case reset (0x0
images and the initial parameters on every unit's default textures)
encodes nothing. An upload is repacked from `GL_UNPACK_ALIGNMENT` rows to
tight rows in a staging copy in the driver's heap at the call, so the
program may reuse its memory once the call returns; the copy is held with
its stream until the submission retires, also when the context is
destroyed first (ruling S13, below). If a staging copy cannot be allocated,
the driver polls its held submissions once (zero timeout) to release those
that retired and tries again; a second failure is `GL_OUT_OF_MEMORY`. The
executor holds at most `kgpu_stream::tex::MAX_TEXTURES` (16,384) textures
per context; an image that would need one more is `GL_OUT_OF_MEMORY` in
the driver rather than an executor fault. A sub-image of another type
than its image's is converted to the image's type, since WebGL 2 accepts
only the image's own; GLES 2.0 allows any type that matches the format.
A NULL source for a sub-image with an area is `GL_INVALID_VALUE`, a
Kandelo choice like `glReadPixels`'.

Renderbuffers and framebuffer objects have their whole model
(`gles/framebuffer.rs`): each renderbuffer's Table 6.23 state, each
framebuffer object's three attachment points (Table 6.24), and the names
`glGenRenderbuffers` and `glGenFramebuffers` reserve until bound. Every
call of §4.4 and its queries is implemented. `glRenderbufferStorage`
checks the target and format (`GL_INVALID_ENUM`), then the sizes
(negative or above 4096: `GL_INVALID_VALUE`), then the binding
(`GL_INVALID_OPERATION` with 0 bound). `glFramebufferRenderbuffer` and
`glFramebufferTexture2D` check the target, attachment point and (for a
nonzero object) the renderbuffer or texture target (`GL_INVALID_ENUM`),
then a texture level other than 0 (`GL_INVALID_VALUE`), then the
framebuffer binding and that the object exists with that target
(`GL_INVALID_OPERATION`); with object 0 the target and level are ignored.
`glGetFramebufferAttachmentParameteriv` answers `NONE` for an empty point
and `GL_INVALID_ENUM` for any other pname of it, a renderbuffer's type and
name only, and a texture's type, name, level 0 and cube face (0 for a 2D
texture); with framebuffer 0 bound it is `GL_INVALID_OPERATION`.
`glGetRenderbufferParameteriv` answers a renderbuffer's size, format and
component bits (0 until its first storage).

Completeness follows §4.4.5. A point holds an image that exists, has a
nonzero size, and is renderable at that point, else
`GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT`; nothing attached is
`..._MISSING_ATTACHMENT`; images of different sizes are
`..._INCOMPLETE_DIMENSIONS`. Renderable formats are Table 4.5's and the
`RGB8_OES` and `RGBA8_OES` of `GL_OES_rgb8_rgba8`, which the driver
exposes (Ruling S16: WebGL 2 renders to both, and GLES 2 programs that
render to textures mostly use RGBA bytes), and as textures the unsized
equivalents of those color formats (`RGBA` with `UNSIGNED_BYTE`,
`UNSIGNED_SHORT_4_4_4_4` or `UNSIGNED_SHORT_5_5_5_1`, `RGB` with
`UNSIGNED_BYTE` or `UNSIGNED_SHORT_5_6_5`), which dEQP takes as
color-renderable after Khronos bug 7333 and with the extension. Nothing
else is renderable: luminance and alpha textures are renderable at no
point, and there are no depth or stencil textures. Deleting an
attached renderbuffer or texture detaches it from the bound framebuffer
only (§4.4.3). Another framebuffer keeps the object (ES 2.0.25 Appendix
C.1.3: it stays in use while attached to any container): it still
answers its type and name, stays complete and renders into it, while the
name is free and a new object under it is another object. The driver
holds such an object as an orphan, with its executor object, until the
last attachment holding it is replaced or its framebuffer deleted; then
the executor object is destroyed. WebGL 2
makes depth and stencil attachments that are different images
`FRAMEBUFFER_UNSUPPORTED`, and no GLES 2.0 format is both, so every
framebuffer with both is `GL_FRAMEBUFFER_UNSUPPORTED` (§4.4.5 allows that
for any combination); the driver never calls complete a framebuffer
WebGL 2 would refuse to use. The default framebuffer is complete with a
surface and `GL_FRAMEBUFFER_UNDEFINED_OES` without one. `glClear`,
`glReadPixels` and the copies on an incomplete framebuffer are
`GL_INVALID_FRAMEBUFFER_OPERATION`, and encode nothing.

What a framebuffer call encodes is lowered by the driver. A renderbuffer
gets an executor name with its first storage that has an area, and every
storage after that is encoded; the executor holds at most 16,384 per
context, and storage that would need one more is `GL_OUT_OF_MEMORY`. A
framebuffer object reaches the executor only when a clear, read or copy
uses it while it is complete: its `FramebufferCreate` once, a
`FramebufferAttach` for each point that differs from what the executor
framebuffer holds, and `FramebufferBind`; returning to the default
framebuffer encodes `FramebufferBind` 0. Binding, attaching, deleting
unused objects and every query encode nothing. Deleting an object with an
executor object destroys it, and the driver forgets what the executor
detached. A surfaceless context's framebuffer objects work the same way:
the viewport and clear color are encoded once a framebuffer object is
bound.

Buffer objects have their whole model (`gles/buffer.rs`): each object's
store size and usage (Table 6.3), the names `glGenBuffers` reserves until
bound, and the two bindings. `glBufferData`, `glBufferSubData`,
`glGetBufferParameteriv`, `glGenBuffers`, `glDeleteBuffers` and
`glIsBuffer` are implemented. §2.9 defines each error but no order; the
driver checks enums first (a target other than `ARRAY_BUFFER` and
`ELEMENT_ARRAY_BUFFER`, a usage other than the three GLES 2.0 ones, a
`pname` other than `BUFFER_SIZE` and `BUFFER_USAGE`), then values (a
negative size or offset), then the binding (`GL_INVALID_OPERATION` with 0
bound), then a region past the store (`GL_INVALID_VALUE`). A store larger
than 64 MiB, or one that would need a 16,385th executor buffer, is
`GL_OUT_OF_MEMORY` (§2.9), as is a staging copy that cannot be allocated
after the held submissions that retired are released. A NULL source for a
sub-data region with a size is `GL_INVALID_VALUE`, a Kandelo choice like
`glTexSubImage2D`'s. Deleting a buffer reverts every binding to it in the
current context to 0: both targets and each vertex attribute array's
(§2.9). Queries make no kgpu call. A buffer gets an executor name with
its first store that has a size, so binding, and a zero-size store on a
fresh buffer, encode nothing; data is copied at the call into a staging
copy held with its stream until the submission retires, as for texture
uploads. A store without data is zero-filled; GLES 2.0 leaves it
undefined. The driver keeps a copy of a store's contents
(`Buffer::contents`, its shadow) only where it reads them on the CPU
(slice 4b F6, F7, Ruling F8b): a store specified while bound to
`GL_ELEMENT_ARRAY_BUFFER` is copied, since indexed draws scan their
indices, and a buffer that has a copy keeps one, updated by
`glBufferSubData`. Any other buffer a draw must read on the CPU (a
`GL_FIXED` array, a layout WebGL 2 refuses, or a first use as indices) is
read back once from the executor (`buffer::read_back`: a `BufferRead`
into a WRITE entry, submitted and waited for without the driver lock, as
`glReadPixels` is) and keeps the copy from then on. This saves a second
copy of every vertex buffer for one stall on a rare path.

Draw-time vertex state (`gles/draw.rs`, slice 4b) lowers the GLES 2.0
vertex arrays to the executor's, per generic attribute location, so
attributes a program aliases to one location share it (F3). For a draw of
`count` vertices from `first`, `stage_vertex_range` copies each enabled
array the current program reads that WebGL 2 cannot read in place: client
memory, `GL_FIXED` (converted to `GL_FLOAT`, F6), and a buffer array with
a stride past 255 or a stride or offset that is not a multiple of its
type's size, read from the driver's copy, which `prepare_arrays` reads
back first where there is none. The copy is tight and taken at
the call (F7), so the application may change its memory once the call
returns. `sync_vertex_arrays` uploads each copy into its location's own
staging buffer, an executor buffer the driver owns whose store grows when
a draw needs more, at the byte where a draw from `first` reads vertex
`first`, so arrays read in place and staged ones share one vertex
numbering. It then encodes, location by location, each array, enable and
current value that differs from what the executor holds. An array nothing
reads is not staged and is disabled for the executor, since WebGL refuses
a draw with an enabled array that has no buffer. A staging store past
64 MiB, or a copy that cannot be allocated, is `GL_OUT_OF_MEMORY`.
`index_range` and `max_index` give an indexed draw's vertex range from its
indices.

Draws (slice 4b Task 5, stream version 14). `glDrawArrays` and
`glDrawElements` check, in this order: the mode (`GL_INVALID_ENUM`; for
`glDrawElements` then the index type, `GL_UNSIGNED_BYTE` or
`GL_UNSIGNED_SHORT`, since `GL_OES_element_index_uint` is not exposed), a
negative count or first (`GL_INVALID_VALUE`), an incomplete framebuffer
(`GL_INVALID_FRAMEBUFFER_OPERATION`). With no program in use the draw does
nothing and is no error: ES 2.0.25 §2.10.3 says the results are undefined
"However, this is not an error" (the plan's constraint list named
`GL_INVALID_OPERATION`; the spec wins). Samplers of different types on one
unit are `GL_INVALID_OPERATION` (§2.10.5). A constant-color blend factor
(`CONSTANT_COLOR`, `ONE_MINUS_CONSTANT_COLOR`) against a constant-alpha
one (`CONSTANT_ALPHA`, `ONE_MINUS_CONSTANT_ALPHA`) as the source and
destination RGB factors, which GLES 2.0 allows and WebGL refuses ("Blending
With Constant Color", WebGL 1.0 §6.13, for `srcRGB` and `dstRGB` only;
`kgpu_stream::draw::constant_blend_conflict`), is drawn exactly (ruling
F12, `State::blend_fold`). In such a pair the source RGB factor is a
constant of the blend color. Every emitted fragment shader that writes a
color runs the program's `main` as `_kmain` from a wrapper `main` that
writes the output as `clamp(color, _gFlip.z, _gFlip.w) * _gBlendSrc`,
and the driver sets `_gBlendSrc` (`kandelo_glsl::BLEND_UNIFORM`, a highp
vec4) to that factor's RGB and 1, and sends WebGL `GL_ONE` for the source
RGB factor; the alpha factors are sent as set. Otherwise, and with
blending off, `_gBlendSrc` is 1s. The bounds are the draw target's
(`_gFlip.zw`, the draw-target uniform): [0, 1] for a fixed-point color
buffer, which GL clamps before blending (§4.1.8), and the whole float
range for a floating-point one, which it does not
(`GL_EXT_color_buffer_half_float` §3.8.2). This is exact: the three blend
equations are linear in the source term, and the clamp alone changes
nothing a fixed-point buffer stores. A shader that writes no color
declares no output and no `_gBlendSrc` (GLES leaves the color undefined);
WebGL finds the uniform inactive and the backend ignores its uploads. The
executor refuses a `DrawState` with such a pair (`EINVAL`, stream version
16), so WebGL is never given one. A depth range with near past far, which WebGL refuses (WebGL
1.0 §6.12), is emulated exactly (ruling F11): the driver sends WebGL the
range ordered, and every emitted vertex shader runs the program's `main`
as `_kmain` from a wrapper `main` that then multiplies `gl_Position.z` by
`_gDepth.w`. `_gDepth` (`kandelo_glsl::DEPTH_UNIFORM`, a highp vec4) is
the driver's uniform: GLES's near, far and `far - near` as set, and -1
when near is past far, else 1. Negating clip z makes WebGL's window z,
(f' - n')/2 · (-z) + (n' + f')/2 with n' = far and f' = near, equal
GLES's (f - n)/2 · z + (n + f)/2 (§2.12.1), so depth tests, depth writes
and `gl_FragCoord.z` see GLES's value; clipping (§2.12) is symmetric in z
and polygon offset (§3.5.5) uses |dz|. `gl_DepthRange` (GLSL ES 1.00 §7.5)
is emitted as `_gDepth`'s components (`gl_DepthRange.near` is
`_gDepth.x`); as a whole value it is `_gsgl_DepthRangeParameters(...)` of
an emitter-defined structure, which also stands for the type, so WebGL's
built-in, which holds the ordered range, is never read (nor its Firefox
defect, `FIREFOX-VERTEX-DEPTH-RANGE-UNIFORM`). The interface table names
`_gDepth` at location 4,095 (`uniform::DEPTH_LOCATION`, the last the
stream allows) and `_gBlendSrc` at 4,094 (`uniform::BLEND_LOCATION`);
program locations from 4,094 are a boundary, which the packing limits
keep any program from reaching. Each executable keeps the values last
uploaded, and `Context::flush_driver_uniforms`, after `flush_uniforms`,
uploads each inline (`UniformData`, `GL_FLOAT_VEC4`) only when it
differs, so a new executable's first draw uploads both once (WebGL starts
them at zero). `_gDepth` takes one vertex uniform vector, `_gBlendSrc`
one fragment uniform vector, and the flip uniform `_gFlip` (slice 5
ruling G9, "Windows, EGLImages and zero on fault") one vector in each
stage, so the driver reports `GL_MAX_VERTEX_UNIFORM_VECTORS` 254 and
`GL_MAX_FRAGMENT_UNIFORM_VECTORS` 222 (`kgpu_stream::limits`, which are also the linker's packing limits and
`gl_MaxVertexUniformVectors` and `gl_MaxFragmentUniformVectors`) and
requires 256 and 224 of the renderer, WebGL 2's minimums
(`RESERVED_VERTEX_UNIFORM_VECTORS`, `RESERVED_FRAGMENT_UNIFORM_VECTORS`).
A fragment shader that reads `gl_DepthRange` also declares `_gDepth`; the
linker packs it there as one whole vec4 row, not as three floats. A
vertex shader's `gl_DepthRange` costs nothing: it reads the `_gDepth` that
the 255 already leaves out. WebGL 1.0 §6.10 takes one stencil
reference and pair of masks for both faces (each face keeps its own
function and ops). Where front and back differ in the stencil bits with
the test on, points and lines use the front state (§4.1.4), and with
culling on the one face drawn sends its own (§3.5.1). A polygon draw with
culling off is drawn twice (ruling F10, `State::draw_state`): with back
faces culled under the front face's reference and masks, then with front
faces culled under the back face's, each followed by the same draw record.
Each polygon reaches the stencil test in exactly one pass, with its own
face's state. This is an approximation: GL processes one draw's
primitives in order, and the passes draw every front-facing primitive
before every back-facing one. The result differs only where front- and
back-facing primitives of one draw overlap and their per-fragment
operations do not commute (for example `GL_REPLACE` against `GL_INCR`, or
blending). Shadow volumes' `GL_INCR_WRAP` against `GL_DECR_WRAP` commute
with depth writes off, as shadow volumes draw them; with depth writes on,
the depth test of a later primitive depends on the order. A zero-count
draw sends nothing. Indices past the
element buffer's store are `GL_INVALID_OPERATION`, as WebGL requires, and
client indices no staging buffer can hold `GL_OUT_OF_MEMORY` (review focus
5). An element buffer without a driver copy is read back once (Ruling
F8b), so its indices are scanned for the vertex range (F7); an array the
program reads from a buffer that does not hold that range skips the draw
with no GL error and one diagnostic per context (review focus 1: GLES
leaves it undefined, WebGL refuses it). Then, in order: `sync_program`,
`flush_uniforms` (which may answer `GL_OUT_OF_MEMORY`), `prepare_arrays`
over the range, the target, the viewport, the clear-time `SetState`, one
`DrawState` holding every draw-time field when any differs from what the
executor holds (blend, depth and stencil tests, culling, polygon offset,
sample coverage, the line width clamped to the aliased range, the depth
range), a `TextureBind` per sampled unit that differs, and `Draw` or
`DrawIndexed {mode, count, type, buffer, offset}`. Client staging covers
vertices `[0, last]` at their own numbers, since WebGL 2 has no base
vertex. Client indices, and buffer indices at an offset that is not a
multiple of the index size (WebGL refuses it), are staged into the
context's index staging buffer, whose store is created with the element
target hint. WebGL 2 always restarts a primitive at the index type's
largest value (WebGL 2.0 §5.18), which GLES 2.0 draws as a vertex, so a
draw whose largest index is 255 (`GL_UNSIGNED_BYTE`) or 65535
(`GL_UNSIGNED_SHORT`) draws them widened to the next type; the
executor accepts `GL_UNSIGNED_INT` in `DrawIndexed` for these alone
(stream version 15), and the application still cannot draw with it.
Client indices, and indices at an unaligned offset, are staged widened
per draw. Indices at an aligned offset of an element buffer are read from
the buffer's widened copy (`buffer::Widened`), an executor buffer of its
own holding the whole store widened. It is made at the first such draw.
`glBufferSubData` widens only the indices it changes into the copy, so
streamed index updates cost their own size; `glBufferData` destroys the
copy, so a re-specified store holds no executor memory for indices it may
not widen again; deleting the buffer destroys it too. Draws that alternate
the index type on one store re-widen the whole store at each change of
type. Before Task 7 these were restaged at
every draw too, each copy held until its draw retired; dEQP's shader
performance cases, which draw a 256x256 grid many times between waits, ran
the heap out (`GL_OUT_OF_MEMORY`). A store too large to widen within
64 MiB, no executor buffer name left for the copy, or a driver heap that
cannot stage the whole store widened even after reclaiming retired
submissions, falls back to staging the draw's own indices, so the copy
never fails a draw whose own indices fit.
A sampled texture that is not complete for sampling (§3.8.2)
binds texture 0, for which the executor binds a 1x1 (0, 0, 0, 1) texture of
the target; a destroyed texture leaves its units black in both the model of
what was sent and the backend. A sampled texture whose storage is the color image
drawn to (a feedback loop, undefined in GLES, refused by WebGL) skips the
draw with a diagnostic. Storage is compared, not names: an EGLImage
sibling of a GL object or of a dma-buf's BO shares one WebGL object with
its source and every other sibling, so sampling one while another is the
color image is the same loop (slice 7 Task 1 review M1; an external
texture is always such a sibling). After a draw, the current values of the arrays it
read are treated as unknown by the driver and the backend and sent again
before they are next read. The WebGL 2 backend applies each draw's program,
vertex array object (holding its element twin, which a destroy detaches
there first), current values, units, target and fixed-function state
through its record of what GL holds. A refusal is a guest driver defect,
reported at the run's check (`EPROTO`) with the run's diagnostic line.

Shaders and programs (`gles/program.rs`, slice 4a) are decided by the
driver's own GLSL ES 1.00 front end, `crates/kandelo-glsl`: it gives
each compile and link its status, info log and reflection, and every
shader and program query answers from that model with no kgpu call.
Shaders and programs share
one per-context name space (§2.10.1): a name of neither kind is
`GL_INVALID_VALUE`, one of the other kind `GL_INVALID_OPERATION`.
`glShaderSource` copies the strings at the call, so the caller may free
them at once; each stays its own source string for the log's
`<string>:<line>` numbers. Compiling and linking run without the driver
lock, which spins: the call takes shared references to the source or to
the attached shaders' last good compiles under the lock, compiles or links
without it, and takes it again to store the result. The executable in use
is kept apart from the program's last link (§2.10.3): `glUseProgram`
installs the program's last successful link, a successful relink of the
program in use replaces it at once, and a failed relink leaves it in use
while the program's own queries answer as unlinked. A shader attached to a
program, and the program in use, are flagged by their deletes and deleted
once detached from the last program or no longer in use. Validation
(§2.10.5) fails an unlinked program and one whose active samplers of
different types share a texture unit; every sampler's unit is 0 after a
link until `glUniform1i` sets it. `glGetShaderPrecisionFormat`
answers the GLSL ES 3.00 minimums, which every WebGL 2 engine provides:
highp float 127/127/23, mediump 14/14/10, lowp 1/1/8, and ints 31/30,
15/14 and 8/7, in both stages. There are no shader binary formats, so
`glShaderBinary` is always `GL_INVALID_ENUM`.

The executor holds one program per executable (slice 4b, stream version
11). A successful `glLinkProgram` queues `ProgramCreate {program, vertex,
fragment, interface, attributes, uniforms}` without waiting, under a new
executor name, from three READ entries: the GLSL ES 3.00 sources
`kandelo-glsl` emitted for the link, and an interface table
(`kgpu_stream::prog::Interface`: (location, name offset) pairs for each
emitted vertex input, (location, name offset, GL type) triples for each
driver uniform location (stream version 13), then the NUL-terminated
names). The executor copies the table into its own memory
(`read_guest`) and checks it before the stream runs: locations in
increasing order, attributes below 16, names of 1 to 1,024 bytes of GLSL
identifier and path characters, at most 1 MiB in all. A stream's tables
together are at most 1 MiB too (`prog::MAX_STREAM_INTERFACE_BYTES`), since
the executor keeps each until the stream has run; the driver submits what
is queued before a `ProgramCreate` that would pass it. The WebGL 2 backend
compiles both stages, binds each attribute location, links, and resolves
each uniform's `WebGLUniformLocation` once by its driver location (null
for one WebGL finds inactive). WebGL refusing a program the driver linked
is a driver defect, not a GL error: the context faults with `EPROTO`
(`EIO` if the renderer was lost), the backend writes WebGL's info log (or,
for an object WebGL could not create or a GL error while the uniforms
resolve, what failed) and both sources to the GPU worker's console, and the driver's loss
diagnostic names the last GL program it sent and its kgpu name.
`glUseProgram` changes only the model; a draw sends `ProgramUse` when the
executable in use is not the executor's (`Context::sync_program`, called
by slice 4b's draws), and the backend keeps each context's program, since
all kgpu contexts share one WebGL context. An executable is destroyed
(`ProgramDestroy`) once it is neither its program's last link nor the
executable in use (§2.10.3's deferred deletion), with `ProgramUse(0)`
first if the executor still uses it; the executor refuses to destroy the
program in use (`EBUSY`). A context holds at most 4,096 executor programs
(`prog::MAX_PROGRAMS`); past that a link fails with `GL_OUT_OF_MEMORY`,
except a relink of a program not in use, which frees the program's own
executable first. An emitted uniform path longer than WebGL's 1,024
characters cannot be named to WebGL, and a uniform location at or past
`prog::MAX_UNIFORM_LOCATIONS` (4,096) has no table entry: each is left out
of the table with its own diagnostic, so setting that uniform has no
effect (a boundary).

Uniform values (slice 4b Task 3, stream version 12) belong to the
executable: each successful link's `Arc<LinkedProgram>` has its
`gles::uniform::Uniforms` beside it in the context's table of executables,
every value zero after the link, sampler units included (§2.10.4). So a
failed relink of the program in use keeps the old executable's values in
use, and `glUniform*` keeps setting them (§2.10.3). `glUniform*` and
`glUniformMatrix*` set the executable in use; `glGetUniform*` reads a
program's last successful link; neither makes a kgpu call. The errors
follow §2.10.4: a transpose other than `GL_FALSE` and a negative count are
`GL_INVALID_VALUE` first (dEQP's negative case expects the transpose error
at a location of another type); with no executable in use every call is
`GL_INVALID_OPERATION`; location -1 is then ignored; a location the
executable lacks, a command of another size or type (booleans take the
float and int commands, samplers only `glUniform1i{v}`) and a count above
1 for a non-array are `GL_INVALID_OPERATION`, with no value changed.
Elements past an array's end are ignored. A sampler value outside [0, 32)
is `GL_INVALID_VALUE`: ES 2.0 states the range without an error, ES 3.0
§2.12.6 and WebGL 2 make it this error, and the driver must not send a
unit WebGL refuses. Queries convert as §6.1.2 (floats round to the
nearest integer, booleans are 0 or 1); an unlinked program or a location
it lacks, -1 included, is `GL_INVALID_OPERATION`. Each executable keeps a
dirty bit per location; a draw (Task 5) calls `Context::flush_uniforms`
after `sync_program`, which sends one `UniformData {program, location,
count, type, src, data[16]}` per run of changed elements of one uniform,
the values inline when there are at most 16 words and from a staging copy
otherwise. The executor checks the program is live, the type is one of
`kgpu_stream::uni::TYPES` and is the type the program's interface table
gives every location of the run, a sampler's units are below 32 (a sampler
run is always inline: a stage links at most 16), the words the record
does not use are zero, and the values are inline exactly when they fit;
it reads staged values once into its memory, straight into the words.
Each live program's locations are kept as a fixed 512-byte bitset with a
type byte per named location. The WebGL 2 backend sets the uniform with
the call of its type, installing the program for the call and then what
GL held before; an upload WebGL refuses is reported (`status()`), so the
context faults with `EPROTO` rather than leaving an error pending in the
GL context that every kgpu context shares. An upload to a location WebGL
found inactive (unreached from `main`, resolved to null) does nothing,
while the driver keeps modeling its value.

All kgpu contexts share one WebGL 2 context, so the backend keeps one
record of what that context holds (`held` in `webgl2-backend.ts`): the
program installed, the vertex array object, the draw and read framebuffer
and renderbuffer bindings, the array, copy-read and copy-write buffer
bindings, each vertex array object's element buffer, the active texture
unit and each unit's bindings, and the current vertex attribute values.
Every bind goes through it and compares against what GL holds, not
against what one kgpu context last asked for, and deleting an object
clears what GL unbinds with it. A context's program is recorded by
`ProgramUse` and installed by its own work, never assumed to be GL's.

Ruling F9 bounds the executor's persistent memory. Every context's
tables (surfaces, textures, buffers and their stores, renderbuffers,
framebuffer objects, program names and location bitsets) are accounted
against one ceiling across all contexts, `PERSISTENT_CEILING` (8 MiB). A
stream whose tables would pass it faults only its own context, with
`ENOMEM`, before anything runs; the guest driver cannot predict that and
reports a lost context. The device-wide table of GL-object EGLImages and
the offers between contexts (stream version 19) are outside this
footprint: only each context's image table entries count. Each is bounded
by the per-context caps instead, `img::MAX_IMAGES` (256) names and
`img::MAX_OFFERS` (64) outstanding offers per context (slice 5 Task 12
review M5). Each stream's own work (its commands, interface
copies, the copy-on-write clones of one context's tables while it is
planned, a staged uniform run, a sub-copy's chunks) is bounded per stream
and kept within the memory the ceiling leaves free: those allocations,
`BTreeMap` inserts and `Cow::to_mut` clones included, have no fallible
form. At a draw, `Objects::sampler_conflict`
names a unit that active samplers of different types share, which the
draw refuses with `GL_INVALID_OPERATION` (§2.10.5).

**The GLSL ES 1.00 front end.** `crates/kandelo-glsl` is a pure no_std +
alloc library with no GL or device dependency, written for Kandelo (slice
4a plan, ruling E2: naga's GLSL front end refuses `#version 100` and drops
GL uniform names and precision, the Rust GLSL parsers are not ES
1.00-aware and need std, and glslang would add 0.5 to 0.9 MB of C++ to
every program). It runs the phases of GLSL ES 1.00.17 §3.3 in order:
`pp/` preprocesses the source strings (§3.1-§3.5), `lex.rs` and
`parse.rs` build the syntax tree by Chapter 9's grammar, `check.rs` with
`expr.rs`, `fold.rs`, `builtins.rs`, `scope.rs` and `types.rs` applies
Chapters 4-8 and folds constant expressions, and `link.rs` with `pack.rs`
and `reflect.rs` applies the link rules and produces the reflection.
`kandelo-gl` owns the GL objects and their errors and calls only
`compile` and `link`; every compile and link verdict, every info-log
line and every `glGetActive*` and `glGet*Location` answer comes from the
crate. Each log error line starts `ERROR: <string>:<line>: `, and a
failed compile always has a non-empty log. These are the decisions it
makes as product behavior. Rulings E1-E5 are in the
[slice 4a plan](plans/2026-11-28-rust-gpu-slice4a-plan.md)'s header;
E6-E12 were made while it was carried out and are recorded here.

- **The whole language** (ruling E8). Appendix A's loop and index
  restrictions are not enforced: `while`, `do`-`while` and general `for`
  loops compile, and so does dynamic indexing of uniforms, attributes,
  varyings, temporaries, vectors and matrices, as Mesa and native drivers
  allow and as applications such as ScummVM and Freeciv need. Dynamic
  indexing of a sampler array (or of an array of structures holding
  samplers) stays a compile error, since GLSL ES 3.00, which slice 4b
  emits, cannot express it; a loop index of an unmodified Appendix A §A.4
  `for` loop counts as constant there, as ES 2.0 requires.
- **Strict link rules.** A varying's invariance must match in both stages
  (§4.6.4, ruling E10): a vertex-only `#pragma STDGL invariant(all)` fails
  the link unless the fragment shader declares the varyings invariant. A
  uniform declared in both stages must have the same type and precision
  whether or not either stage uses it (§4.2.4, ruling E11). dEQP expects
  both; drivers that only warn would accept such programs.
- **Attribute locations** (ruling E12). The link fails when the active
  attributes need more than `GL_MAX_VERTEX_ATTRIBS` (16) generic attribute
  locations, with aliased `glBindAttribLocation` bindings counting their
  shared location once (§2.10.4 allows aliasing). Aliasing is recorded
  for slice 4b. Uniforms and varyings are packed by Appendix A §7 against
  the limits slice 3 reports, which the `gl_Max*` constants equal.
- **Shader extensions.** Slice 4a exposed none. Slice 4b exposes
  `GL_OES_standard_derivatives` (ruling F4): its macro is defined,
  `#extension` with it works as GLSL ES 1.00 §3.4 says, and `dFdx`,
  `dFdy` and `fwidth` emit as GLSL ES 3.00's core functions.
  `#extension all : warn` enables every supported extension with a
  warning on use (ruling E13). `#extension` of any other with `require`
  fails the compile, and `enable` or `warn` warns.
- **Bounded on hostile input.** Real nesting (parentheses, blocks, calls,
  constructors, and assignments and unary operators toward the same count;
  rulings E7 and E9) stops at 64 levels with a compile error. Operator and
  `else if` chains parse iteratively, with no length limit beyond the
  input. Macro expansion stops at 64 levels and 1,000,000 tokens, `#if`
  nesting at 64 and the log at 100 messages; constant values, structure
  facts and reflected names have size caps; and the preprocessor charges
  expansion work before it allocates it. The preprocessor keeps pragma
  and extension state for the later phases, and tokens hold interned
  spellings rather than heap strings (ruling E6). `host/test/fixtures/kgpu-gl-stack.c` compiles the
  worst cases on a pthread with musl's default 128 KiB stack: the deepest
  used 63,137 bytes on Node.

The front end is checked natively, in seconds, by two tests in the crate
(rulings E3 and E4). `tests/deqp_corpus.rs` runs every case of dEQP's
`data/gles2/shaders/*.test` corpus (19 files, 2,793 cases) through
compile and link and checks each expected status, `compile_fail`,
`link_fail` or success; all 2,793 agree. The corpus is derived at test
time from the pinned VK-GL-CTS archive, the same URL and sha256 as the
`graphics-cts` package, by `xtask deqp-glsl-corpus` through the
sha256-checked source cache, and is never committed. The test fails when
`KANDELO_DEQP_GLSL_CORPUS` names no staged corpus; the `cargo-workspace`
CI suite stages it first. `tests/glslang_oracle.rs` compiles the same
5,586 shaders with `glslangValidator` from the dev shell (nixpkgs glslang
16.6.0), configured with the same limits and with Appendix A's
restrictions off except sampler indexing, and requires the compile status
to agree except for the 9 shaders `tests/glslang-disagreements.txt` lists,
each with the GLSL ES 1.00.17 rule or dEQP expectation that decides it.
In all 9 the spec and dEQP side with kandelo-glsl. The oracle compares
compile status only, not link status or reflection.
`tests/memory_bound.rs` measures the peak heap of `check_shader` on
hostile 1 MiB sources and macro bombs, and bounds their time.

**The GLSL ES 3.00 emitter** (slice 4b, `crates/kandelo-glsl/src/emit/`,
whose module documentation lists each rewrite and its reason). A
successful link emits both shaders from the checked IR as GLSL ES 3.00
that WebGL 2 compiles, and records the map from source names to emitted
names and locations that the interface table carries. The text is fully
macro-expanded, with `#version 300 es` as its only directive. User
identifiers become `_k` + their name, so no GLSL ES 3.00 keyword or
built-in collides, and emitter names start with `_g`; a name past
WebGL's 1,024 characters becomes `_l<n>`, numbered alike in both stages.
`attribute` and `varying` become located `in` and `out`, and the texture
functions take their GLSL ES 3.00 names. Constants are written as the
folded values, with `intBitsToFloat` of the bits for a float a decimal
cannot carry exactly. Declarations nothing uses, and functions `main`
does not reach, are left out. Every declaration states its precision,
and where the IR has none the emitter writes highp, which only raises it.
The rulings it carries:
- **F1.** A sampler-array argument indexed by a loop index calls a helper
  that selects among the constant indices; an index past the end takes the
  last element.
- **F2.** Every other dynamic index is clamped to the array, and a store
  through an out-of-range index is dropped by a guard, with its operands
  evaluated once, in order.
- **F3.** Attributes sharing a location are one `highp vec4` input, of
  which each name reads a view.
- **F4.** `dFdx`, `dFdy` and `fwidth` are core.

WebGL 2 refuses `,` operands and `?:` results of void, array or
array-holding structure type, which GLSL ES 1.00 allows; these go through
forwarder functions (`_gw`, `_gq`, `_ga`) that keep the source's order of
evaluation. The vertex wrapper `main` (F11) and the fragment wrapper `main`
(F12) are described under draws below. The vertex wrapper also clamps a
written `gl_PointSize` to the `[1, 64]` the driver reports as
`GL_ALIASED_POINT_SIZE_RANGE` (§3.3), since the renderer clamps only to
its own, larger, range (`kandelo_glsl::POINT_SIZE_RANGE`). The checker refuses a sampler as a
`,` or `?:` operand (GLSL ES 1.00 §4.1.7, which allows samplers only as
uniforms and arguments), and the linker refuses structures nested past
WebGL's 4 levels, so the model never accepts a program that WebGL
rejects. Two WebGL refusals are left as boundaries. A uniform path past
1,024 characters gets no WebGL location. A uniform the linker counts
active by static use but WebGL finds inactive (used only by a function
`main` does not reach, or an unread field of a used structure) resolves
to null. In both cases the driver keeps the value in its model and the
backend ignores the upload. glslang validates and links every emitted
program of dEQP's shader corpus, 1,795 in all, and checks the
reflection both ways (`tests/emit_oracle.rs`). In the dEQP-GLES2 runs on
Firefox, WebKit and Chromium (every group but `performance`, of whose
1,783 cases 113 were sampled, so most of its `compiler` and `shader`
subgroups did not run), no engine refused an emitted program
for a reason in the program. The only refusals were two compiles on
Chromium that failed with empty logs just before its WebGL context was
lost ([kgpu conformance](graphics/kgpu-conformance.md)).

The front end and the program API cost about 0.5 MB of archive. With
them, `libkandelo_gl.a` grew from 947,654 to 1,467,482 bytes, and its
code and data (`llvm-size -t`) from 255,230 to 587,405 bytes. Before
`kandelo-gl` called it, a probe static library of the front end alone
measured about 290 KB. The plan's budget was 500 KB of archive (ruling
E5): the file is 3.9% over it, and its code and data are within it
(ruling E5b).

Only the state a clear obeys is encoded, as one `SetState` before a clear
that follows a change; the scissor box is sent only while the scissor test
is on. Draw-time state is encoded at each draw (`DrawState`, below).
Since slice 4b every `gl2.h` function is implemented, so the stub table
(`gles/stubs.rs`) is empty; the path stays for any later entry point.
Calling a function the model does not implement with a current
context writes `kandelo-gl: <function> not implemented` and calls
`abort()` once the driver lock is released (`gles/stubs.rs`). With no
current context, and on a lost one, every GL call does nothing:
`glGetError` returns `GL_NO_ERROR` and `glGetString` returns NULL. The
first make-current of a context sets its viewport and scissor box to the
surface size (0x0 if surfaceless) and encodes the viewport even when it
equals the executor's 0x0 start. `glReadPixels` checks its arguments in
this order, and none of the failures submits:

1. A negative size is `GL_INVALID_VALUE`.
2. A format outside Table 3.4's five (`ALPHA`, `LUMINANCE`,
   `LUMINANCE_ALPHA`, `RGB`, `RGBA`), or a type other than
   `UNSIGNED_BYTE` and the three packed types, is `GL_INVALID_ENUM`
   (§2.5, §3.6.2). The luminance formats are allowable enums that
   ReadPixels never accepts (Ruling S14).
3. With no surface, or an incomplete framebuffer object bound, the
   framebuffer is incomplete: `GL_INVALID_FRAMEBUFFER_OPERATION`
   (§4.4.5).
4. A complete framebuffer object with no color attachment has nothing to
   read: `GL_INVALID_OPERATION` (WebGL 2 refuses it; ES 3.0 says so).
5. Any pair other than `RGBA`/`UNSIGNED_BYTE` and the implementation read
   pair is `GL_INVALID_OPERATION` (§4.3.1). The implementation pair
   (`GL_IMPLEMENTATION_COLOR_READ_FORMAT`/`TYPE`) follows the color
   buffer: `RGBA`/`UNSIGNED_BYTE` for the default framebuffer,
   `RGBA`/`UNSIGNED_SHORT_4_4_4_4` for RGBA4, `RGBA`/`..._5_5_5_1` for
   RGB5_A1 and `RGB`/`UNSIGNED_SHORT_5_6_5` for RGB565.
6. A zero-area read does nothing.
7. A NULL pointer, or a byte count no kgpu buffer can name, is
   `GL_INVALID_VALUE`. GLES leaves both undefined; the driver never hands
   the kernel address 0.

A read is clipped to the bound framebuffer: the EGL surface, or the
framebuffer object's size. The executor always reads RGBA8, which WebGL 2
takes from every color buffer; a read of another pair, one that lies
partly outside, and one whose rows `GL_PACK_ALIGNMENT` pads go through a
staging buffer, and the driver packs each pixel into the requested pair
(Table 4.4's round to nearest) and the caller's rows. Pixels outside stay
as they were, since they are undefined (§4.3.1), and so does row padding.

**Command buffers.** Each context encodes `kgpu-stream` records into a heap
buffer as calls are made, and submits it whole. Making another context
current submits the previous one's queue, and a record that would take the
stream past `KGPU_MAX_STREAM` first submits what is queued. The GPU worker
copies a stream out of guest memory when it drains the submission, not at
the submit, so the driver keeps every submitted stream's bytes unchanged
until it knows the submission retired, and starts the next stream in other
memory. A successful wait retires its submission and every earlier one on
the context. Upload staging copies are held the same way, packed into a
staging arena (slice review S1, stream version 20): chunks of at most
64 KiB, each one READ entry of the submission's buffer table, and each
upload record names its chunk's entry and its byte offset there. A copy
of 64 KiB or more is a chunk of its own; `ProgramCreate`'s sources keep
an entry each. With an entry per copy, a draw from client arrays (its
vertices and its indices) took two of the table's 64 entries, so such a
frame submitted every 32 draws. A stream also holds at most
`kgpu_stream::MAX_RECORDS` (16,384) records, which the executor enforces
(`EPROTO`): it decodes a whole stream, at 128 bytes a record, before
running it, in 16 MiB of memory (`host/src/kgpu/protocol.ts`), and a
1 MiB stream of small records would plan in up to 11 MiB. A record that
would pass either bound first submits what is queued. A flush that finds eight or more streams,
or more than 16 MiB of upload staging copies, held is a submission
throttle (ruling F15), as a
native driver's is: once the call has released the lock, it makes one
blocking `kgpu wait` on the newest held submission whose retirement brings
both back under the limits, then releases what retired. Every surface kind
is throttled, pbuffers included, so a program that only submits blocks in
its submit rather than queueing without bound. A failed throttle wait
releases nothing and reports nothing; the context's next submit or wait
reports the loss. Destroying the context does not retire
them: the kernel queues the destroy after the context's work, so the GPU
worker may still copy a stream or upload after the destroy is issued, and a
freed and reused buffer would fault the dying context with a spurious
diagnostic. So the driver polls the last submission once (`timeout_ns` 0)
before destroying. If it is still pending, the context's command buffer
moves, with its kgpu context still alive, to a driver-wide retiring list
(ruling S13). Every later call that submits on any context, every
`eglMakeCurrent` and `eglTerminate` poll that list the same way, never
parking. Once a retiring context's last submission retires, or a poll
answers `-EIO` (the kernel has retired its work), its streams and staging
copies are freed and only then is its kgpu context destroyed. Nothing is
leaked, nothing blocks, and a query never polls. A fork child forgets the
list with the rest of the driver state; process exit leaves it to the
kernel, which tears down the contexts and their pins. A context that is
kept but never flushed again holds its last streams (up to seven) until a
wait, a flush or its destroy. Reusing the
buffer at once let the next stream overwrite one in flight, and the
executor faulted the context with `EPROTO` (found by dEQP's
`functional.prerequisite.clear_color`).

**Errors and loss.** Every kgpu error that reaches the driver writes one
`kandelo-gl: <call> ...` line to stderr, except `-ENODEV` and `-EOPNOTSUPP`
from the initialization probe, which are the expected boundary. `-EIO` from
a submit or wait means the renderer lost the context: the driver writes
`kandelo-gl: <call>: GPU context lost` once and marks the context lost.
Later GL calls on it do nothing, and `eglSwapBuffers` fails with
`EGL_CONTEXT_LOST`. `eglMakeCurrent` still binds it, with no kgpu call: a
program learns of the reset from `glGetGraphicsResetStatus*` on the current
context, and wlroots binds its context afresh at every render pass, so a
refused bind would leave Sway black after a reset instead of making a new
renderer. The two answers differ because the calls promise different things.
A bind only names the current context and makes no kgpu call, so it can
succeed truthfully. A swap promises a posted frame, which a lost context
cannot produce, so it must fail, and `EGL_CONTEXT_LOST` is the error that
tells a client to rebuild its contexts. A client that never asks for
robustness learns of the reset only there (slice 5's choice). kandelo-gl
treats a device reset as EGL 1.5 treats a power management event for both
swap and context creation (§3.7.3, §3.10.1). dEQP-EGL does not reach this
path on kgpu: its `functional.robustness` cases need an ES3 config and
report NotSupported. After the change, the make-current families it does run
(`create_context`, `query_context`, `surfaceless_context`, `multithread`,
`negative_api`, `thread_cleanup`) and dEQP-GLES2 `functional.fbo` and
`capability.extensions` gave the same results on Firefox as before it (slice
7 Task 3c); the reset path is pinned by kandelo-gl's native `lost_context_*`
tests and the Sway reset spec. Context creation maps `-ENOSPC` and `-ENOMEM`
to `EGL_BAD_ALLOC`, and `-EIO` or `-ENODEV` after initialization to
`EGL_CONTEXT_LOST`. Any other errno is reported as a driver defect: context
creation then fails with `EGL_BAD_ALLOC`, and any other call loses the
context. If a wait fails with anything but `-EIO`, the GPU may still write a
staging buffer, so the driver leaks it rather than free it.

**Fork.** The first `eglInitialize` registers a `pthread_atfork` child
handler. A fork child does not own its parent's kgpu contexts, so the
handler forgets the inherited driver state without destroying any context
and leaves the driver lock free. It never frees that state: Kandelo's
`fork` runs the handlers without musl's malloc-lock handling, so `free` in
the child could deadlock. The child then sees an uninitialized display and
no current context, and may call `eglInitialize` again.
`programs/kgpu-egl-fork.c` runs this on Node.

The native tests (`cargo test -p kandelo-gl`) drive the EGL and GL models
over a fake device that decodes every submitted stream and, at every submit
and wait, checks that each unretired stream still holds the bytes submitted.
`programs/kgpu-egl-clear.c` uses only the Khronos headers. It clears a 16x8
pbuffer and reads it back on Node and in each browser engine.
`programs/kgpu-egl-fbo.c` does the same through framebuffer objects, and
copies between component sizes (Ruling S17).

Upstream dEQP-GLES2 runs on the driver too (slice 3 plan, decision D1):
the test-support package
[`graphics-cts-kgpu`](../packages/registry/graphics-cts-kgpu/README.md)
links the pinned VK-GL-CTS to the driver (the `kandelo-gl` package's
`-lEGL -lGLESv2`, since slice 6) through a surfaceless and pbuffer dEQP
platform, and `scripts/run-graphics-cts.sh gles2 <engine>
<selector> --stack kgpu` runs it in a trusted memory group with the kgpu
GPU worker, in Firefox, WebKit and Chromium (Node has no WebGL 2 without
an embedder). The results per family and engine, and what each crash is,
are in [kgpu conformance](graphics/kgpu-conformance.md).

### Known gaps

- (Closed by slice 6 Task 5: "A device kept down needs the embedder". The
  KMS pane shows a device the kernel keeps down and restarts it on
  request; see "The device's state reaches the user". The former "Restart
  is not public" and "Lost-context status" gaps were closed by slice 5
  Task 4.)
- **One backing.** Records name backing offsets, not groups, so the device
  works only while the machine has a single memory-group backing.
- **Exit waits for the GPU.** A process's exit is not published until its
  in-flight work retires or the device resets. Linux decouples the two.
- **A refusal is located only to its run.** The executor checks GL's
  error flags once per context run
  ([Error checks once per context run](#error-checks-once-per-context-run)),
  so a refusal's diagnostic names the run's seqno and command range, not
  the call. `GpuWorkerInit.checkEachCall` narrows it to the call, at the
  old cost of one synchronous `getError` per call. (A refused framebuffer
  bind no longer falls back to the default framebuffer: see the sentinel
  in [The presenter and the display sink](#the-presenter-and-the-display-sink).)
- **The submission throttle's cost is unmeasured.** A flush that finds
  eight submitted streams, or more than 16 MiB of upload staging, held
  makes one blocking `kgpu wait` for the newest held submission whose
  retirement brings both back under the limits (ruling F15).
  That bounds in-flight work per context, but no benchmark has measured
  what the wait costs a submit-heavy program.
- **WebKit clears after a long history.** Through slice 4b Task 6c, seven
  dEQP `color_clear` cases failed on WebKit 26.6 only; in the Task 7 run
  all 19 passed, a build that did not hit the defect for reasons not
  examined, and the defect itself is unchanged. After about 36,000 calls the driver's
  `glClear` treats a changed scissor or color mask as unchanged, so it
  never sends the `SetState`. Chromium runs the same `deqp-gles2.wasm`
  correctly. It is a confirmed JavaScriptCore defect: on ARM64 the
  optimizing WebAssembly tier drops operands of an OR when it compiles a
  branch on the OR being zero
  ([`JSC-OMG-CCMP-DROPS-OR-OPERANDS`](../tests/runtime-workarounds/JSC-OMG-CCMP-DROPS-OR-OPERANDS/entry.md)).
  There is no workaround ([kgpu conformance](graphics/kgpu-conformance.md)).
- **`EXT_color_buffer_float` is verified on macOS only.** Since stream
  version 21 the renderer must expose it, or the executor refuses every
  kgpu context, including those of programs that never make a float
  buffer (the SDL2 playground, Freeciv, ScummVM). Firefox, Chromium and
  WebKit expose it on WebGL 2 on macOS. iOS and Android browsers are
  unverified: on a device whose WebGL 2 lacks it, every kgpu display
  computer would fail its first context.
- **Two fragment uniform vectors are the driver's.** WebGL 2 refuses a
  constant-color blend factor against a constant-alpha one in the RGB
  pair; the driver folds the source factor into the fragment shader (F12),
  which takes one of WebGL's 224 fragment uniform vectors, and the window
  flip (slice 5 ruling G9) takes another, so it reports 222
  (`limits::MAX_FRAGMENT_UNIFORM_VECTORS`). A reversed depth range is
  emulated the same way (F11), at one vertex vector. Neither is a
  draw-time boundary.
- **Two-sided stencil is approximated.** A polygon draw whose front and
  back stencil references or masks differ, with culling off, is drawn in
  two passes, front faces then back faces (F10). Where front- and
  back-facing primitives of one draw overlap and their per-fragment
  operations do not commute, the result can differ from GL's in-order
  processing.
- **Half-float copies are refused.** `GL_EXT_color_buffer_half_float`
  Issue 9 resolves that `glCopyTexImage2D` and `glCopyTexSubImage2D`
  are supported for floating-point formats, superseding
  `OES_texture_half_float` issue 3. The executor's copy steps (one
  WebGL 2 copy, a blit, or rows through executor memory) are fixed
  point, so a copy from a floating-point color buffer or into a
  half-float image is `GL_INVALID_OPERATION`, and the executor refuses a
  `TextureCopySub` naming half floats before running. WebGL 2's
  `copyTexSubImage2D` on RGBA16F and `blitFramebuffer` between fixed and
  floating point (ES 3.0.6 §4.3.3 refuses only integer to non-integer)
  are the route to closing it.
- **A `GL_RGB16F_EXT` renderbuffer is no EGLImage.** It is refused with
  `EGL_BAD_MATCH` and one diagnostic. WebGL 2 cannot render to RGB16F, so
  the executor stores it as RGBA16F, and a framebuffer with it is
  unsupported. Red, red-green and every other half-float texture or
  renderbuffer is an EGLImage (stream version 23, slice 6 Task 8).
- **`GL_RGB16F_EXT` renderbuffers are unsupported.** WebGL 2 cannot
  render to RGB16F, so a framebuffer with one is
  `GL_FRAMEBUFFER_UNSUPPORTED` (§4.4.5 allows that for any combination).
- **Constant blend factors above 1 on half-float targets.**
  `GL_EXT_color_buffer_half_float` §4.1.6 leaves the constant blend color
  unclamped for a floating-point color buffer. The driver stores it
  unclamped and answers `GL_BLEND_COLOR` with it, but sends the draw
  state's blend color clamped to [0, 1]: WebGL 2 (ES 3.0 §4.1.7) clamps
  `blendColor` to [0, 1] itself, and the executor refuses any other value
  before the stream runs. So a constant-color or constant-alpha factor
  (`CONSTANT_COLOR`, `ONE_MINUS_CONSTANT_COLOR`, `CONSTANT_ALPHA`,
  `ONE_MINUS_CONSTANT_ALPHA`) outside [0, 1] blends as if clamped. Only
  the source factor the F12 fold carries in `_gBlendSrc` keeps its value.
  This is a WebGL 2 boundary.
- **Seamless cube filtering.** WebGL 2 always filters cube maps across
  face edges (ES 3.0.6 §3.8.9.1) and cannot turn that off; GLES 2.0
  filters each face alone (§3.7.7). `LINEAR` cube sampling near a face
  edge differs: 23 dEQP-GLES2 cases on every engine
  ([kgpu conformance](graphics/kgpu-conformance.md)). It is a WebGL 2
  boundary.
- **Widened client indices are restaged on every draw.** A draw whose
  largest index is the type's restart value (255 or 65535) has its
  indices widened (WebGL 2.0 §5.18). From an element buffer at an aligned
  offset they come from the buffer's widened copy, made once and patched
  by `glBufferSubData`; its executor memory, up to twice the store, is
  not counted against any budget. Client indices, an unaligned offset,
  and a store whose copy the heap cannot stage, are widened, staged and uploaded at
  each such draw, and each staging copy is held until its draw retires.
  Retention is bounded by the submission throttle, which waits once a
  flush finds more than 16 MiB of staging held. Many such draws inside one
  flush can still run the heap out (`GL_OUT_OF_MEMORY`). The cost
  is not measured.
- **GLSL front-end limits.** A sampler array indexed by anything but a
  constant or an Appendix A §A.4 loop index is a compile error (GLSL ES
  3.00 cannot express it; F1 lowers the loop index).
  `GL_OES_standard_derivatives` is the one shader extension exposed
  (slice 4b F4, in `GL_EXTENSIONS`, with its hint); shaders that require
  any other fail to compile. The strict invariance and uniform-precision link rules (rulings
  E10 and E11) may refuse programs that permissive native drivers accept
  with a warning; slice 7's application bring-up will show whether that
  matters. `glGetShaderPrecisionFormat` answers the guaranteed minimums,
  not what the engine provides. The worst-case compiles' linear-memory
  stack was measured on Node only; the engines' own call stacks in browser
  workers were not.
- **Bounds not yet tightened.** Context ids are never reused, so 2^32
  creates exhaust them. The 16 MiB executor ceiling is
  budgeted, but no production caller checks the machine's declared
  reservation against it.
- **Evidence not yet gathered.** `./run.sh test browser-memory` was
  waived for slices 1 to 3 (Ruling R20), because no shipped image opens
  the device. Slice 5 adds the GPU worker's display canvas, restart and
  the relay, which are device lifecycle, so it ran in slice 5 Task 11:
  at `a0715638ef` all its vitest suites passed, and 15 of its 18
  Playwright tests. `kandelo-memory-switch` failed on all three engines.
  WordPress MariaDB failed to boot with `ENOMEM: exportImageLength`. The
  browser composer exports the image through a 30 MiB I/O budget, and the
  WordPress image outgrew it before this branch's merge base, so the
  failure already happens there. A Node reproduction without slice 5 code
  confirms it. Develop's `4b69740302` raises that budget.
  Slice 6 Task 9 ran it again at `8a76e1b79c` against the canonical
  products: every vitest suite (1,440, 19, 3 and 7 tests) and 18 of 18
  Playwright tests on three engines passed, with the memory switch's
  Freeciv display machine retiring its GPU worker in each of four cycles
  per engine.
  After merging develop (`05c6ecc455`) and fixing two develop-side
  defects the run exposed, the final run at `5d0cfc4946` passed in full:
  every vitest suite (1,440, 19, 3 and 7 tests) and 18 of 18 Playwright
  tests on three engines. At slice 5 that suite
  (`scripts/check-browser-memory.sh`) opened no kgpu device, since no
  shipped image did, so it showed that slice 5 left the existing
  machines' memory behavior intact; the kgpu specs check the same
  boundary with `installBrowserMemoryBoundaryProbe`. Since slice 6 the
  suite's `kandelo-memory-switch` Freeciv step boots a kgpu display
  machine, and its GPU worker probe requires every Freeciv realm to
  create one GPU worker and terminate it before the realm ends. That
  passed on all three engines
  ([kgpu display memory](measurements/2026-12-01-kgpu-display-memory.md)).
  Chromium and Firefox list the nested GPU worker going away; WebKit
  lists no nested workers, so there the worker's end, and on every
  engine its WebGL context's release, is inferred from the host's
  `terminate()` and the parent realm's end. In the browser, pins are
  checked only after each exit, not while work is held; Node covers the
  held case. Native Safari and iOS are unverified.
- **kgpu display is a per-machine choice (ruling G1).**
  Only a machine built with `gpuDisplay` (browser) or `kgpuDisplay`
  (Node) makes kgpu BOs and presents through the GPU worker; every other
  machine keeps the old GPU tier and the kernel worker's presenters, and
  EGL windows on kandelo-gl work only on the former.
- **CPU-tier dma-buf EGLImages are `EGL_BAD_MATCH` (ruling G10).**
  `eglCreateImage` from a dma-buf without device storage (a dumb buffer,
  a CPU GBM BO) fails with one diagnostic naming the boundary. Slice 7
  adds them if a target program needs them (Open decision 5).
- **`glFinish` and retirement hold pins to completion (Open decision
  6).** A submission's pins and the driver's held streams and staging
  are released when the GPU has finished it, not when it was issued.
  The swap throttle and the submission throttle bound how much a program
  holds. In slice 5's dEQP-GLES2 run, the Chromium performance chunks
that lost their WebGL context in Slice 4b, and WebKit's `stress.draw`
after `performance.texture`, ran with no context loss. dEQP's
`flush_finish` cases warned on Firefox and Chromium in that run (WebKit
already did in Slice 4b) that the wait does not grow with the work. The
likely mechanism is the buffer table, not the stream size: each staging
copy took a table entry, so client-array draws submitted every 32 draws,
and past the throttle's count each submit waited for the GPU while dEQP
was still issuing. With the staging arena and the record bound (slice
review S1), all five cases pass on Firefox and Chromium. WebKit kept one
warning, `finish`, in the first rerun, and passed all five after the
develop merge
([conformance](graphics/kgpu-conformance.md)).
- **No preserved swaps on windows (ruling G11).** Each window frame
  renders into another BO, so `EGL_SWAP_BEHAVIOR` is
  `EGL_BUFFER_DESTROYED`, no GBM or Wayland config has
  `EGL_SWAP_BEHAVIOR_PRESERVED_BIT`, and asking for
  `EGL_BUFFER_PRESERVED` is `EGL_BAD_MATCH`. Pbuffers keep the bit.
- **A Wayland resize mid-frame is dropped (Open decision 7).**
  libwayland-egl refuses `wl_egl_window_resize` while a frame's front is
  reserved, which with direct rendering is from the frame's first draw to
  its swap, so such a resize is lost; Mesa applies it to the next frame.
  libwayland-egl is unchanged in slice 5; deferring the resize to
  `_wpk_wlegl_finish` is slice 7 or 8 work.
- **Wayland windows need a config without alpha.** libwayland-egl's
  frames are XBGR8888 (kgpu RGB8), so a Wayland display's configs 1-3
  lack `EGL_WINDOW_BIT`: a chooser that requires alpha in a window gets
  no config, and one that scores configs falls back to 4-6. A client
  that wants an alpha channel in its buffer cannot have one until
  libwayland-egl allocates ARGB fronts.
- **Each window keeps one idle back BO.** Its anchor is the hooks' idle
  back frame, which is never rendered to: one window-sized GPU BO per GBM
  or Wayland window, the cost of using the hooks unchanged.
- **A non-kgpu GBM frame loses the context.** A frame libgbm hands out
  is a kgpu BO on a kgpu display machine (CPU fronts are refused at
  surface creation). On any other machine a GPU-tier frame is an
  old-stack BO, which the kernel refuses in the submission that lists
  it: the context is lost with the submit's diagnostic and the swap
  finishes the frame unaccepted, rather than answering `EGL_BAD_ALLOC`.
- **Not in the sysroot.** The SDK sysroot's `-lEGL` and `-lGLESv2` are
  still the old stack. Programs reach the driver through the `kandelo-gl`
  library package (Rust GPU slice 6, ruling H1), which publishes the one
  archive as `lib/libEGL.a` and `lib/libGLESv2.a`: a package that depends
  on it links in a private sysroot whose two archives are the driver's
  (`scripts/kandelo-gl-sysroot.sh`), and checks each linked program with
  `scripts/check-kgpu-gl-imports.py`. The `kgpu-gl-*` and `kgpu-egl-*`
  test programs link `local-binaries/libkandelo_gl.a` by path. Slice 8
  moves the driver into the sysroot in its world rebuild (ruling F16) and
  deletes the package.
- **Moved programs draw only on a kgpu display machine.** Since slice 6,
  `modeset`, the SDL2 playground (`sdl2-demo`), the Freeciv client and
  ScummVM link `kandelo-gl` with no old-stack variant beside them
  (ruling H2). Each package's grouped output draws as a memory-group
  member on a kgpu display machine. The ordinary output finds no GPU
  outside a group (`-EOPNOTSUPP`): `eglInitialize` fails with one
  `kandelo-gl` diagnostic naming the boundary, as it does with `-ENODEV`
  on a machine with no renderer. A grouped one on a group machine that is
  not a display machine fails before any frame, in one of two ways,
  depending on the machine's GPU tier:
  - **No GPU tier.** libgbm cannot allocate a GPU frame for the GBM
    surface, so `eglCreateWindowSurface` fails with
    `EGL_BAD_NATIVE_WINDOW` and one `kandelo-gl` line: "the GBM surface
    has no kgpu frame (ENOMEM): kgpu windows draw only on a kgpu display
    machine" (`egl/window.rs`). Observed for modeset on Node
    (`host/test/kgpu-demos.test.ts`,
    `grouped_on_old_machine_refuses_the_window`).
  - **The old-stack GPU tier** (a browser group machine such as Sway or
    Cage). libgbm hands out an old-stack GPU BO, and the kernel refuses
    it in the first submission that lists it: the context is lost with
    the submit's diagnostic (the bullet "A non-kgpu GBM frame loses the
    context" above). Expected; not yet observed with its diagnostic.
  Freeciv and ScummVM inside Sway or Cage, which stay old-stack machines
  until slice 7 (Open decision 1), draw through Wayland EGL instead.
  Their desktop browser checks are marked expected failures naming slice
  7, and at slice 6 Task 9 each failed because the program never drew:
  `trusted-cage` Freeciv (no frame within 120 s) and `trusted-scummvm` on
  Chromium, and `kandelo-scummvm-wayland` (the launcher never painted)
  on Firefox, WebKit and Chromium. Those checks capture no guest
  output, so which `kandelo-gl` diagnostic ends them was not seen. The
  plugin `scummvm` package stays an old-stack program (ruling H7).
- **Activities do not cross machine kinds (slice 6 ruling H6).** A
  `kgpu-display` profile's Activity (modeset, SDL2, Freeciv, ScummVM) on a
  computer that is not a display machine, and an old-stack `kms`
  profile's Activity (LÖVE, ffplay, the FFmpeg video demo) on a display
  machine, are listed but cannot start: the Activities panel disables
  Start and shows the reason, which says to start it as its own computer
  and that slice 8 removes the boundary. Framebuffer Activities start on
  both kinds. On a shell computer, `/usr/bin/modeset` typed in a terminal
  runs the ordinary output, which prints the driver's one `EOPNOTSUPP`
  line and exits (`activity-launcher.spec.ts`, Firefox, WebKit and
  Chromium).
- **Ordinary terminals on a display machine cannot start GL programs.**
  Every terminal of a display machine is ordinary, including the one left
  after the machine's command exits (maintainer ruling 2026-12-02). A GL
  program typed there fails `eglInitialize` with the driver's `EOPNOTSUPP`
  line, which names the dock and `kandelo-page-terminal --display=kms
  COMMAND`. Slice 7 is to let an exec of a GL program join a group by
  itself. A dock action on the machine terminal ends the shell left there
  after the program exited before it starts its command.
- **A display machine's footprint is not budgeted (Open decision 7).** A
  display machine adds the executor's 16 MiB declared ceiling, a WebGL 2
  context in the GPU worker and at most one unacknowledged ImageBitmap in
  the sink. Slice 6 measured it (Chromium RSS about 850 MiB above a shell
  computer, Firefox about 704 MiB; no WebKit footprint;
  [kgpu display memory](measurements/2026-12-01-kgpu-display-memory.md))
  and added no gate: no production code checks any machine kind's
  declared reservation, so a gate for kgpu alone would be uneven.
- **wasm32 only (an initial limitation, maintainer decision 2026-11-28).**
  kgpu needs a memory group, and groups are memory32 only; there is no
  wasm64 Kandelo Rust target either. No package that builds for wasm64
  uses GL today; only the old stack's own wasm64 archives and the wasm64
  variants of its host tests do. At the switch (slice 8) the wasm64 GL
  archives and those test variants go away with the old stack, so a
  wasm64 GL program fails to link. Lifting the limitation depends on
  memory groups gaining memory64.
- **No sharing.** `eglCreateContext` with a share context is
  `EGL_BAD_MATCH`. A pbuffer's storage lives in the kgpu context it was
  first made current with. Making it current with another context is
  `EGL_BAD_MATCH`, with a diagnostic naming the limit, and so is making it
  current after that context was destroyed, because its contents cannot
  be moved. Each kgpu context holds at most 64 such surfaces; the 65th is
  `EGL_BAD_ALLOC`. Slice 5 made window frames kernel BOs, which any
  context may render into, but pbuffers stay per-context storage; share
  groups (`EGL_BAD_MATCH` above) and pbuffers as kernel BOs are later
  work.
- **Thread exit.** A thread that exits with a context current never
  releases it, so other threads get `EGL_BAD_ACCESS` for it, as if
  `eglReleaseThread` had not run.
- **Fork leaks.** A fork child leaks its copy of the parent's driver
  state, once per fork, until it execs or exits. A fork while another
  thread is inside an EGL or GL call is outside what POSIX allows a child
  to rely on. If `pthread_atfork` fails, the driver reports it and retries
  at the next `eglInitialize`; a child forked meanwhile reuses the parent's
  context ids, which the kernel refuses. Its EGL syncs' fds (an imported
  `sync_file`, a native fence's export) stay open in the child with them.
- **EGL syncs.** `EGL_KHR_reusable_sync` is not exposed, and
  `EGL_SYNC_CL_EVENT` (EGL 1.5 core, which needs OpenCL) is
  `EGL_BAD_PARAMETER`. A sync destroyed while another thread waits on it
  is not signaled early, as EGL 1.5 says a waiter is woken "as if
  signaled": the wait continues until the condition holds, as Mesa's fence
  syncs do. Fence timestamps are the time the kernel learned of the
  retirement, not the GPU's completion time, which WebGL does not report.
- **CPU BO entries.** The positive path of a CPU BO entry (one with
  group storage) has no test of its own yet (Task 6 review M5): it needs a
  group shared mapping staged and installed, and no kgpu op writes CPU BOs
  (G10).
- **Image sizes come from the attributes.** `eglCreateImage` models the
  sibling at the dma-buf's `EGL_WIDTH` and `EGL_HEIGHT`; the executor uses
  the BO's own size, so attributes that disagree with the BO give a
  sibling whose modeled and real sizes differ.
- **The watchdog watches submissions only.** A GPU worker that hangs
  with no submission in flight, only display records, is not detected:
  display records are not watched. The
  watchdog's host timer is a `setTimeout`, which a hidden browser tab
  may slow. Two rules keep a slow or stalled host from looking like a
  hung GPU (Task 6 review I1): the host pumps the completion ring into
  the kernel before it asks (`KgpuHost`, transport only), and the kernel
  declares a hang only at a call that comes within
  `WATCHDOG_STALL_SLACK_NS` (2 s) of the time it asked for. A later call,
  after system sleep, a frozen tab, a debugger or a long kernel entry,
  restarts the timeout instead. So a hang is detected late, never early;
  a host whose timers are always more than 2 s late (intensive background
  throttling) detects none.
- **A dma-buf EGLImage's width and height are checked only through its
  size.** The kernel reports no geometry of a dma-buf beyond its byte
  size (`lseek(SEEK_END)`), so `eglCreateImage` checks a kgpu BO's
  claimed `EGL_WIDTH`, `EGL_HEIGHT` and pitch only against that size
  (`egl/image.rs`, Task 7 review M1). A claim of other dimensions with
  the same byte count (32x128 of a 64x64 BO) passes and samples the BO
  as its own 64x64 texture, where Linux would reinterpret the bytes.
  Only the importer's own view is affected; isolation holds. Closing it
  needs a dma-buf geometry query, an ABI change.
- **Dumb buffers on a display machine are memory-group storage.** The
  GPU worker scans a CPU BO out of its memory-group storage, the only
  storage it can reach. A process outside a memory group therefore gets
  `EOPNOTSUPP` from `DRM_IOCTL_MODE_CREATE_DUMB`, and from `mmap` of a
  dumb buffer it got some other way (a PRIME import), with one kernel
  log line per process: "a dumb buffer on a kgpu display machine needs a
  memory-group process (pid N); start the program from the dock or with
  `kandelo-page-terminal --display=kms COMMAND`" (slice 7 Task 3, the
  Gate 7 ruling; `dri::kgpu::refuse_ordinary_dumb`). Before, such a
  buffer was created and committed, and every frame scanned out black
  while the commits succeeded: wlroots' pixman Sway typed in an ordinary
  terminal showed a black screen. Its error is now wlroots' own failed
  dumb-buffer allocation. A grouped process's dumb buffer it has not
  mapped yet names no buffer and shows black, which is its content
  (zeros).

## Signal Subsystem

Signals are delivered at syscall boundaries. When a process has a pending signal:

1. `kernel_handle_channel` checks for pending signals after each syscall
2. If a signal handler is registered (SA_SIGINFO), the kernel writes signal info to the channel's data buffer
3. The glue reads the signal info and calls the handler on the process's stack
   (or alternate signal stack if SA_ONSTACK). For a ppoll/pselect replacement
   mask, handler setup starts from that current replacement mask, then adds
   sa_mask and the delivered signal.
4. After the handler returns, the glue calls `SYS_RT_SIGRETURN` for
   handler-frame state and applies the signal record's exact old mask with
   `SYS_SIGPROCMASK`. For ppoll/pselect, the record contains the mask current
   at delivery while Rust retains a per-TID LIFO wait context. A restarted
   ppoll therefore preserves its replacement mask through resubmission;
   terminal completion or exact post-handler cancellation restores the
   pre-wait mask once. Nested ppoll, pselect, sigsuspend, and pause calls own
   separate contexts. `sigsuspend` and `pause` use that same exact
   post-handler cancellation to restore their pre-wait mask before returning
   `EINTR`. `longjmp` and `siglongjmp` retire abandoned handler/wait contexts;
   `siglongjmp` then applies the jump buffer's saved mask when requested.
5. If the signal interrupted a blocking syscall, EINTR is returned

A terminating default signal is checked before it consumes its queued
instance or changes mask-wait and handler bookkeeping: while a prepared exec
target has an uncertain native close, the Rust `try_*` signal helpers return
`SignalProgress::ProtocolFaultOwned`, which retains the queued signal,
process resources and existing signal state. Legacy delivery calls and the
host-free default signal consumer fail closed if they bypass that ordering.

PTY input follows the same completion path as other signal ingress on both
Node and browser hosts. After the line discipline queues an ISIG signal to
the foreground process group, the host drains kernel wakeup events and
retires signal-killed workers before notifying terminal observers. This also
collects interrupted kernel-owned sleeps immediately; a nanosleep has no
host retry callback that keyboard input could otherwise wake.

The host distinguishes the kernel's internal `EAGAIN` retry sentinel from a
completed nonblocking `EAGAIN`. When a caught signal is prepared while an
internal retry is still blocked, the host publishes `EINTR` without discarding
the prepared `CH_SIG` record. Libc runs the handler before deciding whether
`SA_RESTART` permits resubmitting that syscall.

Features: RT signal queuing with `si_value`, cross-process `kill`/`killpg`, `sigaltstack` with shadow stack swap, `sigsuspend`, `sigtimedwait`, `setitimer`/`alarm` via host timers.

The exception is a channel request whose completion is owned by
process-worker JavaScript. Its ABI 43 request flag tells the kernel not to
dequeue a caught signal into a record that JavaScript cannot consume. The
signal remains pending until libc makes the explicit ordinary-channel
checkpoint after `fork`, `clone`, or a staged-loader import. Handler invocation
and `rt_sigreturn` therefore still occur on the guest side after the host
import has returned.

Exact-thread delivery never degrades into process-wide delivery. `tkill` and
`tgkill` resolve their target against retained live task records in the calling
process; TID 0 and unknown or exited TIDs return `ESRCH`. Cross-process
exact-thread delivery is not yet supported.

POSIX timer scheduling is split at an explicit ownership boundary. The shared
Node/browser host owns wall-clock `setTimeout`/`setInterval` scheduling, while
the kernel owns the timer object, notification-pending state, exact
`SIGEV_THREAD_ID` target, `SI_TIMER` metadata, overrun accounting, and queued
signal lifetime. At each expiration the host calls the ABI-required
`kernel_posix_timer_fire` export and wakes only the thread selected by the
kernel (or the eligible process-wide waiters for `SIGEV_SIGNAL`). The host does
not synthesize timer signals or fall back to a process-wide notification.

Musl implements POSIX `SIGEV_THREAD` with a detached helper pthread and an
exact-thread kernel notification. The helper retains the callback and native
`union sigval` locally. Other timer notifications stage the complete generated
caller-native 64-byte `sigevent`; the process pointer width selects the union
width, and Rust retains its raw bits in a `u64`. The fixed channel delivery
record also carries eight raw value bytes. A wasm64 recipient therefore
receives the complete `sival_ptr`; a wasm32 recipient receives the
target-native low 32 bits. The glue reconstructs the recipient's native union
with `memcpy` so it does not select the wrong union member.

POSIX message-queue notification uses the same Rust-owned signal metadata.
Registration accepts a `SIGEV_SIGNAL` notification only when
`1 <= signo < NSIG`; the first message sent to an empty queue queues one
`SI_MESGQ` record with the registering process's complete `union sigval` and
authoritative sender credentials. The small host drain record is only a wake
instruction—the host does not synthesize a second signal or replace the queued
metadata.

Normal exit status and signal termination are stored separately. `_exit()` and
`exit_group()` retain the low eight status bits, including values 128 through
255; a default terminating signal records its signal number independently.
`waitpid()` therefore emits the POSIX wait encoding without guessing that a
high normal exit code was a signal, while host lifecycle callbacks may still
present the conventional shell-style `128 + signal` value.

Child status is a Rust-owned, per-process record covering stop, continue, and
termination. POSIX replacement semantics apply: a new transition replaces
older unconsumed status, ordinary waits consume it, and `waitid(WNOWAIT)` only
peeks. Stopped and continued reports never reap; consuming termination status
does. The host validates every guest output range before asking the kernel to
consume a record, so an `EFAULT` cannot lose child status or reap a zombie.

Default stop actions park execution cooperatively at the syscall boundary. The
kernel emits a process-transition event. The shared Node/browser host holds
ordinary completions by exact channel identity; grouped completions and their
all-thread resume signal barrier remain in `ProcessTable` until SIGCONT.
SIGCONT changes state immediately even when blocked,
ignored, or caught; SIGKILL can terminate a stopped process. Current Wasm
workers do not provide arbitrary-instruction preemption, so CPU-bound code that
never reaches a syscall cannot be suspended immediately; that boundary is
documented in `posix-status.md` rather than hidden behind host-specific behavior.

## Browser-Specific Architecture

In the browser, an additional layer wraps the kernel:

```
Main Thread                              Kernel Worker
├── BrowserKernel (thin proxy)           ├── CentralizedKernelWorker
├── UI code (HTML/JS)                    ├── Kernel-owned `/` (rootfs + tmpfs)
├── App clients (MySQL, Redis)           ├── Kernel Wasm instance
├── HTTP bridge / TCP injection          ├── Process sub-workers
├── Local virtual network                ├── POSIX socket routing
└── PTY terminal (xterm.js)              └── Connection pump, blocking retries
```

**`BrowserKernel`** (`host/src/browser-kernel-host.ts`): Main-thread proxy that communicates with the browser kernel worker via `postMessage`. This is host/runtime code, maintained beside the Node.js host (`host/src/node-kernel-host.ts`). Browser apps and demos consume it; they do not own it. The current API has two boot paths:

- `kernel.boot({ kernelWasm, vfsImage, argv, env, ... })` — preferred. The main thread zstd-decodes the image and transfers the bytes; the kernel parses it and serves `/` itself, and the worker exec()s `argv[0]` as the first user process. The main thread keeps no filesystem state, and all FS operations stay inside the kernel.
- `kernel.spawn(programBytes, argv, opts)` — legacy. Posts the wasm bytes to the kernel worker; the Rust `ProcessTable` allocates the PID, then the worker attaches host state, starts the process worker, and returns the assigned PID. Kept for transient binary launches (REPLs, test runners, benchmarks) that the kernel can't currently load via fork+exec from a baked binary.

The remaining methods (`pipeRead`/`pipeWrite`, `injectConnection`, stdin/PTY routing, framebuffer registry mirroring, HTTP bridge handoff) are pid-addressed and work the same in both boot paths.

**Browser kernel worker** (`host/src/browser-kernel-worker-entry.ts`): Dedicated web worker that hosts `CentralizedKernelWorker`, following the standard architecture requirement. Process workers are sub-workers created by the kernel worker. Syscall notification remains event-driven through `Atomics.waitAsync`, not channel polling. The browser config uses batch size 1 so every relisten and already-`PENDING` dispatch is deferred through the MessageChannel-backed `setImmediate` queue; this keeps syscall handling and worker messages progressing together under multi-process bridge load. Node.js retains its native/default batching unchanged.

**HTTP readiness ownership:** the page reuses its host while replacing machine
activations, so each activation owns a distinct abort controller for preview
readiness. Preview disposal cancels the active request and retry delay before
removing the HTTP bridge. Guarding only the final UI update would leave the
outgoing activation issuing requests to a retired machine. The current
activation retains its original readiness/request deadlines and error reporting.

**dinit service supervisor** (`packages/registry/dinit/`): Service-supervised demos boot dinit v0.19.4 (cross-compiled to wasm32) as the first user process via `kernel.boot({ argv: ["/sbin/dinit", "--container", ...] })`. It receives the first kernel-allocated user PID (100); PID 1 remains the kernel's synthetic init reservation. The service tree is baked into `/etc/dinit.d/*` at image-build time via `addDinitInit()` in `dinit-image-helpers.ts`. Service types in use: `process` (long-running daemons), `scripted` (one-shot bootstraps that exit cleanly), and `internal` (dependency-only nodes used to express "boot the whole tree" or "pick this engine"). dinit reaps its directly supervised children. A service that daemonizes by double fork leaves its grandchild to synthetic init, which the kernel reaps (see "Orphan adoption"); dinit is not a subreaper here because it requests `PR_SET_CHILD_SUBREAPER` only under `__linux__`. dinit disables restarts by default and enforces inter-service `depends-on` ordering.

**Service Worker** (`apps/browser-demos/public/service-worker.js`): Dual-mode file that acts as both a page bootstrap script (registers itself, enables cross-origin isolation) and a service worker (adds COOP/COEP headers, handles HTTP bridge routing).

### Linux-compatible graphics devices

Kandelo exposes a small Linux-shaped graphics stack through virtual character
devices:

- `/dev/dri/renderD128` accepts the render-node subset used by `libdrm`,
  `libgbm`, EGL, and GLES userspace shims.
- `/dev/dri/card0` adds the KMS subset used for one virtual connector, encoder,
  CRTC, dumb buffers, framebuffer objects, `SET_MASTER`, `SET_CRTC`, and
  `PAGE_FLIP` events.
- `/dev/fb0` remains the simpler framebuffer path for software that writes a
  linear BGRA buffer directly.

KMS now uses device-wide object IDs and framebuffer IDs. Inherited open
file descriptions share their framebuffer table; the last reference removes
its entries. Connector and property queries preprobe every nested output
before writing any of them. The full dynamic mode catalog and cursor path
remain available. See [the compatibility inventory](graphics/compatibility-v1.md)
for implementation and validation status.

The kernel owns the device ABI, fd-local GEM handles, DRM-master ownership,
KMS framebuffer refcounts, BO mmap authorization, and process lifecycle
cleanup. User programs cannot mmap an arbitrary BO id: the mmap offset must
come from `DRM_IOCTL_MODE_MAP_DUMB` on the same open file description. On
`munmap`, `exec`, `exit`, or final fd close, the kernel unbinds BO and GL
memory from the host before those Wasm memory ranges can be reused.

Pixel and GL execution are host responsibilities. The TypeScript host keeps
GBM BO metadata/SAB snapshots, KMS scanout state, and WebGL contexts. GLIO
command buffers live in the user process's Wasm memory; `libGLESv2.a` appends
TLV commands, the kernel validates the submitted range, and the host decodes
the commands against a browser `WebGL2RenderingContext` or a test double in
Node.js. The kernel does not contain GL rendering code.

GL always executes in the kernel worker, on both hosts. Command submission,
queries, and context and surface lifecycle run against
the WebGL 2 context the kernel worker owns (an `OffscreenCanvas`, a transferred
KMS canvas, or an embedder-supplied canvas). There is no main-thread GL
forwarding path: an earlier exported fallback that replayed commands and
queries on the page's main thread had no production caller and was removed.

For `GLIO_QUERY`, the kernel rejects nonzero reserved fields, bounds both
buffer lengths and validates every nonempty guest range before renderer
dispatch. It probes the full output capacity even if the renderer might
return no bytes: queries can consume error flags or mutate object state.
Nonempty null ranges fail with `EFAULT`; zero-length pointers are ignored.
Input is copied before dispatch, so overlapping input/output buffers work.
Failed or oversized host replies return `EIO` without publishing output;
a successful short reply leaves the unused destination tail untouched.
The host-memory bridge still permits address zero as an ordinary byte;
the query ioctl owns its null-pointer semantics.

`GLIO_SUBMIT_QUERY` adds one synchronous ordered request for a nonempty
command prefix followed by a checked query. Its native-width `InOut` header
is 48 bytes for wasm32 or 64 for wasm64. The kernel captures the descriptor,
open file description, session and caller TID once, executes the existing
submit path, then reads input and validates output for the existing query
path. Submit failure prevents query execution; query failure leaves the
already-consumed prefix intact. Both phases retain their native checks,
CPU-image publication and error ownership. Ordinary submit/query requests
keep their existing contract.

The outer ioctl returns success to acknowledge a complete phase result,
including negative per-phase errno values. It does not accept a GL mutation:
only the nested checked reply can commit C binding or reference state. The
client consumes the prefix on every compound return and never retries or
falls back after uncertain execution. Reply and phase data remain heap-owned;
allocation failure takes the original ordinary-flush path before reporting
OOM. Empty command queues keep the ordinary query. This is not rollback,
persistent replay authority or deferred server ordering. The program-surface
digest includes the new transport; normal SDK and product artifacts need a
coherent rebuild. Validation status remains in the compatibility inventory.

Framebuffer selection is authoritative in the host. Ordinary
`glBindFramebuffer` queues the existing command rather than maintaining a C
selector mirror. Image attachment queries optionally return a 16-byte checked
receipt containing the accepted logical container name. Image deletion queries
optionally return a 20-byte receipt containing the invoking context's selected
draw/read container names. Identity is captured after the queued prefix and
before query effects; zero identifies logical default storage, while accepted
attachments require a named container. Legacy 12-byte replies retain their
layout and behavior.

C reserves attachment publication storage and uncertain-completion holds before
query entry. Only a validated successful receipt publishes ownership changes;
definite non-entry releases candidates, while uncertain entry retains them
through the existing group lifetime without replay. Deletion releases matching
object references only in the acknowledged selected containers. Unbound and
peer containers retain their references. The Program digest binds these opt-in
layouts so matching numeric epochs cannot admit older incompatible products.

The combined graphics branch uses ABI 56, one version above current main's
ABI 55, with kernel-host version 3. It joins main's kernel-owned waits,
executable admission and lifecycle contracts with the graphics interfaces
from earlier development versions.
Operation table 17 remains independently versioned. Generated source metadata
and normal SDK/program/package/image artifacts must be regenerated and
validated together after integration with main.

EGL exposes two RGBA8/depth24/stencil8 ES2 configs for ABGR8888 and
ARGB8888 native windows, using one attribute table for enumeration,
selection and queries. Selection honors size minima, masks, exact values,
defaults and explicit config IDs. Config operations require an initialized
display and publish outputs only after validation. Both configs' renderable
masks remain ES2-only; EGL's default ES1 selection filter consequently matches
none. Tools enumerating all configurations use eglGetConfigs. The source
facade supports independent window and pbuffer surfaces. Other EGL core
gaps and normal rebuilt-guest validation remain tracked in the graphics
compatibility inventory.

Operation-table version 16 adds an immutable surface-capability query to
initialized, mapped object sessions in a live display generation. It requires
no context or current binding and grants no authority to inspect ordinary
context-local state. The exact zero-byte input and 16-byte output carry
width, height, maximum pixel count and the completion marker. The renderer
uses the smaller texture/renderbuffer dimension and caps the pixel count
only at the representable EGLint maximum. C caches the accepted limits per
display generation; a malformed reply leaves caller output unchanged.
The kernel worker preserves outgoing GLES errors before querying, without selecting a logical context, changing drawable bindings,
resizing a canvas or claiming KMS presentation. A host without an available
renderer reports failure.

Both configs advertise PBUFFER_BIT. Pbuffer creation validates attributes,
uses generation-owned offscreen storage and preserves the pending native
window target. It stores accepted dimensions and query attributes. Largest
requests obey native dimensions/pixel limits and search smaller pixel budgets
only after definite allocation rejection; unknown completion stops the search.
A context created after its pbuffer reuses its existing offscreen renderer
without resizing or claiming KMS scanout. Context-first KMS ordering and
pump coexistence remain in the lifecycle audit. Texture binding
capabilities remain false, so texture-bound requests fail
with BAD_MATCH. Logical zero dimensions use minimal private native storage;
viewport/scissor initialization honors those logical dimensions. Pbuffer swaps
still validate the current draw surface and flush, without posting. Raw
presentation also recognizes the surface kind and avoid blitting
its private target to the visible canvas.

Core and EXT platform-window constructors validate live GBM dimensions,
format and rendering usage before allocating a backend surface. GBM lookup
uses its locked live registry without dereferencing foreign pointers. The
window format must match its config's native visual; mismatches fail with
BAD_MATCH. Public config IDs remain distinct in context/surface queries.
Both byte orders use canonical RGBA8 native storage. Exported CPU fronts
pack ABGR or ARGB bytes after successful native readback/restoration,
including top-row-first orientation and independent alpha. GPU fronts
preserve logical native color channels. The core attribute parser checks
pointer-width EGLAttrib keys/values before narrowing;
EXT attributes retain their EGLint layout. Requested render buffer and GL
colorspace are stored separately from actual rendering: QueryContext reports
BACK_BUFFER even for a SINGLE_BUFFER request. Public ES2 contexts do not
support sRGB rendering, so both windows and pbuffers retain the requested
colorspace but render linearly as permitted by EGL 1.5 section 3.5.1.

Surface setters support default resolve/destroyed behavior and the no-effect
NO_TEXTURE mipmap level. Unsupported config capabilities return BAD_MATCH.
Texture bind/release, pixmap creation/copy and OpenVG client-buffer creation
now expose entry points and the specific errors required by the current
configuration and GBM platform. They preserve queued GL work and thread
ownership. Implemented EGL functions resolve through GetProcAddress; core
server waits, GL-source images and broader error/lifecycle semantics
remain inventory gaps.

Core EGL image creation reads pointer-width EGLAttrib lists, while the KHR
entry point reads EGLint lists. Both use one retained-image registry and
support the existing dma-buf import target; either destruction spelling
invalidates the same public handle without releasing surviving siblings.
Attribute keys and values are checked before narrowing or importing.
Required plane offset presence is distinct from zero. Validated YUV hints
have no effect on supported RGB images. GL-source image creation and full
CPU/storage metadata conformance remain open compatibility work.

Surface allocation reserves native deletion receipts and every selector update
before creating texture/renderbuffer/framebuffer objects. Checked storage and
read/draw/texture/renderbuffer inverses are checked; a refused restoration or
cleanup is a fatal host fault. Accepted replacement storage stays committed if retiring an old
target fails. Surface destruction retires the
same receipts, preserving the distinction between owned native targets and
borrowed BO framebuffers. Broader resource factories, context loss and unknown
transport completion remain in the compatibility inventory.

EGL client/GL waits flush pending commands and require successful native
finish through the existing empty QOP_FINISH query. The host preserves earlier
GL errors and rejects failed completion or renderer loss, and acknowledges only
after acceptance. Chromium's and WebKit's WebGL `finish()` return before
earlier draws complete, so on those engines the host also waits on a private
buffer copy read back with `getBufferSubData` before acknowledging
(`host/src/webgl/finish.ts`; see "Chromium and WebKit WebGL finish() returns
early" in `docs/browser-support.md`). The C wait keeps current ownership
and reports failure without holding the EGL metadata mutex during completion.
GLES glFinish also exposes failed completion instead of discarding it. Swap
interval validates display/context/draw ownership; every request clamps to the
configs' zero bounds. Retained EGL fence client waits are described
below; server-side wait ordering remains separate compatibility work.

EGL error status and bound client API are thread-local; an unsupported API
bind reports BAD_PARAMETER while preserving the calling thread's prior API.
Current bindings use heap-backed pthread-key records with exclusive context
ownership. Release and thread exit flush before dropping current references;
destroy-current and terminate-current defer backend retirement until release.
Each created EGL context also owns an opaque heap encoder record. The
current thread binding selects that record; it contains the cursor, client
arrays, upload layout, errors, image siblings and returned strings. Each
encoder also owns the mipmap-generation and advertised OES derivative hint
values. Both start at DONT_CARE and remain independent in contexts that
share objects. Hint quality is advisory, but valid values remain queryable
through integer, float and boolean getters; invalid targets or modes raise
INVALID_ENUM without changing either value.
An unbound thread cannot mutate another context's client state. Release preserves the record for transfer
to another thread; final destruction retires its image references and
frees it without selecting it or emitting into another command stream.
Allocation failure precedes backend creation and leaves no published
context. C encoders retain a separate reference-counted name owner. Metadata-only
locks serialize whole-batch buffer/texture/renderbuffer reservations and
shader/program name allocation, including implicit binds. Array bindings
and every VAO's element/attribute capture retain actual buffer records;
namespace deletion does not erase an inactive container's old identity.
Texture 2D/cube units, the renderbuffer binding and framebuffer attachments
also retain explicit C records. First bind fixes texture dimensionality;
wrong-target binds and unrealized/wrong-type attachments preserve old
client references. Inactive FBOs keep an unnamed old record through name
reuse. Binding queries retain logical names; the host canonicalizes native
image views to their logical objects. Ordinary/raw WPK queries retain native
authority. Public
WPK BO texture names are registered after acknowledged creation, and checked
liveness reconciles owner-revoked names before C bind/attachment validation.
Private EGLImage source tokens use a separate registry and never enter the
public GLuint namespace. The inline 32-unit
capacity grows to the queried renderer limit,
with failed growth preserving selection and final teardown releasing it.
Public C texture/renderbuffer binds now wait for a checked renderer reply
before replacing binding references or fixing a texture's dimensionality.
The query and queued paths share native candidate creation and validation;
namespace bookkeeping is reserved before native binding and a rejected
candidate is removed. Accepted query binds also collect retired images.
This establishes definite bind acceptance, while an indeterminate transport
failure still needs lifecycle reconciliation or context-loss handling.
GPU image targets now retain distinct logical texture/RBO identities while
sharing canonical source pixels. Texture views preserve independent sampling
parameters; FBO attachments target canonical storage and retain their logical
query identity. Sampling views copy current source pixels before drawing.
Respecification stages an owned view and retargets all referencing group
FBOs before replacement. Shared container retargeting retains exact host
bookkeeping checks even inside a predicted guest batch: publishing a new
image while a healthy peer still attaches the previous storage would make
attachment reads disagree with sampling. An unpredicted native refusal
resets the submitting context and unwinds the container changes before
the replacement is published. Guest acceptance remains host-predicted;
the private publication checks do not turn native flags into late API errors.
C image holds release old backing only after checked
orphaning. Confirmed holds belong to retained shared object records;
ambiguous imports retain candidate object/image references until final group
retirement. Association revisions prevent older completions from replacing
newer holds. Final reference and replacement cleanup release images outside
the metadata mutex. CPU coherence, concurrent C/native namespace ordering
and indeterminate multi-failure recovery remain open. Public C contexts
now join these object groups; this is not complete image conformance.

Client staging retains a separate buffer-record reference, restores its
pointer/name/serial directly and keeps any pending capture encoder-owned.
The host saves the actual native ARRAY view in a context-local slot across
submit boundaries; buffer collection includes that pin across group
members, including separate index/vertex views. Empty BEGIN/END commands
restore identity independently of public names. The private ARRAY savepoint
uses exact host-bookkeeping restoration before publishing END completion.
A logical reset unwinds its native inverse; refusal by a live renderer is
fatal rather than a later END retry. Context destruction releases its pin.
Full indeterminate-submit recovery and interrupted temporary-name cleanup
remain open.
Name reservation is separate from GPU realization for buffers, textures
and renderbuffers. Their Gen records do not allocate or mutate host object
maps; the first accepted Bind publishes the native object. Delayed shared
reservations cannot replace a peer's realized storage or revive a deleted
name. The C owner still reserves complete batches before returning names.
Local reference cleanup precedes releasing the common owner. The private
shared-owner constructor supplies public C shared-context creation. A
separate group dispatch mutex spans standard buffer/texture/RBO name lookup,
native binding/deletion/attachment and C publication. Metadata locks stay
outside device IO; general indeterminate failure recovery remains open.
User-visible context/surface handles are monotonic. Each backend
session admits one context and surface. The public EGL facade allocates
additional sessions for independent context/surface records within a
generation. Each context has its own encoder and command mapping; current
bindings can select separate draw/read surfaces from other sessions in the
same generation. A surface can survive its session's context destruction.
A retained current old generation can overlap a newly initialized one.
Public C shared contexts join the retained C owner and native/kernel group;
the full API/error and lifecycle audit remains open.

Surface creation uses a 36-byte input/output GlSurfaceCreateInfo:
32 attribute bytes followed by a zero-on-input surface identity. The
kernel returns a fresh identity and accepted dimensions only after the
renderer acknowledges creation. A private copy translates the caller's
GEM handle for the host; the successful guest reply preserves that handle.
Failure leaves caller bytes, context/current state and previous backing
unchanged, with ordered candidate cleanup. The C library stores the
returned ID and uses it for make-current; it no longer assumes ID 1.

The host stages private surface storage before publishing it. Explicit
storage retains its accepted size independently of a shared canvas. A retired
request frees its unpublished candidate. Identity-checked destruction
cannot remove a later surface. Ordinary canvas swap blits private storage
to the visible default target. Source tests exercise
accepted dimensions, retained pixels and stale cleanup across all three browser engines; full
guest marshalling and the public C cross-context facade remain unvalidated.

The GLES bridge exposes a GLES2 API over WebGL2. Operation-table version 2
adds commands while preserving version 1 tags and payloads. `GLIO_INIT`
accepts versions 1 through 17, and rejects zero or newer versions with `ENOSYS`.
Its version and extension strings describe that API. Extension queries carry
an optional operation-table version: legacy requests retain their empty list,
while version 2 advertises bridged capabilities. Optional float rendering and
filtering extensions appear only when the host enables them. Uniform
reflection, vector/matrix uploads, indexed draws, texture updates and
depth/stencil operations use the same command/query path as other programs.
A submitted command batch is structurally validated in full before dispatch;
an invalid trailing TLV record cannot execute earlier records in that batch.
This does not roll back valid commands that report ordinary GL errors.
The source-only host gate is `cd host && npx vitest run --config
vitest.graphics.config.ts`; rendered and guest integration checks are separate.
Uniform getters use one checked, fixed-size renderer reply carrying count
and values. They do not depend on an earlier reflection call or a C width
cache. Shared program/location associations validate ownership and link
state before reading without changing the current program. C publishes
only a completed successful reply; failed or malformed results preserve
caller output. Table 7 adds this query, preserving all older
tags/layouts. Table 8 adds checked active-uniform chunks and context-owned
name lookup transfers in the existing 64 KiB query messages. Uniform
locations are numbered per program, as Mesa and native ANGLE number them
(decision D-41, `host/src/webgl/uniform-layout.ts`): active uniforms in
GetActiveUniform order from 0, one location per array element, no
location for `gl_` built-ins or host-private variant uniforms. Ported
software (and dEQP-GLES2 `performance.shader.operator`) uses one
program's location with another program of the same declarations
current, which works on Linux drivers. Uniform* resolves a location
against the context's installed executable, GetUniformLocation and
GetUniform* against the named program's latest successful link; a
location the current executable lacks, or a mismatched signature, is
`INVALID_OPERATION`. A relink with an identical active set keeps the
previous numbering. Lookup transfers are token-checked, replaced
or cancelled independently per context and released on retirement. C
publishes reflected metadata/names only after accumulating every requested
chunk. Fixed C name/reflection buffers are removed. Shader-name translation
beyond WebGL limits and the full setter/link audit remain open.
See [the graphics compatibility inventory](graphics/compatibility-v1.md).
Texture uploads copy shared and
possibly unaligned guest bytes into the typed views WebGL requires. GLES2's
unsized float, red/green and depth formats map to equivalent sized WebGL2
formats. New opcodes occupy unused slots; existing opcode numbers and record layouts are
preserved. Buffer allocation also accepts a data-free record carrying its size.

Canvas-backed default framebuffers render into an offscreen color buffer with
24-bit depth and 8-bit stencil, then blit the color buffer at presentation.
GPU-backed Wayland window buffers also own 24-bit depth and 8-bit stencil
attachments. Allocation checks framebuffer completeness and restores the
shared context's texture, renderbuffer, and separate read/draw framebuffer
bindings. Destroying the buffer releases all three GL objects.
Host surface records own presentation allocations independently of context
state. An explicit live surface keeps its target when its context is
destroyed and recreated. Draw/read selectors retain their surface records;
retiring the owner description defers target deletion until both kinds of
reference end. Framebuffer zero resolves the selected draw and read targets
separately, including a combined `GL_FRAMEBUFFER` bind. A candidate resize
allocates a complete replacement before changing the surface or any of its
selectors. Failed allocation preserves the previous target and pixels;
successful replacement preserves user FBOs and updates selecting contexts.
Kernel and host selectors now resolve independent draw/read surfaces across
object sessions within a live display generation. The kernel checks PID,
generation and validated current TID before backend entry. Retired owners
cannot grant new selection. Explicit destruction is busy while selected;
owner close, unmap or termination retires its ownership while existing
current selectors retain storage. One canonical surface record owns its BO
hold, independent of the number of owner/draw/read references. The public C
facade now owns separate context/surface records and exposes independent
draw/read selection and shared object-group creation. C image holds belong
to retained group records and program metadata belongs to the host group.
Kernel surfaces hold their target BO independently of GEM handles. An acknowledged update transfers that hold only after acceptance;
rejection releases its candidate and preserves the previous hold. Native
surface destruction/unbind precedes the final host BO destruction effect.

Graphics cleanup identity and surface BO holds are shared across inherited
open descriptions; command mappings and current-thread authority remain
local to the creating image. Closing or execing a child cannot retire the
parent's renderer. Final description close releases it once. The creating
image also keeps weak cleanup references, so exec, exit, forced removal or
command-memory unmap revokes its native binding even after its last local
fd closes while a child retains the description. Weak references do not
extend description or storage lifetime. They carry mapping bounds for
revocation, never submission authority in the child. General forked GEM
handle-map sharing remains an open part of the full OFD model. Current
cleanup reachability also survives closing a context's last local fd while
a child retains that description: replacement or thread retirement releases
its former selectors before their final BO destruction. Backend rejection
preserves the prior current references.

Host surface lookup grants new selection only through a live owner on the
same process and renderer. The kernel worker selects the actual records; framebuffer zero and swap use the selected draw/read
resources. GPU retargeting prepares all affected default references and
drawable metadata before publication, then changes the canonical record
without native calls or allocation during commit. User FBOs, independent
read targets and viewport/scissor state are preserved. The BO registry now
keeps original width/height separately from padded stride, so accepted
kernel retargets retain actual geometry.
The multiplexer restores masks, stencil operations, clear values, dither,
constant vertex attributes, independent 2D/cube texture bindings and pixel
storage state when switching guest contexts. A scalar constant-attribute
clearing range survives full invalidation and retirement; incoming indices
enter that range before the first fallible native replay prefix. Replay
bounds it by a checked native attribute limit, restoring incoming constants
or the default `(0,0,0,1)` even after former owner metadata is discarded.
Only accepted vertex-attribute limit queries populate that immutable native
limit cache; unavailable or rejected queries refuse entry and can retry. Generic native
callbacks mark all attribute constants unknown before callback effects, so
restoration covers the entire accepted native range, including indices absent
all guest shadows. No guest bindings, attribute values or sparse key sets are
retained by that clearing range. Full replay still has its existing unchecked
native-error behavior; this change closes lost reset coverage, not acceptance
checking for every state replay. Queued constant-attribute setters validate the
index against the accepted native limit before any write or shadow growth.
Their old scalar value enters the native repair journal before effects, and
new shadow values publish only after checked acceptance. A refused inverse
is a fatal host fault. Existing private tuples
update without a Map clone; new indices reserve only valid native slots before
publication, rather than copying historical invalid entries. Synchronous native-state queries
select the caller through that same multiplexer after destination preflight.

Fixed GPU KMS presentation helpers capture the actual native read/draw FBO,
pack-buffer/layout, scissor, color mask and clear-color selectors through a
checked native query before each synchronous operation. They compare that
snapshot with the selectors needed by that operation and reserve inverse
records only for writes that will actually be attempted. A write whose value
already matches is omitted along with its redundant inverse. Every attempted
native operation still receives its checked post-call error capture, and a
refused inverse is a fatal host fault.

Owned RGBA/UNSIGNED_BYTE readback uses zero pack row length and skips. It
retains captured PACK_ALIGNMENT 1/2/4/8 when that alignment divides width*4;
otherwise it selects alignment4. Thus alignment8 is retained for even widths
and temporarily changed for odd widths. Primary scanout still blits then
clears alpha to1 with RGB masked off. Its alpha-only clear retains the captured
clear RGB; when captured clear alpha is already1, no clear-color write or
inverse is needed. This is per-operation native-state admission, without a
persistent selector cache, pixel cache or presentation/frame elision. Storage
ownership, context-loss gates, operation order, alpha semantics and final
restoration/repair requirements are unchanged.


The host now has a retained native-fence owner as a prerequisite for EGL
sync support. Creation reserves a private candidate and deletion receipt
before inserting the native fence; publication is separate from acceptance.
Public-token destruction prevents new lookups while existing waiter leases
retain the actual native context and sync object. Context destruction does
not retire these references. Final session removal revokes public authority;
the final waiter release permits checked deletion. Failed deletion remains
in the existing native-retirement queue and blocks dependent admission.
Records retain native handles and private error flags, with no guest memory
or binding callback. Kernel teardown captures errors from all
retained native contexts, including fences whose creator is already gone.
Operation table 17 connects this owner to create/status/release queries.
Each request carries one nonzero, monotonically allocated client token;
its 16-byte reply contains status, echoed token, a signaled bit and magic.
The client knows the token before creation, so cancellation can retire a
lost reply and tombstone a request delivered late. Duplicate creation
returns the retained identity without inserting another native fence.
Creation requires current-thread and live-display authority. Status and
release require a mapped, native-live object session owned by the caller,
including after its creator/display root retires; this grants no ordinary
GL query authority. Replies publish creation only
after output acceptance. Empty-payload flush has a separate acknowledgement
and does not imply completion. Public C glFlush submits the encoder before
requesting this native flush, and preserves GL error reporting on failure.
Internal encoder-only submission retains its separate helper contract.

Core eglCreateSync, eglDestroySync, eglGetSyncAttrib and eglClientWaitSync
now use generation-owned records and never-reused public handles. Each
record reserves heap request/reply storage and a reply mutex before native
creation, and independently retains its creator's initialized session.
Destroying the creator does not invalidate its syncs. Public destruction
invalidates future lookups while existing waiters keep their references;
display termination invalidates public handles while in-flight waits retain
the old mapping and descriptor. Unknown creation and deletion replies keep
the known token for idempotent cleanup; unresolved cleanup gates further
allocation on that session instead of discarding ownership.

Client waits poll outside the EGL metadata lock, serialize only each wire
reply, and use monotonic elapsed time for finite waits. They yield between
polls, implement zero/FOREVER timeouts, and flush the waiting thread's
current context only when requested and initially unsignaled. Cancellation
releases the waiter reference. Metadata retirement disables cancellation
until unlocking, so a cleanup ioctl cannot strand peers. The four
KHR_fence_sync spellings share these records, retain 64-bit timeout values,
validate their narrow input lists independently and copy only EGLint-sized
attribute outputs. Unsupported types produce KHR's BAD_ATTRIBUTE rather
than core's BAD_PARAMETER. EGL advertises EGL_KHR_fence_sync and the C GLES
extension layer adds GL_OES_EGL_sync, indicating that this client API can
place fences.

eglWaitSync and EGL_KHR_wait_sync (`QOP_SERVER_WAIT`) rely on the host
executing every accepted submission before `host_gl_submit` returns, and on
fences being created only while their session has no queued work. The guest
names the fence's session by its own fd; the kernel replaces that fd with
the session identity of an object session the same process owns, so the host
never interprets a guest fd number. When the fence and the waiting context
share one physical WebGL context, the host issues the native `waitSync`
barrier. Separate physical contexts share no native command stream, so the
host answers `CLIENT_SIGNAL` and the C facade observes the fence's signal
before eglWaitSync returns; later destination commands therefore follow the
source work. That is stronger than the minimum server-wait contract and
never passes one context's sync handle to another. The definitions still
require the normal combined graphics build and conformance phase.

Owned drawable allocation leases now retain the native framebuffer,
dimensions and private retirement receipt independently of the mutable
surface or its selecting bindings. Resize may publish fresh storage while
a retained allocation remains usable; surface destruction revokes lookup
without deleting that held allocation. Existing leases may clone their
hold after retirement, while a new lookup cannot acquire a retiring receipt.

Native retirement distinguishes a deliberate reference hold from failed
cleanup. Held allocations and their retirement dependants do not block
admission, so retained work can execute and release them; the last release
captures selected-owner errors and deletes the storage in the same call
(at the end of the native change in flight, if any). A deletion or a state
restoration that a live renderer refuses is not retried "before later GL
work": nothing guarantees that work will come, the host created and still
tracks every object involved, so a live WebGL renderer has no valid reason to
refuse, and the refusal means host state no longer matches the renderer. It
is a fatal host fault (`NativeGlFault`, `host/src/webgl/native-recovery.ts`),
reported through the kernel's `onHostFault` before it is thrown, so the
kernel worker stops exactly as for a trapped kernel export on Node and in
the browser. The reporter latches the original fatal cause before invoking
shutdown callbacks. Reentrant reporting or a second failure during final
cleanup rethrows that same cause without reporting another transition.
A kernel-export failure raised by the reporter retains its exact branded
identity through cleanup. Installing a new kernel's reporter clears this
latch; ordinary per-context resets do not enter this fatal path.
A lost renderer is the exception and a normal event: its
objects and state are gone with it (including after a restoration of the
same context object, detected through the renderer's loss count), so cleanup
completes without native calls, pending restorations are dropped, and the
bindings that used it report the loss as a graphics reset through
`host/src/webgl/renderer-loss.ts` (`ENODEV` replies).
Native cleanup keeps the object's original renderer generation, even when
its deletion receipt is first created after restoration. Independent native
owners and exported images copy that generation without retaining a guest
binding. A synchronous loss result advances it before the queued canvas
loss event, which does not count the same loss twice. Ending a context
clears its session's observation baseline, so a new independent context can
use the restored renderer. Hosts without canvas events observe restoration
when a new owner begins, so its next physical loss is detected too.
Refused cleanup of that new generation remains
fatal; a logical guest reset alone does not discard live native resources.
Prepared program-query custody also separates public names from native
executables. Deleting a program with no logical current context removes its
name even while private query pins retain the native program. A sharing peer
therefore cannot select or query that deleted name. A program still current
in a peer remains delete-pending until that context unbinds it. The last pin
releases an unnamed executable through the existing exact native cleanup,
including fatal refused deletion. This custody foundation does not enable
local guest program-selection validation or its deferred command path.
The same leases cover borrowed GPU BO allocations through a native-only
allocation receipt copied into the surface record. Public BO retirement
revokes lookup while existing leases keep the old allocation usable. A
replacement BO with the same numeric ID receives a distinct texture ID,
receipt and storage. New holds cannot revive a retiring allocation; existing
holds may clone. Surface destruction drops its allocation description
without taking over the kernel BO's ownership.

GPU BO allocation now reserves native cleanup before creating its texture,
framebuffer and depth/stencil buffer. Checked creation, storage setup,
completeness and selected texture/renderbuffer/read/draw restoration all
precede publication. A refused inverse restoration is a fatal host fault. The kernel host import captures
selected-owner errors before this private utility runs. Cleanup receipts
can enforce member order, preserving canonical texture backing after a
rejected container deletion and skipping members already accepted.
Retained execution groups remain part of raw BO-view retirement even after
public context replacement.

Context execution leases separately retain a native execution owner after
public context destruction or session removal. Acquisition reserves a fresh
public slot before work can be accepted. Destruction revokes lookup and
clears the old guest command view; the session may
create a replacement context with fresh local state while existing leases
continue to use the old native identities. Public fence ownership remains
session-scoped. Existing execution references may clone after revocation;
fresh lookups cannot revive the retired context.

Final execution release captures selected-peer errors before forgetting
the muxer's current state. Failed capture or native cleanup retains a
renderer-scoped retirement record. Admission retries failed unreferenced
records before new native work, while intentionally retained executions
remain usable. Native cleanup receipts retain local containers, shaders,
programs and default textures; checked image/buffer retirement preserves
rejected ownership without replaying accepted members. Live share-group
peers continue owning their shared objects. These are source ownership
models; normal submits still drain synchronously.

GL submission now captures only the requested command span into an owned
SubmitFrame before validation. Kernel-worker dispatch validates and decodes
that same snapshot, so guest rewrites or renderer
callbacks cannot change later accepted records. Captured typed-array
accessors avoid overridable source properties. A frame is admitted once,
consumed before dispatch, and cleared on session/process purge. A failed
or partially executed packet is not replayed.

Empty queue entries release their actual lane membership without rechecking
DRM master authority. The file grant may change after admission, and failed
dispatch can stop the drain immediately. Cleanup must release the consumed
binding's references in that same turn rather than wait for another drain.

During synchronous dispatch the binding temporarily exposes the owned bytes
to the existing decoder. Finally restores its cached guest view only if a
memory rebind or teardown has not replaced it. Drain
remains synchronous: deferred server waits still need per-work drawable
selection, dependency ownership, query/presentation barriers and asynchronous
retirement. Command snapshots
and execution leases do not yet implement server ordering.

`GLIO_QUERY` and `GLIO_SUBMIT_QUERY` execute their query and publish its
result within the ioctl (`gl_query_request::GlQueryRequest`); there is no
retained or parked query path between the kernel and host.

The retained server-wait source model separates command custody from result
custody. A queue owns the exact source `GlFenceLease`, destination execution and
operation ticket; an accepted wait survives result cancellation or Forget.
Same-native ordering uses the captured sync handle, while foreign-native
ordering polls that source on later host turns without blocking peer streams.
A fence lease also pins its actual native-retirement journal, so the sync is
not deleted while a query or wait still owns it. Public kernel
source-fd capture, scheduling and lifecycle activation remain required before
this source model supports end-to-end EGL server waits.

Variable shader/program queries use a context-owned copied-result transaction.
The C facade requests one original log, source, active-variable record or
attached-shader list through `QOP_OBJECT_CAPTURE` (0x34). BEGIN captures both
metadata and the requested prefix; CHUNK copies those independent bytes and
never re-reads an object that another shared context may have changed. RELEASE
acknowledges disposal before C publishes any caller output. Unknown completion
never replays the original query. Each context admits monotonic caller tokens;
stale cancellation cannot dispose of a later capture. Public context retirement
and canvas detachment revoke copied storage separately from native execution
custody. The 64 MiB copied-storage budget is independent of the 64 KiB transport
limit and fails with OUT_OF_MEMORY rather than silently truncating a query.
This source implementation still requires rebuilt runtime validation.

The host import returns success only after a live renderer accepts creation;
the kernel publishes its context identity afterwards. Missing, lost or
throwing renderers leave creation retryable and do not claim the KMS canvas.
EGL exposes backend allocation failure as
`EGL_NO_CONTEXT` and `EGL_BAD_ALLOC`. A Node host without a rendering
backend follows the same failure path as a browser without a usable context.
Each GL open description has a distinct kernel-issued session identity.
Initialization distinguishes display roots from object sessions. A root
returns a fresh generation identity; an object session must join a live
same-process root using its descriptor and generation. Duplicated root
descriptors retain authority until the last alias closes. Revocation or
final close prevents new contexts, surfaces and positive binds, while
already-current children retain submit/query/release/destruction paths.
Descriptor reuse cannot revive an old generation. Roots have no command
mapping or renderer and therefore send no renderer unbind on cleanup.
An EGL native GBM device selects its exact DRM open file. Display roots
still keep their GL state on separate render-node files, so independent
EGL displays may reference aliases of the same native file without
colliding. `GlInitInfo.display_fd` on a DISPLAY initialization selects a
held DRM file, or -1 keeps that render file's own identity; OBJECTS still
joins its display root. The kernel validates the selected file before
publishing state and passes its stable identity to the host. It does not
infer native display or master authority from the process ID.
The GBM library resolves native handles through a live-device registry
with monotonic identities. EGL display handles are cached by device
identity, independent of recycled heap pointers. Immutable display
records are atomically published for safe handle validation; each record
selects its active generation under the context lock. The default display
chooses a primary DRM file. Each initialized generation owns a CLOEXEC
duplicate of its native file until final context/surface/sync retirement,
including after public termination. Display metadata has process lifetime.
KMS scanout advertises the same thirteen formats accepted by ADDFB2:
XRGB8888, ARGB8888, XBGR8888, ABGR8888, RGB565, R8, GR88, the four
2101010 orders, and ABGR/XBGR16161616F. Every presenter (a 2D canvas or a
WebGL canvas) outputs 8 bits per channel, so the CRTC behaves like one
connected to a monitor at 8 bpc: a 10-bit channel is shown as
round(v * 255 / 1023) and a half float clamped to [0, 1] (NaN as 0) as
round(f * 255). The reduction is defined once and applied identically on
every presentation path, on the CPU for the 2D blit
(`host/src/dri/scanout-format.ts`) and in the CRTC output stage's shader
for every WebGL path (`host/src/webgl/kms-color-stage.ts`), because a
blit or a readback would leave the rounding to the driver (and refuses
float-to-fixed blits outright): the same framebuffer must look the same
whichever presenter shows it. The gamma LUT is indexed by the reduced
8-bit value, as an 8-bpc legacy LUT is. Framebuffer admission
checks complete visible row extents against BO backing before retaining or
publishing an FB. GPU views also remain within the native texture extent;
valid padded RGB565 CPU views remain admitted. Nonzero-offset presentation
and the complete layout/modifier model remain incomplete. CPU presenters validate
visible row lengths and pitch before copying. The 2D presenter converts
little-endian pixels to opaque RGBA; the WebGL presenter uploads each
format to its own texture (RGBA8 with a shader channel swap, RGB565, R8,
RG8). Pixel snapshots are copied
under the kernel entry before detached presentation. The low-rate
unflipped-write check compares the entire owned snapshot against the last
upload instead of relying on a sparse hash that could miss one pixel.
This does not complete flip admission/vblank ordering or all buffer views.

The EGL library retains one heap record per display generation. Public
lookups use that display's active generation; thread bindings retain their actual
generation's descriptor, mapping and encoder after termination. A new
initialization can therefore overlap old current resources. Successful
replacement releases the old generation after backend acceptance; a failed
bind preserves it. Images retain their importing generation so cleanup
cannot close a reused numeric GEM handle on a newer description. Image
lookup acquires a temporary reference before a GL sibling is installed,
and termination revokes public image handles under the same reference lock.
Public image tokens are monotonic, independent of heap addresses, so a
recycled allocation cannot revive a deleted or prior-generation handle.
Command buffers, native object maps, shadow state, queries and
retirement are selected by process plus session. Process-only registry
lookups refuse ambiguity. Closing or unmapping one session leaves sibling
sessions intact, while process memory growth invalidates every cached view.
KMS canvas ownership is retained until its last claiming session releases.
GL context identities are also kernel-issued and returned by creation;
foreign texture imports select the exact context. Cross-process inherited
descriptions cannot operate another process's renderer or invalidate its
command mapping; final cleanup retains the renderer's original process.
Context creation can name a live source context in the same process
and display generation. The kernel validates authority before backend
entry; the host joins the new context to its source's object maps before
acknowledgement. Source-session lookup preserves local bindings, errors, default textures and FBO/VAO containers.
Cancelled creation removes only its unpublished member. Source destruction
leaves surviving members and their shared storage usable. The C facade
still rejects sharing until its own client object/reference layer can join
that group safely; see the graphics compatibility ledger.
The kernel owns each session's current thread identity. Bind requests name
the context and both draw/read surfaces; zero surfaces bind surfaceless,
while an all-zero request releases the caller's bindings. Submit, query and
foreign-texture operations require that authoritative thread identity.
Another thread cannot acquire a live binding. A replacement is acknowledged
before displacing the caller's prior binding, and thread exit revokes it.
The first accepted bind initializes viewport/scissor from the drawable,
including zero dimensions for surfaceless; later binds preserve client state.
Native Wayland window resizing updates an existing GPU target atomically
without destroying its current EGL surface. Failed updates preserve the old
target and attached size. This path currently requires an existing GPU
window target on the same native renderer. Native Wayland buffers own
independent render descriptors rather than borrowing a current context's
fd. EGL transfers BO names into context/surface sessions through PRIME,
closes export capabilities and temporary imported names after the operation,
and preserves names already owned by images on the generation descriptor.
Resize queries update only after accepted retargeting. Public surface
queries report stored accepted dimensions and attributes; deleted handles
remain invalid while current bindings retain storage. Native/source-browser
checks cover multiple public contexts, independent surfaces and generation
overlap. Share groups, the full lifecycle/error audit, normal guest-artifact
and conformance validation remain pending.

Surfaceless bindings use a context-owned native framebuffer with no
attachments to represent the absent default framebuffer. It has no guest
name, cannot accept guest attachments, and is retired with its context.
Native completeness checks therefore reject clear/draw/copy/read commands;
the status query exposes `GL_FRAMEBUFFER_UNDEFINED_OES`. The GLES extension
list includes `GL_OES_surfaceless_context` for this host behavior. First-bind
allocation failure preserves the prior drawable and reports failure to EGL.
User framebuffer objects remain usable. Read/draw framebuffer state is
retained independently through native context switches; deleting a bound
user FBO restores the appropriate default target. Native readback errors
are retained for glGetError and return no output bytes, so libc does not
overwrite the caller's buffer with an unsuccessful reply. These source
semantics still require guest CTS and combined-artifact validation.
Native GL errors are drained into the outgoing session's error flags before
renderer switching or invalidation. Error queries merge native and retained flags before
consumption, so another session cannot consume them or repeat a duplicate.
A failed drain preserves the outgoing flags for a later retry and does not
prevent cleanup. Queue dispatch reports renderer exceptions as EIO and
releases the consumed frame. Complete GL negative-API coverage remains open.

Because native flags are sticky and owned by the selected session until a
capture moves them, the host reads them (`getError`, a synchronous renderer
round trip, a GPU-process IPC in Chromium) only where something depends on
the answer. Flags are captured when ownership changes (a muxer switch or
invalidation), when the session queries them, before native work that
would otherwise absorb them into another owner (a pending repair or
retirement, a fence poll, a storage lease's release), and before and after
device operations. A submission or query entry with no pending repair or
retirement captures nothing. A guest call keeps its own exact check only
where host bookkeeping commits on native acceptance that the host cannot
know in advance: object creation and deletion (names, fences, VAOs,
framebuffers), shader compilation, attachment and program link/use,
framebuffer binding with its selector rollback, blend factors and depth
range (whose WebGL-specific refusals the host does not pre-validate), image
and storage commands, and attribute arrays at or past the renderer's limit.
A capability toggle on one of ES 2.0's nine capabilities, and an attribute
array below the limit already read from the renderer, cannot be refused, so
they commit their shadow with no check. Host device operations built from
state they just read (KMS blit and readback) check once per dependency
group: the selectors before the blit or readback that reads and writes
through them, the blit and alpha mask before the clear that relies on the
mask; their inverse is one batched group whose single check still turns a
refusal by a live renderer into a `NativeGlFault`. A flag therefore reaches
the guest exactly once, possibly in a different order relative to other
pending flags than a per-call drain gave; ES 2.0 section 2.5 leaves that
order to the implementation. A renderer whose flags never clear still fails
loudly at the next capture, and context loss is still detected at every
entry (`renderer-loss.ts`).

Framebuffer name deletion separates reversible selector changes from
irreversible native retirement. It reserves an empty native cleanup ticket
before unbinding, commits the logical name/attachment removal after the
selectors accept, then retires the native framebuffer through that ticket.
A live renderer's refusal is fatal and leaves explicit pending ownership;
it cannot be predicted as a successful deletion followed by a context reset
that loses the native handle. Failed selectors retain their native inverses
and keep the public name. This uses the existing retirement protocol on
Node and browser, with no new wire field or version.

Guest execution now uses host GLES validation as the acceptance authority
(`webgl/native-batch.ts`). Each submitted frame, result-bearing query and
present runs in one synchronous native batch, including muxer replay and
CPU-image preparation/publication. Checked calls on that guest's error owner
execute without native `getError`; guest-owned inverses use the same policy.
Native flags are sampled at batch completion before another logical context
can acquire the shared renderer. A clean submitted batch takes one error
sample. A `glGetError` query that only reads host-owned flags issues no
native sample; muxer replay or utility work on that path still marks native
execution and receives its boundary sample.
Fence creation, status queries and same-renderer server waits share this
batch policy too; retained fence leases borrow the requesting error owner
only for that synchronous execution, without storing a guest binding. Fence
creation/status errors reset that binding before a reply or new fence is
published. Export/release paths with no native work need no sample, and
retained sync cleanup remains available after the guest context resets.
Off-batch or foreign-context polling keeps exact private checks and preserves
the previously selected guest's flags separately.
Private allocation and retirement owners still use exact checks where native
success is required to publish or delete a handle. If such a check discovers
an error within a guest batch, it routes the error to that batch's reset
policy instead of swallowing it in a private error queue. Private buffer
transfers also retain exact checks while a guest batch is active: allocation,
selector changes, chunk reads/writes and restoration must succeed before a
shared or derived view becomes valid. An early logical reset unwinds nested
native changes and retires unpublished buffers before another context can
acquire the renderer. Refused restoration on a live renderer remains fatal;
physical renderer loss drops the obsolete native state. These checks do not
change guest-command acceptance or consume previously recorded guest flags.
Private ARRAY savepoints and widened/padded index draws also check their
selector finalizers before discarding the inverse. Guest draw acceptance
remains predicted. A private restoration cannot claim completion merely
because the active guest owns the same error queue; if its final sample
were deferred, the batch could reset after losing the inverse needed to
restore shared native state. These checks run on those private paths;
direct index draws do not acquire a new restoration check.
Private image allocation and preservation copies also require native success
before a sibling view is published. Refreshing an image view leaves its sync
count stale until the private copy succeeds, so a healthy peer cannot skip a
needed refresh after the submitter resets. Possible writes remain counted
through reset unwinding for exported siblings. Framebuffer attachment and
sampling must resolve coherent contents for the accepted shared generation.

An unpredicted native error resets the guilty logical binding, emits a
`gl-context-reset` host diagnostic naming its process, session, batch and
entry, and returns `ENODEV`. Later work on that binding executes nothing;
unrelated logical contexts keep their renderer and objects. The guest's
robustness handling records that context's reset. A failure-only checked
`QOP_CONTEXT_RESET_SCOPE` receipt distinguishes a logical reset from physical
renderer loss before libc invalidates any shared peer. Only a known physical
loss propagates to the EGL share group; a logical reset leaves its healthy
peers and shared objects usable. An unavailable or malformed scope receipt
prints a diagnostic and retains the reset locally; peers learn a physical
loss from their own device replies. Reset/error getters remain local after
that observation. Native `OUT_OF_MEMORY` uses the logical reset path:
WebGL's asynchronous allocation failure is an approved platform boundary,
rather than a late API error attributed to a later command. Native flags
never enter the guest's API-error queue on these paths. Host validation and
the guest's client-error trailer own those flags.

The native-divergence audit (`webgl/native-audit.ts`) remains opt-in through
`KernelConfig.glAudit`. It instruments every native method and compares the
observed error with the host prediction, naming the native call, kernel
import, process, session, batch and guest operation. The gap inventory in
`webgl/native-predictions.ts` identifies rules needing additional coverage.
`"record"` collects per-call findings; `"fatal"` latches a `NativeGlFault`
at the first divergence. A validation divergence under either audit mode is fatal, so the production
reset cannot hide it during audit validation. Native OOM and actual context
loss remain reset boundaries in the audit too. The audit
adds a native round trip per call and is disabled by default. Node has no
WebGL renderer and keeps its documented loud initialization failure.

The first audit of dEQP-GLES2, dEQP-EGL and the compositor sessions on
Chromium found every native refusal at a site the gap table already named,
all in dEQP's negative API cases, plus one host defect: a texture view of a
renderbuffer EGLImage was allocated with RGBA/UNSIGNED_BYTE whatever the
renderbuffer's format, which WebGL 2 refuses for RGB565. The host now
evaluates those rules itself (`webgl/es2-validation.ts`) and records the
GLES 2.0 error before any native call: TexParameter values (table 3.10),
TexImage2D and CopyTexImage2D sizes and border, sub-image bounds of a level
the host recorded, RenderbufferStorage's target, size and binding rules,
AttachShader's one shader per type, BindAttribLocation's index and `gl_`
prefix, and attribute array indices. Framebuffer completeness for draws,
clears, reads and copies combines the ES 2.0 clauses WebGL 2 does not apply
with the renderer's own `checkFramebufferStatus`, asked once per framebuffer
whenever its inputs change (`image-sizes.ts`), so an incomplete framebuffer
is refused before the call rather than by `getError` after it. Sibling
views take the transfer pair WebGL 2 requires for their sized format.
The host also predicts rules real applications reach on hot paths, so the
renderer is not asked about them either: CreateShader types, UseProgram of
a program whose link the host saw fail, a texture bound to a target other
than the one recorded at its first bind, sampler uniform values outside the
texture units (WebGL's INVALID_VALUE, which the guest has always seen
here), BufferData usages, and WebGL's rule that client pixel data must
cover what a TexImage2D or TexSubImage2D reads at the current unpack
alignment. What remains left to the renderer is listed with its rule in
`webgl/native-predictions.ts`. Node has
no WebGL renderer, so there it has nothing to instrument. Running suites
with it is described in
[graphics conformance testing](graphics/conformance-testing.md#native-divergence-audit).

Translated sampler-array lookups use private dispatch functions with
constant native indices (`webgl/sampler-arrays.ts`), because ESSL 1.00
accepts loop-indexed sampler arrays while ESSL 3.00 requires constant integral
indices. Dispatch preserves one evaluation of the coordinates and index,
selects one lookup, carries the c = 0.5 flag, and preserves guest `out`/`inout`
parameters. Guest sampler-array parameters are flattened into scalar sampler
parameters too. A standalone WebGL page reproduces a Firefox 153/155 link
crash when array-parameter elements are forwarded to another function;
scalar parameters avoid it (registry
`FIREFOX-SAMPLER-ARRAY-DISPATCH-LINK-CRASH`). Shaders without an indexed sampler
lookup get no dispatch helper. This is shader work at compile time and adds
no host draw-time branch.

The guest side of the same contract keeps `glGetError` off the transport
when the answer is already known. Applications that check every call (a
debug GL wrapper is `glGetError(); call; glGetError()`) otherwise pay a
synchronous kernel-worker request for each check, most of them with
nothing queued since the previous answer. `glGetError` sends the
`QOP_GET_ERROR` retained-drain form (`shared::gl::error_drain_receipt`): queued commands
ride as the compound submit prefix, the encoder's unacknowledged client
flags ride in the request mask, and the renderer captures native flags and
moves every recorded flag, oldest first, into a checked reply that also
says whether any flag was retained. libGLESv2 holds the moved flags in the
context encoder beside its own client flags and returns one per call. When
nothing was retained, only proven infallible scalar setters have been queued
and no graphics-device request has been made since (libEGL counts every request
from both libraries, process-wide; a fork child's count is advanced by a
`pthread_atfork` handler), no command can have recorded a new flag, so
`glGetError` answers from the guest with no request. The first B1 increment
tracks the end of that exact command prefix for `glClearColor`,
`glBlendColor`, `glClearDepthf`, `glClearStencil`, `glColorMask`,
`glDepthMask`, `glStencilMask`, `glPolygonOffset`, `glDepthRangef` and
`glSampleCoverage`. These scalar setters cannot raise GLES API errors;
their original records still reach the host for independent validation and
execution. An unknown command leaves the proven prefix behind and forces
the next error drain. Automatic buffer submission also invalidates the
request epoch, even when the command cursor wraps to the same address.
Draws and object-dependent commands do not extend this exact prefix.
Ordinary requests, including a state query, make-current, swap, fence
operation or another thread's work, void that knowledge, and the next
`glGetError` drains again. This relies on the host recording a flag only into the context
whose request produced it, as described above. Reset reporting is
consulted before any local answer and is still learned from the next
request's `ENODEV`. A malformed or failed drain reply is reported as one
`GL_INVALID_OPERATION` and never establishes local knowledge. Each context
reserves one fixed receipt before native execution. The new 12-byte request
adds a wrapping transaction identity; the 52-byte reply seals its status and
identity before copying out the original count/retained/error-list payload.
The old empty/4-byte pop and 8-byte drain forms keep their contracts.

On a lost or malformed reply, C retains that transaction and its client-mask
custody. The next `glGetError` first uses read-only `QOP_ERROR_DRAIN_RECEIPT`
to recover the exact completed transfer or prove nonentry. It never retries
an entered drain. Recovery neither selects a native context, captures/drains
errors, interrupts an upload nor synchronizes buffers; ordinary current-thread
and context ownership still apply. After recovery a fresh drain observes new
queued work before local knowledge can resume. The original failed call has
already returned `INVALID_OPERATION`, so recovery consumes that earlier
coalesced flag once while preserving other flags and a later repetition.
Only the successor transaction may enter. Serial context ownership and one
outstanding call make unsigned 32-bit wrap unambiguous; no exhaustion boundary
is added. Unexpected drain bookkeeping faults retain indeterminate custody
and report a fatal attributed host fault. Acknowledged backend retirement clears its numeric receipt. Normal successful checks retain one device request;
additional read-only recovery occurs only on failure.

The scalar validator also covers viewport/scissor dimensions, capabilities,
depth/face/line arguments, blend factors/equations, stencil arguments,
attribute enable/disable, active texture and pixel-store alignment. Their
original records, including rejected arguments, still reach the independent
host validator. Locally predicted flags live beside held flags in the guest;
`OP_ERROR_OBSERVED` records their pending mask and the one flag already
returned by `glGetError`. The host consumes that flag at this exact stream
position, preserving unrelated flags and allowing a later command to record
the same value again. It performs no native GL operation. The fatal audit
compares the pending mask before consumption and rejects a divergence with
process, context, batch and operation identity. Client-only guards remain a
separate error source and cannot mask an incorrect command prediction.
Reserving an observation can submit a full buffer; the guest rechecks the
epoch before consuming any flag and uses the ordinary drain if it changed.
A fully checked synchronous mutation receipt can retain an existing exact
proof. The guest snapshots its current encoder, command-buffer base and
request count before the query. It restores knowledge only for an accepted
mutation in the same context, with exactly one device request, an emptied
command buffer, no reset and no pending client-only trailer. Ordinary query
success, an unknown prefix, extra I/O and rejected or malformed receipts
provide no such proof. Binds still execute synchronously. An unreturned
predicted flag may remain on the host after acceptance; even with an empty
buffer, a local `glGetError` must queue its ordered observation before
consuming that flag. Later I/O revokes the proof through the normal epoch
check.

Validated array-buffer storage definitions can also extend an existing exact
error proof. Their binding must have a separate acceptance proof: a lost
mutation reply can change the host binding without publishing its C mirror,
and draining error flags cannot recover that binding. Failed transport,
failed submission and indeterminate mutation replies revoke binding
knowledge. Until an acknowledged array bind restores it, `glBufferData`
checks actual binding presence through the existing buffer-parameter query
and leaves error observation on the ordinary drain path. It does not infer
an object identity from that query. Healthy acknowledged bindings need no
extra query. Element-buffer definitions retain the ordinary path because
queued vertex-array selection is not yet mirrored exactly.

Large `glBufferData` calls define storage and fill it with the existing
bounded subdata records. The driver preserves its exact error proof
across that fill only for a known array binding and an uninterrupted
prefix: each chunk is in range of the immediately preceding definition.
The normal request epoch and cursor checks revoke that proof if reserve
submits mid-call or foreign device I/O intervenes. Standalone
`glBufferSubData`, unknown bindings and element-buffer definitions
retain their normal error observation. No storage-size cache or extra
per-draw/per-frame owner scan is introduced.

The large path emits its definition directly and stops if reservation
fails. A recursive void definition used to return after a refused
prefix, allowing the outer call to fill unrelated old storage. After a
lost accepted bind reply, the normal checked binding-presence query
remains sufficient for the complete large definition and fill; a stale C
name cannot reject a buffer that the host actually bound. Such unknown
bindings still do not establish local error knowledge. Native controls
verify complete bytes, held errors, standalone fallback, rollover
revocation, refused-prefix stop and actual binding recovery.

Admitted program journals also support exact scalar, vector and matrix
uniform error prediction. Each cold journal owns32 numeric signature cells keyed by
its current generation token and dense uniform location. Token zero
identifies the executable installed at admission; successful same-name
selections still update the token, rejected selections keep their
predecessor, and closure clears the cache. Public names cannot prove a
signature because a peer relink leaves this context's older executable
installed.

Small inline client-array draws can also retain the error proof when all
enabled attributes have known client definitions and packed source spans,
the default VAO/framebuffer have never been displaced and EGL has a live draw
surface. A cold bounded scan of the owned executable's uniform signatures
proves that every active sampler has the same guest type (or that there are
none); numeric per-token cells, with a last-cell hint, retain that immutable
fact until journal closure. It does not infer a signature from a mutable public
program name. Original draw records still
reach the independent host validator and error audit. Mixed client/VBO rows,
mixed sampler types, unresolved metadata and framebuffer/VAO uncertainty retain
the existing error observation. Buffer-backed draw/storage authority remains
separate required B1 work; this selected proof does not complete the stage.
No additional scan runs when the draw has no inline client arrays.

Vertex-pointer setters reserve their complete command record before changing
C layout or buffer-reference ownership. A refused rollover prefix leaves the
old size, type, normalization and pointer observable through getters; it
cannot publish a new client layout whose command was never recorded.

Optional journal action8 reads the owned immutable pin's uniform type,
remaining array elements and already-known native-location state. It
requires own-current-thread/context/journal authority, cannot run
through the lifecycle barrier, leaves sealed mutation receipts intact
and neither selects the queried program nor drains errors, interrupts
uploads, resolves deferred long names or synchronizes buffers. A cold C
miss publishes metadata and submits only the caller's prefix. Small
scalar, vector and matrix updates retain the exact error proof for type,
boolean conversion, count and native-location presence checks while their
original records reach the independent host oracle. Sampler integer setters
check only the accepted array prefix, ignoring excessive tails. They use an
already learned immutable texture-unit limit, or accept only units0–7 under
the ES2 guaranteed minimum; other values keep host observation until the
existing explicit active-texture path learns the actual limit. Ordinary
setters add no limit query.

Optional action9 uses the same request and reply lengths to add the guest type
in reply word9. Action8 retains its exact layout, including zero in word9.
The guest type comes from the owned executable's existing translation metadata:
ordinary and external2D samplers have the same native setter type but different
guest types, while translated cubes have a different native type. Draw proof
requests action9, upgrades an existing numeric signature cell in place and
refuses unknown or mixed guest kinds. Same-kind sampler arrays are permitted;
same-kind samplers cannot conflict solely because they share a texture unit.
Ordinary uniform
setters keep action8 and add no guest-type query. Both queries preserve the
same current-thread/context/journal authority and immutable-generation lifetime.
This cache is not B4's public program interface.

Inactive location-1 updates use known logical executable presence without
reading data. Unresolved positive-count
locations, ordinary/uncertain state and large uniform uploads keep
ordinary observation. Journals now admit ordinary applications at their
first eligible program selection. A failed standalone numeric getter revokes
binding/error observation without discarding the independently owned program
namespace: it cannot create, delete, relink or select a program. In particular,
GLES3 version probes rejected by the GLES2 surface do not permanently disable
local program selection. Compound submissions with uncertain mutating prefixes
and ENODEV resets still revoke program knowledge. The failed getter preserves
its GL error and leaves caller output untouched. This remains partial B1 and
does not finish B4's once-per-link interface cache.

Ordinary vertex-layout updates can reuse an existing host attribute slot
inside an authoritative guest batch. Aligned BYTE/UNSIGNED_BYTE/SHORT/
UNSIGNED_SHORT/FLOAT layouts with stride at most 255 need neither a shadow
map clone nor a native-retirement reservation. First installations, converted
layouts and private exact owners keep the transactional path. The guest
extends its error proof only for a known array binding, a known existing
slot and a context that has never selected a nondefault VAO. Attribute
creation remains ordered before use. Indeterminate submissions or mutations
revoke slot knowledge separately from error flags; acknowledging an array
bind does not restore those slots. Wider encoded offsets remain outside this
proof. Client arrays retain their usual draw-time staging.

Program selection retains its ordinary submission/error path. A successful
link-status observation alone cannot prove future program namespace or
executable ownership. A new sharing context on another pthread can delete or
relink a program while its selection is still queued. Guest validation must
retain logical current and pending-version references before making that
selection local; disabling a cache after sharing begins cannot repair work
already accepted. The normal program-sharing fixture keeps the original
context current, deletes its program through a newly created peer, then
checks errors and rendered pixels in the original context.

This is still partial B1; the remaining draw/object validation, later driver
stages and desktop acceptance measurements are not established by these
scalar checks.
Host object groups own shareable name maps, shader/program metadata and
imported textures. Normal EGL shared-context creation joins the requested
source group on its renderer. Context state, errors, VAOs and FBO containers
stay local. Group resources survive member retirement until the last owner
ends; pending program deletion and retained link executables consider
every member.
Deleted texture/renderbuffer names now retain their native objects while
another context binding or FBO attachment still refers to them. Deletion
unbinds only the caller and detaches only its bound FBO attachments;
unbound FBOs retain storage. Reusing a name creates a distinct object, while
surviving bindings still query their original name. Packed depth/stencil
attachments retain each point independently. Native retirement follows the
last reference; BO-owned textures retain their separate canonical owner.
Deleted buffer names likewise retain native objects referenced by other
contexts or unbound VAOs. Array bindings stay context-local; element bindings
and attribute definitions belong to each VAO. Caller deletion clears only its
active VAO references, using the legal native null-buffer attribute definition
to clear references without allocating scratch storage or deleting shared
storage. Logical offsets and strides remain intact. Retirement scans every group
member and container. The C encoder mirrors VAO ownership, reserves buffer
names and distinguishes reused-name generations; failed client staging drops
temporary names and suppresses the draw. Logical buffer stores track size,
usage and one authoritative native view; separate stable vertex/index views
synchronize before binding, partial updates and draws. Transfers use bounded
independent 64 KiB readback chunks, preserve native copy bindings and avoid a
full CPU mirror. Queries and retirement resolve each view to the logical
identity, including old references after name reuse. Failed synchronization
keeps the view invalid and suppresses drawing until a successful retry.
Fixed-point and wide-stride attributes use stable packed derived views.
Raw source updates invalidate them; conversion uses bounded independent
source/output chunks and preserves native copy bindings. Logical VAOs retain
GLES formats, strides and offsets while native pointers use packed data.
Disabled/unbound attributes retain views; replacement and container teardown
release unused views. Small positive nonindexed client-array draws on the
default VAO use one owned `OP_DRAW_CLIENT_ARRAYS` record (0x0506). Its
16-byte header and sorted 20-byte attribute descriptors carry only packed
referenced elements, with a total payload at most 65535 bytes and at most
16 attributes. The encoder validates every source layout and overflow before
reservation or source reads. No public buffer names or logical ARRAY bindings
change. The host validates the whole record before effects, copies bounded
independent upload bytes, converts FIXED values and reserves retirement
receipts before acquiring private native buffers. Checked pointer inverses
restore the exact prior null definitions and ARRAY selector. Failed inverses
fence subsequent work and retain backing until repair; cleanup retries never
replay a submitted draw. Mixed public VBO attributes retain their normal
storage preparation. Indexed, larger, zero-count and named-VAO draws retain
the existing path. Normal guest/desktop acceptance of this new record is
pending; isolated C and native-browser evidence is in the compatibility ledger.
Client staging likewise packs only referenced elements,
avoiding unreadable prefixes, stride gaps and sparse-index holes, with bounded
scratch/masks and signed size checks. Indexed draws widen byte/short values into private native index buffers,
using bounded chunks and one draw to preserve complete primitive topology.
This keeps GLES2 maximum indices from becoming WebGL restart markers.
Native element/copy bindings are restored and private handles deleted on
all exits. Core draw enums are checked before client reads. Bound index
buffers can also drive client attributes: a checked synchronous query reads
the authoritative index storage and returns its maximum and an 8192-byte
presence bitset. The encoder stages only referenced client vertices. New
operation-table v3 queries use a status/payload/completion envelope; GL
failures remain owned by the host error flags, and malformed/incomplete
replies preserve caller outputs. Existing operation layouts remain valid;
the global ABI stays 55. Buffer queries read logical size/usage rather than
stale native views. Vertex queries preserve original client pointers,
formats and strides despite private draw staging. Object and enable
predicates use the appropriate logical namespace and context state.
Operation-table v4 adds core attribute/source/attached-shader and image
parameter queries plus program validation. Original source bytes belong to
the shared shader object; attachment queries retain old names through
namespace reuse. String/list replies use bounded chunks, with private C
accumulation before caller outputs change. EGLImage attachment queries
translate matching native storage back to its public sibling type/name.
Each GLES context also owns separate unnamed 2D and cube textures. Private
native stand-ins materialize on storage/parameter use and bind to every
unit whose logical name is zero, including unselected units. Muxer replay,
named-object deletion and explicit zero binding restore those stand-ins;
queries still return name zero. They do not enter shared name maps and
retire with their individual context. Failed allocation/binding rolls back
partial installation and suppresses the dependent texture operation.
Operation-table v5 removes the single-record shader source upload limit.
Large source calls concatenate into bounded acknowledged chunks and commit
only a complete upload. Pending bytes belong to one context; replacement,
abort, shader deletion and context teardown retire that ownership. Source
bytes belong to the shared shader only after native installation succeeds.
Failed submissions are observable and stop dependent queries/uploads.
All 142 GLES2 core symbols are defined and resolved. Full conformance,
complete query/negative/limit coverage, device-failure propagation, image sibling
sampler identity, kernel display-generation authority and C group routing
remain open.
Shader/program attachment records retain deleted shaders and current
programs until their last logical reference releases. Native program deletion
is deferred while the program is current in its owner, allowing muxer replay
after another owner temporarily uses the shared WebGL context. Rejected
program switches and attachments preserve the prior ownership state and keep
the driver's error observable. Destroying a context unbinds its physically
current program before deleting objects, without unbinding another owner.
The logical current program name is distinct from its installed native
executable. Relinking a current program uses a separate native link target:
failure updates link status/logs while keeping the installed executable;
success installs the replacement, which keeps the previous uniform
numbering when its active uniforms are identical. Shader
attachments and explicit attribute bindings seed replacement targets. Native
shader deletion is deferred while these logical attachments retain it.
Context teardown releases both the latest link target and any older installed
executable.
Foreign BO uploads save the physical context's alignment and unpack skips,
neutralize them for the upload, and restore them even on failure. A failed
new upload does not publish a texture name. Node
hosts without WebGL2 cannot render these sessions; no software simulation
stands in for the native LÖVE renderer.

Operation-table v11 adds checked implicit-bound image target/state queries.
They address the retained logical object rather than resolving its public
number again after peer deletion/reuse. A shared per-object image-association
revision advances on accepted import/orphaning, remains unchanged after
definite replacement failure and is removed at final native collection.
Unsigned revision exhaustion fails before publication. The v10 explicit-name
queries keep their original request/reply layouts. C imports and orphan-state
reads use the implicit-bound queries. Shared retained C records own confirmed
image/source/revision state; bindings and containers retain those records
instead of separate image/query mirrors. Publication accepts newer revisions
and discards stale candidates. Older owned-state replies cannot clear a
newer import or authorize dependent texture rows. Standard C name-based
transactions now serialize lookup through publication across peers. Raw WPK
publication uses the same group scope. Its retained group also reserves one
pending unpublished texture name before native allocation can occur. Rejected
or unknown candidate deletion keeps that slot; subsequent name transactions
and object-existence queries must reconcile it before proceeding. No new raw
allocation or ordinary realization can reuse the name while cleanup is pending.
Deletion is safely repeatable here because the candidate was never published
and group dispatch prevents reuse; general opaque mutations are not retried.
The slot survives submitting-encoder retirement, and final acknowledged native
group teardown owns remaining candidate destruction. General failure
reconciliation and full error validation remain open.
Indeterminate import candidates already belong to the group: submitting
encoder retirement cannot release backing a peer might retain. Final group
retirement releases these candidates outside the metadata mutex.

Operation-table v12 adds checked image attachment/deletion and allocation.
C container and namespace references publish only after accepted native
mutation. Uncertain attachments pin the candidate object in the shared
group's quarantine, preserving the old C attachment until reconciliation or
retirement. Confirmed backing follows the retained object itself. Texture
allocation is acknowledged before C emits pixel rows, so a failed allocation
cannot overwrite existing storage through later rows.
Queued/checked paths share host ownership transactions and storage dispatch.
Metadata allocation precedes native effects; definite deletion failure restores
attempted active attachments and bindings. FBO deletion preserves separate
read/draw defaults. General transport and context-loss recovery remain incomplete.

Operation-table v13 adds an exact checked framebuffer-bind query. C updates
its attachment-container selection only after native acceptance. Host queued
and checked binds share candidate realization, namespace staging and rollback,
including independent EGL read/draw defaults. Indeterminate completion still
needs general native/client reconciliation before full sharing is supported.

Operation-table v14 adds a checked buffer-bind query (target/name, eight-byte
input, 12-byte acceptance reply). C changes its ARRAY/ELEMENT object record,
name and serial only after acceptance, preserving pointer interpretation on
definite rejection. Queued and checked host binds share native realization,
view synchronization and rollback. Namespace/store/view metadata is reserved
before binding; failed candidates and their metadata are removed and prior
native selection restored. Standard name transactions use group dispatch
serialization. Indeterminate completion still requires general reconciliation.

Operation-table v15 adds checked single-name buffer deletion (four-byte
input, 12-byte acceptance reply). C pins the selected record through native
acceptance before releasing namespace, active ARRAY/ELEMENT and active-VAO
attribute references. Host queued/batched and checked deletion share staged
namespace/retired/attribute metadata. Native clearing uses a temporary buffer,
then checks individual attribute, ARRAY and ELEMENT changes. A definite
failure restores attempted steps in reverse, including original converted
vertex views and the separate native index view. Metadata publishes after
all native changes accept; final storage collection follows logical retirement.
Inactive containers, other contexts and saved client-array identities keep
retired storage. Failed native restoration now retains typed inverse calls for
buffer deletion, image deletion and framebuffer selection/deletion. The repair
record is reserved before mutation and belongs to the physical native context,
so neither the same logical context nor another group can run over dirty state.
Recovery replays all attempted inverses, including the rejected step. Selector
failure suppresses dependent calls; independent restorations are still attempted.
Only native handles, scalars, error flags and context-local shadow lifetime enter
the journal. Callbacks and guest bindings are excluded. Queries preserve output
when restoration remains blocked, command batches stop before dependent records,
and muxer switching repairs before its cached-owner shortcut. Surface/current/
GPU allocation and raw BO revocation also respect pending repairs. Image
import/orphan/retarget utility work and buffer binding/copy-view synchronization
use the same journal. Nested plans restore copy selectors before the outer
binding can complete. Image retargeting stages each affected peer container and
the selected native bindings, restoring utility selectors on success or failure.
Its shared inverse survives submitter retirement; retiring a native container
prunes that target instead of reviving it. Context-local plans retire with their
owner. Neither path destroys shared peer objects.

Once a change is known to be rejected, its pending native inverse is exact
host recovery even if it shares the active guest batch's error owner.
Prediction cannot establish that restoration completed. A live renderer
refusing that recovery remains fatal; real renderer loss drops obsolete
native state. This scope runs on pending recovery, while ordinary successful
guest acceptance keeps its batch prediction and native sampling policy.

Native candidate and retired-view ownership is reserved before allocation or
publication. Cleanup receipts retain handles across failed deletion, clear each
accepted delete independently and retry the remainder without repeating accepted
calls. Image destruction retains its receipt until collection completes. Pending
cleanup gates native work and delays canonical GPU BO retirement. Native cleanup
keeps the retired error owner; a reused session receives a fresh error array.
These native inverse and cleanup records retain no full guest binding or
address space. Vertex pointer installation stages its attribute map, converted
view maps and view field before native effects. Both normal and converted formats
retain the prior native pointer and ARRAY selection through rejection. Restoring
an initially unbound attribute allocates an owned private buffer only if inverse
repair needs one, then retires it after restoration. Native GLES2 format/size/
index/stride preflight uses the actual attribute limit.

Private client-array END records retain a native completion ticket. Native repair
sets the ticket; query, decoder and muxer admission publish the saved ARRAY
identity and release the capture pin before using or replaying state. Reservation
failure preserves the end request, and failed decoded batches request restoration
for an active capture. Neither path requires another private END record. Local
retirement cancels the ticket without publishing into a reused context. Tickets
contain only native identity/scalar completion, with no guest-binding callback.

Promoted-index and deletion temporaries use reserved ownership and retained
selectors. Recovery never repeats the already accepted draw. Converted cache
retirement and final buffer collection share cleanup dependencies, preventing
duplicate accepted deletes. Reusing a layout after completed retirement creates
a new native view rather than reviving the old handle.

Raw CPU uploads and GPU carrier initialization also reserve native ownership
before creating their texture. Namespace or native failure leaves cleanup owned
until deletion accepts. CPU uploads journal selection of unit zero before
querying its binding, then reserve a nested texture/unpack finalizer before
upload effects. GPU initialization retains its actual active-unit binding.
Failed utility restoration fences queries and subsequent uploads; repair and
candidate cleanup survive retirement of the submitting context. Pixel-store
inverses contain only scalar state, with no upload bytes or guest address space.
Accepted uploads are not replayed by native repair. CPU image coherence, other
resources and the full staging/error audit remain open. Indeterminate transport,
context loss/recreation and general failed resource deletion remain open.

Raw BO revocation stages retired-name and peer-container metadata before native
detachment. It captures actual unit bindings in a separate retained utility
transaction, completing active-unit restoration before attachment/binding
mutations. A shared mutation plan snapshots native image attachment identities,
sampling views and separate draw/read selectors. Failed detach or utility
finalization retains every attempted inverse and fences dependent work before
logical retirement commits. Repair survives submitting-context and final-member
retirement; native container retirement prunes dead targets. BO canonical
storage remains owned until shared repairs and native view cleanup complete.
These records contain native handles/scalars rather than callbacks, logical
bindings or guest memory.

Public `eglCreateContext` sharing validates a live source handle in the active
display generation, joins its retained C object owner, and sends the source
backend identity through the existing ABI-58 creation request. Native failure
unwinds the unpublished encoder/session without disturbing the source. Source
retirement does not retire objects retained by peers. Standard name-based C
operations hold a separate group dispatch mutex across lookup, checked native
mutation and client publication. Scoped cleanup releases it on every return;
cancellation is disabled during the transaction and the caller's state restored
after unlocking. Metadata reservation remains independent, allowing final image
cleanup to reenter the allocator without holding its mutex. This establishes
ordinary shared creation and tested name ordering, not complete sharing
conformance: indeterminate transport, multiple native restoration failures and
worker/process crash recovery still need their full audit and normal guest
lifecycle validation.

Raw WPK BO texture publication holds the C group dispatch scope across the
checked command flush, native candidate allocation and C namespace adoption.
Native allocation skips realized names; C rejects candidates that collide with
reserved or ordinary names, deletes only the unpublished candidate through the
existing checked image-delete query and retries. A rejected flush cannot publish
a raw name. The private cross-archive guard changes no device/wire layout.

GPU raw imports own distinct logical texture views of private canonical BO
pixels. Parameters and respecification belong to the logical object. Explicit
refresh can reimport canonical pixels into the same live object; delete and
reimport creates a new identity, preserving peers' retained deleted views.
CPU raw imports still upload snapshots; full CPU canonical coherence is open.

BO ownership tracks every raw view by object identity, including deleted names
retained by peer bindings or containers. BO retirement clears those references
without deleting an unrelated replacement using the same public number. Native
detachment and utility state restoration precede logical publication. Definite
failure keeps a cleanup journal and canonical GPU storage for retry, including
after the last member retires. Journal owners hold only shared object metadata,
native context and error state, never guest memory authority. Dependent submit,
query, present and raw-bind operations retry pending retirement and reject an
affected group while its raw views remain. Invalid query destinations and
malformed command spans are rejected before cleanup is attempted. Native view
and canonical deletion failures remain reachable for retry. This does not
establish general recovery after repeated rollback failure or context loss.

The user-space libraries are sysroot libraries, not kernel build outputs:
`scripts/build-musl.sh` installs the headers, resolves the `libdrm` package
into `sysroot/lib/libdrm.a`, and builds `libgbm.a`, `libEGL.a`, and
`libGLESv2.a` from `libc/glue/`, plus matching pkg-config files. `libdrm` is
upstream 2.4.120, KMS subset only — the kernel implements enough of the
`DRM_IOCTL_MODE_*` surface for unmodified upstream sources to drive it.
Packages that depend on these APIs link through `wasm32posix-pkg-config` and
declare their resulting program artifacts as packages. The `modeset` demo is
one such package: its VFS image installs `/usr/bin/modeset`, and
`/etc/kandelo/demo.json` selects the KMS surface and the `init.shellCommand`
that starts it. The browser loader stays generic; it does not special-case
`modeset.wasm`.

## Performance Architecture

### The dedicated worker thread is the optimization

The single most impactful performance decision is running the kernel in a dedicated worker thread (`NodeKernelHost` on Node.js, `BrowserKernel` on browsers). Benchmarked gains from the worker thread architecture vs. running the kernel on the main thread:

| Metric | Main thread | Worker thread | Change |
|--------|------------|---------------|--------|
| pipe_mbps | 10.9 | 24.1 | **+121%** |
| clone_ms | 94.1 | 36.7 | **-61%** |
| fork_ms | 243.8 | 176.9 | **-27%** |
| exec_ms | 186.9 | 171.5 | -8% |
| hello_start_ms | 88.2 | 139.6 | +58% (kernel thread startup cost) |
| file_read_mbps | 236.0 | 188.4 | -20% |

The `hello_start` regression is a fixed one-time cost: spinning up the kernel worker thread (~50ms). For any workload that runs more than a trivial number of syscalls, the dedicated thread wins.

### Do not micro-optimize the syscall hot path

The following "optimizations" in `kernel-worker.ts` were benchmarked and **all made performance worse**:

1. **Syscall argument count tables** (`SYSCALL_ARG_COUNTS`): Reading fewer BigInt args per syscall based on a lookup table. Saved ~nanoseconds per syscall but added branch overhead and a critical correctness risk — if the table uses wrong syscall numbers, args are silently zeroed, breaking networking and other subsystems.

2. **I/O syscall classification** (`IO_SYSCALLS`): Skipping `drainAndProcessWakeupEvents()` for non-I/O syscalls. The drain is cheap when there are no events, and skipping it risks missing wakeups in edge cases.

3. **Cached TypedArray views**: Caching `DataView` and `Int32Array` on channel structs to avoid re-creation. V8 already optimizes `new DataView()` to near-zero cost; the cache adds memory overhead and invalidation complexity for no measurable gain.

4. **Conditional debug ring logging**: Skipping syscall ring buffer entries for 0-arg syscalls. The ring buffer is a fixed-size array push — negligible cost, but valuable for crash diagnostics.

The crash history contains up to 30 syscalls on the live process
registration. An exec replacement inherits the history. The browser reports
Worker failure context while the registration is still live, and detaching
the last registration releases the history.

**Why they fail**: The Wasm kernel execution (calling `kernel_handle_channel` which dispatches into Rust-compiled syscall logic) dominates each syscall's wall time. The TypeScript overhead around it — reading 6 args, creating views, draining events, logging — is noise. Micro-optimizing noise adds complexity and risk for no throughput gain.

**What to optimize instead**: If syscall throughput needs improvement, focus on the kernel Wasm code (`crates/kernel/`), the channel protocol, or the worker thread scheduling. The TypeScript host path is not the bottleneck.

## Build System

### Repository Setup

`./run.sh setup` is the single entry point for a working repo, not just
a kernel build. It delegates to xtask's bootstrap step plan
(`tools/xtask/src/local_build.rs::bootstrap_step_plan`), which runs, in
order:

1. `fork-instrument-tool` — builds the Wasm fork continuation instrumentation tool
2. `sysroot` — provisions the wasm32 musl sysroot: builds it from source the first time, or just re-syncs overlay headers if it already exists
3. `sysroot64` — provisions the wasm64 musl sysroot the same way
4. `sdk` — verifies the `wasm32posix-cc` toolchain wrappers resolve against `sysroot`
5. `engine` — builds every package in the local-build graph, including the kernel: `cargo build` with `-Z build-std=core,alloc` targeting `wasm32-unknown-unknown`, then copies `kandelo-kernel.wasm` to `host/wasm/`
6. `rootfs` — builds the canonical rootfs image via `scripts/build-rootfs.sh`, which invokes the `mkrootfs` CLI (`tools/mkrootfs/`) against the top-level `MANIFEST` + `images/rootfs/` source tree, stamps the current `ABI_VERSION` into image metadata, and writes `host/wasm/rootfs.kandelo-disk`
7. `host-dist` — builds the TypeScript host via `npm run build` (tsup → ESM + CJS)

```bash
./run.sh setup
```

(`bash build.sh` still works as a deprecated delegator to the same command.)

Building the example/test C programs under `programs/*.c` is a separate
step that `./run.sh setup` does not run: use `./run.sh build programs`
(`scripts/build-programs.sh`) when you need them, e.g. for the wasm64
Vitest cases or benchmark suites.

`host/wasm/` is gitignored — `rootfs.kandelo-disk`, `kernel.wasm`, and the rest are built artifacts. `tools/mkrootfs/` is the source of the image-builder CLI; the canonical owners/modes/sticky-bits live in `MANIFEST`, the file content under `images/rootfs/`.

Manifest node paths and archive mount points use canonical absolute POSIX
paths. ZIP archives ingested by `mkrootfs` require byte-exact UTF-8 canonical
relative member paths; unsafe aliases or type-conflicting path graphs fail
before VFS mutation. Unix ZIP symlinks retain their validated target payload
and archive-declared ownership, including relative targets with parent
components.

### User Program Compilation

The SDK (`sdk/`) provides `wasm32posix-cc` which wraps clang with:
- `--target=wasm32-unknown-unknown`
- `-matomics -mbulk-memory -mexception-handling` (Wasm features)
- `-fwasm-exceptions` for compiles with C++ input (C++ exceptions on by default)
- `--sysroot=<path to musl sysroot>`
- Links: `channel_syscall.c` + `compiler_rt.c` + `crt1.o` + `libc.a`
- Linker flags: `--import-memory --shared-memory --max-memory=1073741824`

For programs that use `fork()` or fork-like helpers, the in-tree
`wasm-fork-instrument` tool (see
[fork-instrumentation.md](fork-instrumentation.md)) runs after linking and
after any `wasm-opt` pass, and then runs `wasm-opt -Os` over its own output,
skipping Binaryen's `constraint-analysis` pass (see
[Revisit Binaryen's constraint-analysis pass](future-improvements.md#revisit-binaryens-constraint-analysis-pass)).
Build scripts call
`scripts/run-wasm-fork-instrument.sh`, which builds the tool on demand if the
prebuilt `tools/bin/wasm-fork-instrument` is absent. The tool auto-discovers
fork-path functions via call-graph analysis from the `kernel.kernel_fork`
import; no onlylist is needed. Legacy Asyncify artifacts are not supported.

### Package system

Every artifact under `packages/registry/<name>/` is a **package**. Each ships two TOML files:

- **`package.toml`** — the **recipe**: name, version, upstream source pin, license, dependencies, `[build].script_path`. Identity-and-constraints. Project-agnostic; same content across any project that depends on this package.
- **`build.toml`** — the **project view**: `script_path` (this project's actual build), `repo_url` + `commit` (where the recipe lives in this project), `revision` (a cache-key input), declared build `inputs`, and any `[[git_inputs]]`. Differs per project.

Package resolution is **local-first**: every package is source-built through the SDK/libc/resolver and cached locally by content hash. There is no remote prebuilt-binary channel. See `docs/package-management.md` for the reference manual.

**Resolver flow** (`xtask build-deps resolve`, called from build scripts):

1. Read `packages/registry/<name>/package.toml` for the recipe and `packages/registry/<name>/build.toml` for the project view (`revision`, build inputs).
2. Return a hand-patched override under `local-libs/<name>/build/` (libraries) or `local-binaries/programs/<arch>/...` (programs) if present.
3. Otherwise return the canonical content-addressed cache entry `<cache_root>/libs/<name>-<ver>-rev<N>-<arch>-abi<ABI>-<cache-key-sha>/` if it exists.
4. On a cache miss, **build from source**: fetch the upstream source archive from `[source].url`, verify it against `[source].sha256`, run `build-<name>.sh` via the SDK, validate the declared outputs, and atomically install the result into the canonical cache.

The cache key is computed over the recipe identity, `revision`, source pin, target arch, `ABI_VERSION`, declared outputs, declared build inputs, `[[git_inputs]]`, the global toolchain/sysroot fingerprint, and the transitive dependency cache keys. Any change to those inputs invalidates the entry and triggers a source rebuild of that package and its dependents.

The `[binary]` block that once declared a remote publish/fetch location was removed with the remote binary channel; `validate_source` rejects it in `package.toml` or `build.toml`.

For schema, cache-key hashing, resolver ordering, and the build-script contract see [docs/package-management.md](package-management.md).

## Test Suites

Validation always runs through `scripts/dev-shell.sh`. Kernel, host, ABI,
libc, Open POSIX, Sortix, fork-instrument, and real-browser suites prove
different contracts; there is no fixed short list whose success establishes
every change. Use the CI-shaped commands and change-to-suite matrix in
[`docs/agent-guidance/validation.md`](agent-guidance/validation.md), including
generated-file/snapshot checks for ABI-adjacent work and real Chromium
evidence for shared browser runtime changes. Report exact commands, counts,
unexpected failures, skipped suites, and environmental blocks rather than
using a narrow passing suite as a broad readiness claim.

### Filesystem notification readiness

The host checks `kernel_fs_changes_pending` after each operation with active
watches, in the same entry. It schedules a separate drain only when records
are pending. Actual record copies and observer callbacks retain their
existing ownership and worker-turn boundaries on Node and browser.

An operation helper receives the live entry explicitly for this scalar
read. The entry-construction function creates the context and orders its
effects; it does not call kernel exports. Gateways forward only the
original operation and the gate callback's exact scope and effect
registrar. Notification callbacks and their captured state are created
only on the active-watch path.


### Native desktop measurement endpoint

`benchmarks/desktop-latency/` contains an external macOS owned-window
observer, separate from Kandelo's production rendering path. Its native
legacy pixel matcher compares sparse calibrated foreground samples at bounded
candidate positions. A separate opt-in complete-response matcher checks every
pixel in the old and new response rectangles in one frame, including a fresh
response-bound challenge, background and old-position erasure. Its synthetic
expected pixels are specified independently of captured candidate images.
Ambiguous and missing matches are observations, not successful responses.
Calibration may request window rasters; timed matching emits scalar identities
and scores. The Node/browser graphics contract is unchanged by this diagnostic.

The current recorder observes a selected-display crop with no window
exclusions. Each callback checks the exact owned window, foreground/visibility,
geometry and intersecting overlays; losing authority stops observation loudly.
An independent-window stream can retain content hidden by another window, so
older independent-window samples do not establish unoccluded display timing.
The new crop and authority models still need actual visible calibration.

For a qualified selected-display stream, ScreenCaptureKit metadata is an upper endpoint for the first visible
response if capture coalesces frames. The preceding captured non-response
provides the lower endpoint, with asymmetric clock uncertainty on both.
Clock-only bounds around the first captured response are insufficient.
Coordinates, actual guest cursor/content correlation and instrumentation
overhead must be validated before this observer establishes desktop latency.
Headless DOM/worker pixel controls establish classification only.

Original/coalesced browser timestamps and host offered-stimulus timestamps
remain separate clock domains in the opt-in evidence ledger. Epoch changes
retain history; capacity/read failures invalidate completeness instead of
dropping slow tails. Known offers and the original outcome are persisted before
an explicitly bounded source-observation RPC. A late reply cannot replace a
recorded timeout. The injected-delay control requires an informative lower
visibility bound; a broad upper bound alone cannot qualify the observer.
Sparse capture may therefore be uncertain without being incorrect.
`completePresentationCoverage` remains false: capture gaps do not identify
guest missed frames. These helpers have no production rendering imports.


The moving-pixel controller fits CSS viewport coordinates from temporary
markers rather than assuming browser toolbar offsets. It learns templates
from foreground/background captures separately for each pose, then validates
each identity in fresh frames. The shared matcher bounds the sum of all
candidate-template comparisons. This accounts for position-dependent edge
coverage at fractional capture scales without widening match tolerances. Capture output is explicitly sRGB so marker bytes
have a declared color space. Browser PNG and native compositor edge coverage
are not treated as interchangeable. A shared headless replay exercises the
controller with synthetic geometry/timestamps; it cannot establish native
desktop latency. The native path remains driven by WindowServer samples,
with no worker-acknowledgement substitute for a visible response.


The cursor template rectangle is bounded at128×128 raster pixels, with at
most256 sparse points. This accommodates calibrated CSS patches at display
scale, including a near-unit fit that rounds63 CSS pixels to65 raster
pixels. Native calibration uses its retained WindowServer rasters directly;
extra DevTools screenshots belong only to the headless path. R214 correlates
actual Foot and ScummVM cursor changes on a frozen partial-B1 Chromium
desktop, including concurrent ScummVM load and no-op controls. These eight
samples per cohort establish the method, not the final workload matrix,
tail distributions or total instrumentation overhead. See the
[native cursor measurement record](measurements/2026-11-04-native-desktop-cursor-method.md).


The opt-in desktop cursor method uses the same controller for real Foot and
ScummVM cursors through ordinary browser input, with original event timestamps
and separate KMS cursor pixels. ScummVM template qualification requires its
red software cursor; the browser OS cursor must be hidden. Headless replay
proves captured-pixel correlation with synthetic clocks only. Its screenshot
acquisition budgets and durations are separate from the native observer's
deadline and display timestamps. Native capture additionally requires the
owned window to fit fully on one display. Positive physical validation, total
instrumentation overhead and the full desktop workload matrix remain open.


The R757 selected-display attempt is refused before input on all six
three-engine DOM/worker cohorts despite an unlocked preflight: the current
rectangle authority check sees an intersecting window. No visible timing
is accepted from that run. Whole-window overlay metadata is not pixel-opacity
proof, and sparse foreground matches cannot prove full response appearance
or erasure. A complete response-region/fresh-trial successor remains private
and unqualified. It must observe actual unfiltered display pixels, retain
unknowns and refused inputs, and distinguish visible content from native
layer attribution. No diagnostic marker may substitute for a real
application response. These method requirements change neither production
rendering nor the desktop ship bar.


Surfaceless EGL contexts retain normal GL error semantics: their absent
default framebuffer rejects clear, read and copy operations with
`GL_INVALID_FRAMEBUFFER_OPERATION` before native work. This guest API error
does not reset the context or its sharing peers. A later real drawable can
render normally. Real window-system default targets are complete by
construction; guest framebuffer attachment caches apply to user targets.


The guest driver has a narrow exact-error proof for logical-zero framebuffer
binds and clears on a real EGL drawable before any user framebuffer has been
selected. Indeterminate submissions revoke the clear proof permanently for
that context. Host execution still validates the original commands. Default
targets are preallocated: authoritative zero binds need no rollback metadata,
and GPU allocation reserves the color-storage write counter before publishing
its target. Private exact and user framebuffer operations keep transactional
allocation/error behavior; surfaceless clears retain ordinary host validation.


Program captures retain an exact native executable independently of its public
program name. Internal share-group captures remain private. Optional GL17
`QOP_PROGRAM_CAPTURE` (0x3a) exposes context-owned captures with ordinary query
replay, buffer dependencies and current-thread authority. Acquire is `[1,name]`,
checked selection is `[2,name,handle]`, and release is `[3,handle]`. The16-byte
reply is `[status,linked_or_accepted,handle_or_zero,QUERY_REPLY_MAGIC]`.
Successful acquisition of an unlinked program returns `[0,0,0,magic]` without
replacing an older current executable. Selection requires this context's exact
capture of the latest named executable; a stale, deleted or peer-owned capture
cannot select a different generation. Release may end a shared peer's context
cache owner, but cannot release a private internal group capture.

Acquisition reserves result storage and execution/cache ownership before
publication. Ordinary resource failure supplies no handle; refused private
native retirement is a fatal host fault, preserving custody for containment.
The registry closes each context's acquired cache before retiring its execution
and closes internal group caches before the last public context retires.
Accepted work retains independent clones. Retained private execution keeps its
installed native program but ceases to own a public program-name reference at
context destruction. Delete-pending names therefore disappear while accepted
work can still render using the retained native executable.

The C API does not yet consume these capture receipts. Its typed shared names,
current references and shader attachments remain on checked mutation receipts.
Complete C executable generations, pending-batch custody and ordered logical
current publication before enabling local program-selection error proofs.
These are intermediate B1 mechanisms, not application performance acceptance.


The optional GL17 `QOP_CREATE_SHADER_PROGRAM` receipt creates a reserved
shader/program name only on its owning current context. Its12-byte request
is `[object_kind, shader_type_or_zero, reserved_name]`, where4 denotes a
shader and5 a program; the12-byte reply is `[status, accepted_name_or_zero,
QUERY_REPLY_MAGIC]`. Status0 acknowledges the echoed name, while status1
has a zero payload and preserves the operation's API error in the original
binding. Malformed lengths, object kinds or a nonzero program type fail with
EINVAL before renderer execution and leave output untouched. Shader enums
remain API validation, including their priority over a colliding name.

This allocation path reserves both reply bytes and the reply view before
native ownership, then uses exact private allocation checks. Older guest
flags remain with the original context; a reply cannot acknowledge a
preexisting colliding object. Failed map publication rolls back the native
handle, and native OOM follows the existing local-reset boundary. The query
retains ordinary replay, CPU-image publication and buffer dependencies;
it does not bypass them or grant pre-MakeCurrent query authority. The C driver
now uses this receipt for glCreateShader/glCreateProgram and returns a name
only after canonical acceptance. It holds the existing dispatch/name scope
across admission, keeps name reservation monotonic, and never retries an
uncertain creation. A malformed or lost reply returns zero and invalidates
binding knowledge; older guest flags remain independently observable. The
legacy creation commands remain available to existing clients. No guest
program-selection cache is enabled: C executable-generation/pending references
and ordered logical-current publication remain necessary.

Immediate GL queries preserve a recognized renderer-reset ENODEV through
both plain and compound GLIO replies, allowing libc to record the already
specified reset scope. Other negative or oversized host results remain EIO.
Failure never publishes output bytes or authorizes a query replay. In
particular, native OOM resets only the guilty logical context while a healthy
shared peer keeps running; this is the existing native-OOM boundary, not a
new boundary for C metadata allocation failure.

The optional query is an additive program-surface snapshot entry. Existing
receipt fields are exact compatibility contracts, and their modification or
removal is rejected. Versions stay program56/host3/GL17/fork21; the changed
program digest requires normally rebuilt coherent programs and images.


The optional GL17 `QOP_PROGRAM_MUTATION` query admits one shared shader/program
operation through the ordinary dispatcher: attach/detach (12 input bytes),
delete shader/program, link or use (8 input bytes). Each input prefixes the
unchanged command payload with its u32 opcode. Kernel and host validate the
entire shape and require the caller's own current context before execution;
ordinary query replay and buffer dependencies remain in force. The12-byte
reply is `[status, accepted_boolean, QUERY_REPLY_MAGIC]`. An accepted command
returns `[0,1,magic]`; a recorded operation error returns `[1,0,magic]`.

The receipt reserves its staging bytes and view before dispatch. Its private
error scope uses the real binding, so current-program changes and peer
finalization publish to the actual context while older flags stay observable.
Even a repeated error already set before admission produces rejection. Reset
retains its existing authority and does not resurrect the old flags. A
completed link can have false LINK_STATUS and still be acknowledged: the
installed old executable remains separate from the latest failed link. An
unaccepted or uncertain reply supplies no new mirror-state proof and never
authorizes replay of a possibly executed mutation.

The ordinary C mutation entrypoints now wait for these receipts; no local
selector is enabled by this query. The remaining driver work is immutable
executable-generation/pending custody and ordered logical-current publication.
The additive program-surface mutation and capture entries change the digest,
with versions56/3/17/21 unchanged; final normal desktop products must be rebuilt
coherently.


The C driver now reserves a typed shader/program record before native creation
and publishes it only after the creation receipt. Attach, detach, use, delete
and link use the checked mutation query under the shared dispatch scope.
Current-context references and program attachment references retain separate C
records through delete-pending state. A context keeps its current-program
reference while unbound or transferred to another thread; retirement drops it
after host context destruction using C-only cleanup, with no query to the
dead session. The metadata mutex is not held across device IO, and cancellation
stays disabled until receipt handling and C publication finish.

Shared dispatch guards support same-thread nesting so a query, submission or
lifecycle barrier can compose with its surrounding object operation. The
recursive dispatch mutex keeps other threads excluded until the outer guard
ends. Only the outer name scope reconciles an unpublished external candidate;
an inner scope must not recursively reconcile that same candidate. Retirement
scopes keep their separate rule of performing no current-context reconciliation.
Each guard restores its incoming cancellation state after releasing its lock,
so pending asynchronous cancellation cannot interrupt outer C publication.
Ending a guard clears it; a later cleanup of that same guard has no effect.
The separate metadata mutex remains free across device IO. This composition
does not itself enable C journal publication or local program selection.

Every reference increment has reserved capacity before native admission.
Rejected or uncertain mutation receipts do not publish a new C reference;
uncertainty revokes group knowledge and never authorizes replay. Link-status
observations are serialized with mutations. The context-owned cold capture
layer below now retains native generations separately from these names;
pending-batch custody and ordered logical-current publication remain required.
Selection stays synchronous. This is intermediate B1 ownership implementation,
not native-feel acceptance.


The checked diagnostic C link/use path does not acquire private executable captures.
Its checked mutation receipt establishes public-name/current-reference state;
the host retains the installed executable independently. An explicitly admitted
journal acquires a native-generation pin only on a cold cache miss, registers
that pin with its journal token, then releases the temporary capture after the
exact receipt. The bounded token cache owns queued selection generations.
Removing the older selected/prepared capture descriptors avoids private device
queries for applications that never enable journals. A successful checked use
establishes a linked program; otherwise cold acquisition observes link status
before local acceptance. A failed link supplies no fresh capture and cannot
replace an older installed executable. Peer contexts acquire their own handles
and never read or flush another encoder. Captures do not keep public names alive.

Capture request, reply and compound-packet storage are embedded in the encoder
before its context is published. Cold capture publication and release therefore
need no later C heap allocation. Successful release clears its descriptor only
after the exact receipt. A rejected, malformed or uncertain capture operation
stops further acquisition in that context; known handles and any host owner
whose receipt was lost remain covered by acknowledged native-context retirement.
Transport failure also atomically revokes shared program-mirror knowledge.
None of this metadata authorizes guest-local program acceptance or a retry of
an uncertain mutation. The ordinary checked selection remains authoritative.

EGL holds its lifetime guard and the share group's dispatch guard across
GLIO_DESTROY_CONTEXT and C program/capture retirement. EBUSY/refusal preserves
all C owners. On acknowledgement the host has already closed its context-owned
capture index; C then drops descriptors and current-name references without
querying the destroyed session. Creation-failure encoders have no host captures.
Other object/image cleanup follows after releasing dispatch serialization.
This is cold program/context work, with no added draw/frame maintenance; its
application performance and the full final memory/conformance gates remain
unmeasured. The next layer must reserve independent pending-work/result custody
and publish ordered logical-current history before enabling local selection.

The prepared host `GlProgramJournal` separates a public logical program name
from the installed native executable. Only the public getter and name retirement
consult the optional logical owner; draw/uniform paths continue using installed
state. Journal activation and capture registration are cold operations. They
reserve bounded intent/result cells, an exact installed-executable root pin
(including an old executable after failed relink), and immutable captured
native generations before publication can begin.

Publication uses a shared group sequence and a per-context execution ticket.
It validates names/generations independently, changes logical name ownership,
and stores its result in the reserved cell. It does not install a native program
or insert an early error into the runtime queue. Execution later selects the
captured executable or records that stored error at its original command
position. Repeated errors separated by observations therefore remain distinct.
Each successor retains its predecessor until the native switch completes, even
if the predecessor has already lost its public name and cache owner.

Publication accepts metadata only within one process/object group. The optional
journal query validates the caller's live current-thread session authority;
peer entries name host-issued group-scoped journal handles, never context
pointers. Namespace cleanup uses the metadata caller's error owner, not the
target peer's. No peer native-selection authority is granted. Busy
cells, stale tickets and out-of-order execution are refused. Native selection
failure is consumed and cannot be replayed. A driver must drain and disable
journal mode before an ordinary synchronous link/use operation.

Public context retirement closes journal caches and logical name ownership
while accepted cells retain independent generation/context custody. Exact
cleanup refusals retain their receivers for containment; neither a partially
published cold index nor a failed public-name finalization loses ownership.
Session reuse clears the retired logical-name override. These mechanisms are
shared by Node and browser and add no journal lookup to draw/uniform handlers.

The optional GL17 query0x3b now exposes cold journal reservation, own-context
capture registration, batched logical publication, cache release/disable and
read-only recovery/status. The kernel freezes and validates the full nested
shape and destination before effects. A48-byte receipt retains transaction,
action, result and group/context progress; it is staged as indeterminate before
entry. A possibly entered mutation is never replayed: READ_LAST retrieves the
retained receipt, while indeterminate status blocks further mutators. Read-only
recovery remains available after reset, without native replay, error draining,
buffer synchronization or interruption of pending uploads. A recovered receipt
does not clear a context reset; existing reset-scope handling still governs
execution. The host import preflights its destination and reserves reply storage
before ordinary upload interruption or foreign retirement work. Its metadata
path preserves staged uniform/compressed transfers as well as older error flags;
the lower-level query exception alone is insufficient. Transactions and
handles are bounded nonzero u32 values; sequence/ticket counters are exact u53
values. Handles never wrap into older authority within their owning scope.

Receipt completion is published only after every progress field is sealed.
Unexpected exceptions before that seal follow the existing fatal host-invariant
path, attributed to process, session, transaction and action before propagation.
A partly published group cannot continue behind an ordinary EIO. Legitimate
context-reset unwinds and kernel-export faults retain their existing handling.
A lost copyout after a completed seal still recovers the retained receipt
without replay. Tests check both direct host queries and kernel imports, plus
actual browser machines refusing subsequent work after the fatal latch.

Publication preflights every row before committing any intent. Native command
0x030c selects only the submitting context's exact journal/slot/ticket. Original
error-observation records consume independently predicted slot results at their
execution positions. Neither peer metadata publication nor a retained pointer
grants new public submission authority. Metadata-only queries do not touch
buffer contents; actual submit prefixes and selectors retain ordinary buffer
ordering. Legacy queries and commands keep their existing contracts.

Lifecycle query0x3c provides only publication and recovery (actions3/6/7) through
a live public object context owned by the calling process. EGL retirement can
run without a current binding, yet pending peer selections must become visible
before retirement finalizes a delete-pending name. Rust checks creator PID,
context liveness, object-session role and mapped native-resource ownership.
An unbound context or one current on another thread grants only this metadata
capability. Ordinary0x3b operations keep their own-current-TID checks; creation,
capture registration, cache release/disable and native command prefixes gain no
authority from0x3c. A retained private execution cannot replace a live public
context. Both query paths share the outer context's transaction receipt ledger.
Publication fails after reset; read-only recovery remains available without
reviving the context. The explicitly admitted C prototype publishes through
this barrier before shared-name queries, caller-prefix submission and EGL
retirement, including retirement without a current GL binding.

A wire receipt owns logical metadata, not an admitted native job. Stage B submits
synchronously, so public context/session retirement discards abandoned wire
cells that can no longer be submitted. Retained host executions keep their
separate accepted-work lifetime. When adding asynchronous submission in C1,
transfer exact slot custody to the accepted job before admission and preserve
it through completion or explicit cancellation. Native program counts are
checked before whole-machine teardown, including pending-context destruction
and process exit, so terminating a worker cannot hide leaked owners.

The checked diagnostic path uses synchronous program selection. An
internal diagnostic admission entry point now enables a C selection prototype.
Each context owns a cold-allocated stream with a32-entry generation-token cache,
256 bounded intent/result slots and persistent request/recovery storage. Cache
keys include the public name and link epoch; private native captures and C
logical-current references retain separate executable and name lifetimes.
Warm selection reserves its command record and immutable shared intent before
local acceptance. Publication never reads or flushes a peer's mutable encoder.
Cold capture acquisition submits only the caller's older prefix. Successful
synchronous prefix acknowledgement permits slot reuse; asynchronous C1 jobs
must acquire explicit slot custody before their admission acknowledgement.

A group-level receiver is reserved before publication enters the device. If
its response is lost, another publisher must reconcile that receiver with
READ_LAST before issuing a new mutation. Read-only recovery validates the exact
transaction/action/count and clears only receipt uncertainty, preserving
execution-loss and capture ownership. A proven unchanged predecessor permits
retry; an unknown entered result cannot authorize replay. Group ownership is
stamped before any fork: inherited dispatch is refused before taking a possibly
orphaned mutex, and sharing such an encoder reports EGL_BAD_CONTEXT. A refused
cold registration releases known capture ownership after an acknowledged
journal disable, rather than dropping its descriptor.

A failed guest error observation now appends an empty transport-observation
record before any later command. It consumes only the coalesced earlier
INVALID_OPERATION that this call already returned. Other flags and later
repetitions remain independent; ordinary exact-mask observations retain their
fatal audit. Reserved tail space and coalescing adjacent failure records make
this path allocation-free without retrying publication or command execution.
Only the failure path scans records; unused encoders gain no failure-state
lookup per command. The optional Program snapshot section changes the contract
digest while keeping versions56/3/17/21, requiring normal matching products.

Connected C-journal controls now inject native OOM during selector execution
while a healthy thread retains an unsubmitted prefix and an older error flag.
They check context-only reset, subsequent peer pixels and selections, public
name retirement, and native program ownership before process exit can reap
forgotten descriptors. This covers those explicit scenarios, rather than the
complete publication-loss and final-context audit.

A native reset can interrupt publication after a logical prefix. The C
receiver now uses read-only snapshots to require one consistent group sequence
and each affected journal's exact published/executed tickets. Only that proven
prefix becomes published locally; a healthy metadata caller publishes the
remaining suffix under fresh transaction authority. The reset caller stays
blocked and its consumed transaction is never retried. Inconsistent snapshots
retain every receiver for a later read-only retry. This failure path allocates
no C storage and adds no normal draw/frame work.

Shader public names also retire independently of their native objects. Public
shader creation reserves one cleanup node before native allocation. When a
program's last logical reference ends, all dependent shader names retire before
any fallible native cleanup. Intrusive group custody retains interrupted
cleanup without allocating after logical publication. Shader finalization and
explicit context retirement drain it; ordinary draws do not inspect it. Its
physical renderer epoch survives a logical context reset, while pre-existing
errors still belong to the current cleanup caller. Refused native cleanup
remains fatal; read-only recovery performs neither cleanup nor error drains.

Focused controls recover interrupted metadata publication, including a lost
caller's pending intent and an inconsistent snapshot retry, on three engines
and both widths. Healthy rendering, vanished public names, no selector replay
and native shader/program ownership before process exit are checked. They do
not establish full native-loss/final-context coverage or desktop performance.
C retirement no longer requires a successful publication through a lost
final publisher before attempting backend retirement. After a
publication failure, read-only reset-scope checks distinguish a lost
physical renderer, individually reset contexts and healthy shared
contexts. A healthy owner can carry metadata through the existing
lifecycle barrier even if it never enabled a journal. The share group's
cold carrier is reserved before the first local selection; it owns only
a transport receiver, no selector slots or native pins. It cannot change
owners while an entered publication still needs reconciliation, and its
authority ends before that context enables its own journal.

When every owner is proven reset, retirement keeps each exact C receiver
until that owner's backend destroy acknowledges success, then releases
only its records. Unknown scope retains ownership with a loud diagnostic
and permits a later proof/retry. It never guesses that healthy shared
objects vanished. Foreign metadata ENODEV marks the actual encoder owner
through a cookie whose lifetime is protected by the dispatch guard.
Sticky loss and pending CONTEXT_LOST occupy one atomic state, so
notification never writes another thread's TLS or consumes an unrelated
current context's errors. Checked flush reports ENODEV for already known
loss, without a new device request. Recovery scans and reset-scope
probes occur only after publication failure; ordinary draws and frames
perform no additional member scan. Native and three-engine regressions
sample zero public contexts, executions, bindings and native
programs/shaders before guest exit after explicit cleanup, including
both shared retirement orders, unavailable-proof retry, native OOM and
healthy unadmitted peers.

Automatic journal admission now runs at the first eligible nonzero
program selection under dispatch serialization. A known program can
enter the existing cold journal without an application-specific call;
unknown records and invalid/known-failed names keep checked host
validation. Uncertain admission stops selection and preserves its exact
custody. Context creation samples the presence of
KANDELO_GL_CHECKED_PROGRAM_SELECTION to retain checked selection for
diagnostics/raw-wire controls. This adds no per-draw/frame scan or new
wire/version. The default path has focused Node and three-engine browser
controls, including sharing, creation, target errors and matrix-
generation semantics. Full B1 conformance, loss/final-context audit
closure, application measurements and a coherent normal preview remain
acceptance work. Warm device counts do not establish application latency
or native desktop feel.


The program journal also owns an optional, cold-prepared buffer-copy bank.
Cold preparation reserves bounded receivers and native deletion custody before
creating buffers, and retains partial failure until exact retirement. Accepted
small definitions copy their bytes separately from mutable ordinary storage;
resolution checks the canonical object, generation, byte range and retained
context/renderer authority. Later shared reallocation or public-name reuse
cannot change an accepted copy. Reusing a cell is synchronous command order,
not asynchronous job eviction; borrowed native handles must not outlive that
command stack. Warm uploads use the existing predicted batch and one final
native sample. Optional journal action10 now prepares it through a sealed mutation receipt;
OP_BUFFER_DATA_SNAPSHOT0x0107 independently validates and copies original
ARRAY definitions. Lost preparation replies recover without native replay.
Restoration metadata is reserved before the original storage mutation, so
CPU reservation refusal cannot leave an accepted definition without its copy.
The ordinary C driver now activates the bank for eligible small-buffer draws
on a known default framebuffer. Cold action11 captures the actual retained
attribute store, including definitions older than journal admission. Its sealed
receipt recovers the same generation after copyout loss. Opcode0x0507 validates
every enabled row against canonical identity, token, layout and byte span before
borrowing native sources and restoring the public VAO. A cold derived binding
shares the original logical reset identity and excludes ordinary robust padding
only for these independently range-proven sources.

The C cache uses object serials and nonwrapping tokens, revokes standalone
updates and unknown raw I/O, and does not evict a row while gathering one draw.
First sharing is ordered with local admission; new local proofs remain revoked
after the last peer leaves. Known own bind0 can restore default-target knowledge
only while its independent rearmable proof survives. Ordinary inactive paths
allocate no bank or duplicate uploads. The duplicate-upload/application cost is
unmeasured. See the compatibility ledger's R432–R444 evidence and limits.

The journal also cold-captures eligible offscreen targets and input native
generations. Private framebuffer metadata describes the retained attachment,
separately from a public texture that can acquire replacement storage. Target
pins force storage orphaning; input pins preserve native identity while following
in-place metadata updates until replacement. Their deletion custody converges
with EGLImage ownership rather than manufacturing a new BO/export lifetime.
Private framebuffer deletion precedes release of its target pin. Raw graphics
I/O revokes program, layout and target knowledge together; a later successful
error drain cannot recreate that authority.

Upload scratch, native call arguments, inverse receivers and uniform write
counters are reserved before granting their corresponding local prediction.
Uniform uploads borrow bounded nonshared arrays synchronously. Optional CPU
preparation refusal is distinct from guest GL flags: a preallocated scope binds
the exact private error receiver, preserving earlier flags and nested owners.
Definite refusal executes the original API through its observed path; uncertain
entry is reconciled without replay. Native OOM retains the approved context-reset
policy, including under the audit; other unpredicted native errors remain fatal
under the audit. No numeric error filtering substitutes for provenance.

Optional action13 now reserves exact executable/sampling authority before the
guest accepts eligible retained-buffer or inline draws. Separate families avoid
allocating inline upload storage for VBO users. The bounded C readiness cache
keys canonical input serials and shared image revisions: a peer's replacement
storage renews new-call authority, while ordinary content updates keep the warm
proof. Old accepted records retain their original native generations. Private
uniform mirrors exist only while opted-in proofs reference their executable;
exceptional native-reset recovery reconciles them before a healthy peer resumes.

Prepared inline records preserve the full first-vertex operand and use bounded
CPU upload scratch. A compact header handles the existing maximum-size payload
without narrowing the GL API. Successful native context admission reserves the
bounded payload receiver, immutable scalar capabilities and checked native-call
rows before acknowledging creation. Journals share that binding-owned receiver;
Node's null-renderer refusal allocates none. Decoding borrows bytes only for the
synchronous command stack and clears them in finally,
including after Wasm memory growth. Full shape and authority checks precede any
upload or private pointer mutation. Stale authority gets the ordinary GL error;
an invariant lost after preflight fails loudly.

Cold CPU receivers own native pins before any later map insertion. Shader
variants likewise reserve program/shader deletion receipts and their result
receiver before native creation, retaining the original context owner through
publication failure, deferred cleanup and normal retirement. Nested retirement
cannot collect the same in-flight receipt twice.

Predicted scalar setters mutate their context's live rows without replacing
tuples or querying capabilities late. Shared blend variants compare both context
row identity and value revision; saturation stays permanently dirty rather than
reusing stale values. Checked native DepthRange/BlendFunc failures still use the
current logical context's original reset authority.

These controls do not establish B1 completion. Final application/conformance
checks, measurements and the complete normal preview remain required. Ordinary
GL now shares reusable decoding, whose CPU cost remains unmeasured. Retaining
storage alone does not prove every later CPU emulation receiver exists.

### Fatal native-error audit and submitted batches

The native error audit has two evidence modes. Record mode retains the
per-method native oracle for inventory and localization. Fatal mode follows
the production submission boundary for host-accepted work: validated native
calls do not independently read `getError`, and the submitted batch samples
the real native error queue. Explicit error predictions, remaining
native-decides paths, and private bookkeeping retain exact checks. Before
crossing into an exact check, the audit fences earlier deferred work so its
error cannot be attributed to the next operation or authorize publication.
Unexpected flags reset the original logical owner before the fatal boundary;
native out-of-memory retains its documented context-reset policy.

Oracle-held flags distinguish older observations from observations in the
current submission. A current exact boundary cannot disappear merely because
a utility omitted its own drain; an older held flag cannot become a new
batch failure. The submission identity is an empty token, without a logical
binding, guest memory or a cleanup callback. An allocation result reaches its
reserved native receiver before an exact out-of-memory post-check resets the
context. Batch diagnostics describe actual observed flags at their real
boundary and do not claim a fabricated per-method `NO_ERROR` result.

The internal `withNativeBatch` dispatcher is a live ESM binding. Audit
configuration installs its fatal adapter, and reset/record configuration
restores the original production body. Production callers use ESM imports;
dynamic test consumers retain the module namespace. Copying/destructuring
this internal callable is forbidden by the source lifetime guard, including
common literal element and string-key captures. This is an internal caller
constraint, not a guest API or wire ABI change. The guard checks supported
callers and common capture forms; it is not a general JavaScript alias
interpreter. Configure-before-import and configure/reset/reconfigure controls
protect module initialization and import cycles.


### Exact graphics file and buffer ownership

The B1 ownership endpoint (`0xc14064e7`, a 320-byte private ioctl packet)
separates retained graphics resources from public descriptor numbers. A
capability binds the process and exec generation to an explicit open file
description reference. Buffer capabilities additionally retain the exact
internal buffer object and its namespace custody. Closing or replacing a
public descriptor, or closing and reusing a GEM handle, cannot redirect
cleanup to the replacement resource. Ordinary descriptor operations retain
their existing semantics.

Mutations have monotonic transaction identities and immutable receipts. A
lost reply permits reading that exact receipt, never replaying the native
operation. Receipt acknowledgement is distinct from resource consumption;
an error after consumption cannot authorize a second release. Fork copies
independent child pins and receipt custody, while exec/exit drain the
process's resources through ordinary complete file-description cleanup.
Storage inheritance does not grant execution in the parent's GL renderer.

Owned mappings use a staged constructor. The kernel reserves a mapping
plan without retiring a fixed-address predecessor. While holding the same
serialized kernel entry, the host grows memory, asks the optional
`kernel_owned_mapping_finish` export to commit or roll back, and constructs
new host mapping state before publishing success. Re-reading a completed
receipt cannot zero or re-prime a mapping that guest code has since used.
Read-only polls retain their original timeout budget and exact task
identity; cancellation retires that wait rather than an unrelated request.

The endpoint is additive within program 56, unpublished host 3, GL 17 and
fork 21. This source checkpoint and its focused controls do not establish
complete B1 application, browser-memory, conformance or native-feel
acceptance. The new guest-library connection and coherent normal-built
preview must complete those gates in this iteration.


The guest graphics libraries now carry these capabilities through private C
receivers instead of retaining public descriptor numbers for later cleanup.
A single libc archive member owns receiver and nonce state; software that
never references the graphics helpers acquires no graphics initialization or
universal descriptor hook. Acquisition and capture publish recoverable
custody even when the caller's reply fails. A completed mutation commits its
transaction, acknowledgement and consumption metadata before clearing its
pending marker, so a forked child recovers the original immutable receipt
rather than repeating an operation.

Public image identity, explicit storage holds, renderer holds and lexical
per-thread borrows are separate lifetime categories. A child preserves the
fork caller's active borrows and process storage while dropping vanished
peer-thread borrows and inherited renderer access. Graphics metadata mutexes
use process epochs rather than inherited pthread owners. Cold publication
uses one fork guard for pointer/reference changes and transfers retiring
capabilities into a globally rooted, epoch-claimed queue before native work.
No native operation, receiver lock or driver futex wake runs under that guard.

The ownership connection now has selected normally built target controls for
descriptor reuse, replacement mappings and inherited BO/image storage on Node
and all three browser engines. EGL's outer queues have durable pending native
capsules. Full raw-client callback enforcement, the complete application/image
rebuild and stage, memory, conformance and latency gates remain required.


An image now retains an independent exact source-file edge as well as its BO
storage. Final generation retirement revokes every matching image's borrowed
generation pointer before freeing the generation; allocator address reuse
cannot admit an old image to a replacement renderer. A cold retain/publish
transaction couples the FILE reference increment with the global image root,
and releases the publication guard before receiver unlock. Private transfers
use the retained source file, while renderer/public admission requires a live
matching generation. Only creation and final retirement perform this work.

Private mapping actions13/14 additionally bind cleanup to a nonzero,
monotonic Rust-owned mapping identity. Splitting/shrinking a mapping keeps
that identity; a new mapping at the same address and BO gets another one.
Both public GEM and owned FILE/BO mappings accept a nonempty prefix bounded
by page-rounded CPU storage, as PRIME mappings already do. Requiring a whole
BO would reject legal partial replacement before its ownership could be
tested. The constructor retains the requested binding length, and its staged
overlap transaction preserves every unaffected fragment and exact identity.
Conditional retirement preflights every remaining original fragment before
native effects and leaves replacement VMAs untouched. Ordinary POSIX
`mmap`/`munmap` and established action4 retain their semantics. Rust copies
the complete mapping counter and IDs at fork independently of the unchanged
fork21 serialized layout, including after every prior mapping has retired.

Guest mapping capsules remain rooted with their FILE/BO sources until exact
retirement is known complete. Receipt recovery publishes the capsule before
another FILE operation can acknowledge its result; atomic release/acquire
phase publication also covers unrelated same-FILE recovery callers. Private
EGL session/image constructors become discoverable before native effects
but cannot be selected publicly until sealed. GBM BO/surface destruction
keeps whole rings rooted through callbacks and removes exact nodes rather
than retaining list cursors. A pending front-hold release consumes its caller
slot with the corresponding ring obligation in one guarded publication.
Ordinary frame release acquires no retirement actor or global queue scan.

Heap ActorScope identities distinguish a continuing callback stack from a
dead/vanished peer. EGL outer surface/generation queues use independent
claims and bounded cold retries. Durable native leaf APIs distinguish pending
custody, completion and explicit inherited-boundary transfer; unknown progress
cannot be inferred from a void return. Raw-client D-59 entry and callback-return
enforcement now has source/native controls; rebuilt target and application
acceptance remains required. These controls do not establish full B1. Libc
preserves a child-only multithreaded-fork epoch
before rebinding its copied thread list; this primitive alone does not
implement the approved Wayland boundary.

Native cleanup backends request EGL's existing cold post-context-unlock drain
only after publishing actual ready work. The backend retains an exact heap
actor claim; another live actor's work rearms that request, and completed or
blocked work does not introduce a repeated frame scan. Each positive rearm
is persisted before entering the next callback-capable backend, because that
callback may end its thread. Cached unlocks add no new native hook.

D-59's foundation classifies inherited Wayland custody using the private libc
multithread-fork epoch and platform-owned metadata, without following an old
native graph. A transferred heap owner is distinct from completed cleanup or
a Worker acknowledgement. Raw client wrappers check object admission before
native dereference. Ordinary parent allocations keep the epoch-zero fast path;
after multithreaded fork, only newly allocated native ranges enter the child's
balanced provenance index. The copied native graph is never used as proof.

Wayland native continuations retain caller-rooted live/retired capsules across
proxy, queue, surface and connection release. Owned ordinary logging captures
immutable formatted text and the selected canonical handler; native progress
seals before handlers run outside native/window/EGL locks. Separate diagnostic
owners preserve FIFO per origin, and independent actor claims prevent replay
of a handler that ended its thread. The event/error-only resolver uses an
existing claimed window operation; cached successful frames do not prepare or
scan diagnostic state. Single-thread child disconnect performs local cleanup
without shutting down the parent's shared socket OFD. Inherited rendering
admission remains revoked independently of the multithread native boundary.

EGL's outer surface/generation queues now retain these exact live/retired
capsules, publishing custody before enqueue and keeping an independent actor
claim across native effects and callbacks. PENDING or ERROR retains the shell
for another cold lifecycle event; ERROR emits a raw diagnostic outside locks.
COMPLETE and BOUNDARY_TRANSFERRED remain distinct, and either permits shell
retirement only after every child slot is empty. Optional native backends must
provide the pending contract before acquisition; no opaque void release can
substitute for it. Both pending references remain weak for KMS-only linkage.
No hot draw/frame retry or diagnostic scan is added. Normal-target runtime and
application acceptance remains pending; neither an opaque native return nor
explicit boundary transfer acknowledges completed native cleanup.


Raw callback continuations capture original native object references before
upstream validation can replace a destroyed argument with NULL. Application
arguments retain native semantics; only the original native unref tail is
completed after a callback ends. Delivered file descriptors are marked before
user code runs and cannot be closed by later closure cleanup after number reuse.
Cancellation is suspended only around actual undelivered descriptor closure,
then restored after native unlock. An exact cold token permits the audited
hidden EGL queue to use its retained owner instead of public callback custody;
queue identity, epochs, owner claim and current log capture must all agree.
A generic log capture does not authorize this exception. An entry with no
callback roots does not traverse the callback-completion list. The package
build checks the exact reviewed upstream layouts before compiling these hooks.

Cold EGL buffer transfers keep acquired FILE, PRIME and up to three BO owners
in a persistent capsule on the already rooted target session. A claim is
published before effects, and completed capture outputs never live only on a
vanished peer's stack. The capsule spans the final native consumer and all
YUV planes; every remaining edge moves to durable exact retirement before its
claim is cleared. A separate generation-rooted receiver owns import/format
validation until it atomically publishes the public record. It avoids a second
anonymous public-BO retain. Unknown outcomes remain rooted and loud.

Foreign-fork cleanup adopts vanished-peer receivers but retains a continuing
forkcaller's entire old operation, including session and storage owner fields.
Fresh initialization can proceed with its normal independent storage retain;
it does not reuse the old receiver or replace its namespace. Only an old graph
with no live operation can be unlinked. These are cold ownership operations;
warmed selectors and unused graphics features acquire no added scans or native
queries. Node/browser execution, coherent application builds, conformance and
native-feel measurements remain separate acceptance requirements.


The complete-response control uses an explicit selected-display ROI policy.
It retains owned PID/window/foreground/geometry checks and overlay metadata,
while determining response visibility from actual unfiltered display pixels.
The recorder rejects legacy sparse matcher commands in that mode before
changing state. This prevents a sparse configuration from inheriting relaxed
rectangle authority. Synthetic source challenges paint with the response;
unarmed originals and failures remain in the evidence ledger. The standalone
launcher copies and seals its authored source/config closure before compiling
or executing it and refuses changed origin or sealed inputs afterward.

Integrated Swift/Node and three-engine headless controls validate these tooling
contracts only. Physical opaque/partial/hidden-window adversarial controls and
observer overhead remain unqualified. No complete-presentation coverage,
originating native layer, application latency or native-feel claim follows.

### Thread Worker startup and early process exit

The shared Node/browser Worker protocol acknowledges pthread TLS, table and
syscall-channel initialization before the existing clone transaction returns
success. Merely constructing a Worker leaves asynchronous module loading and
instantiation outstanding; an immediate parent abort could otherwise overtake
that startup and require forced containment. Startup cancellation settles the
same transaction without fabricating readiness. The startup acknowledgement
is separate from `memory_quiescent` and never proves resource retirement.
A running compute-only thread can still require the documented forced path.
This change is undergoing the Node port's native and browser regression gates.
