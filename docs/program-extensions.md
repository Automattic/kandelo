# Required program extensions

The supported ABI-56 base program snapshot and digest remain unchanged.
New independently versioned interfaces use reserved Wasm import modules
beginning with `kandelo.`. An import is a **required interface declaration**;
it is not advisory metadata that a host may ignore. Old base programs import
none of these interfaces. This mechanism does not relax base ABI admission.

`crates/program-abi/src/program_extensions.rs` owns the declarations.
`cargo xtask program-extensions` generates the extension manifest
`abi/program-extensions.json`, host constants, Rust standard-library wire
constants/import declaration, and combined SDK linker allowance. `--check`
verifies those generated files; `xtask dump-abi --check` includes this check.
Keep the module version's signature, wire fields and meanings immutable.
An incompatible interface requires a new module version; regenerating the
manifest does not make an incompatible change to an existing version valid.

Native artifact admission and the shared host policy reject unknown reserved
modules, unsupported versions, unknown names, wrong import kinds, missing or
multiple process memories, and mismatched function signatures. Dynamic loading
also checks the namespaces the actual process worker supplies before
instantiating the module. Tests include a host with no extension support:
ordinary base programs are admitted, while a program requiring stack capture
is refused. The SDK linker checks the same declarations; a symbol allowance
alone cannot turn an ordinary `env` import into a versioned interface.

## Stack capture version 1

Module `kandelo.stack.v1` supplies `__kandelo_stack_capture_v1`:

```text
(buffer: pointer, capacity: i32, maximum_frames: i32) -> i32
```

The pointer is i32 for memory32 and i64 for memory64. Capacity and maximum
frames are unsigned 32-bit values. Capture is synchronous in the executing
process/thread worker. It writes at most the caller's capacity and returns
the positive packet byte length. Errors are fixed negative values, without
changing guest `errno`: invalid arguments or metadata `-22`, invalid guest
address `-14`, and capacity below the 48-byte header `-105`. Invalid input
does not write the guest buffer. Capacity is at most 65,536 bytes; frame
requests are 1–128. A packet that cannot hold more complete frames reports
truncation. Capturing does not unwind, resume, or alter guest frames.

All integers are little-endian. The packet header is 48 bytes:

| Offset | Type | Meaning |
|---|---|---|
| 0 | u32 | Four bytes `KSTK` |
| 4 | u16 | Version 1 |
| 6 | u16 | Flags: truncated 1, module unresolved 2 |
| 8 | u32 | Frame count |
| 12 | u32 | Complete packet byte length |
| 16 | 32 bytes | SHA-256 of the exact loaded main program, or zero if ambiguous |

Each frame has a 32-byte header followed immediately by name bytes and source
path bytes, with no padding:

| Offset | Type | Meaning |
|---|---|---|
| 0 | u32 | VM function index |
| 4 | u32 | Flags: has PC 1, has name 2, has source 4, module known 8 |
| 8 | u64 | Absolute Wasm module instruction offset, or zero if unavailable |
| 16 | u32 | One-based source line, or zero |
| 20 | u32 | One-based source column, or zero |
| 24 | u32 | UTF-8 name length, at most 4,096 bytes |
| 28 | u32 | UTF-8 source path length, at most 16,384 bytes |

Names come from the exact module's name section when its identity is known,
otherwise from the engine's observed frame text. Source lookup requires an
actual instruction offset within that exact function body and a matching
code-bound `kandelo.debug.lines` map. A code offset is not a linear-memory
address or a function-table index. Missing offsets, names and source locations
remain missing; consumers must not invent substitute addresses or paths.

The worker builds that metadata from the program bytes on the first capture.
A process worker therefore keeps its program bytes for the process's
lifetime when the main module imports `kandelo.stack.v1`; every other
process releases them before it reports ready. Rust's standard library
imports this module, so every Rust process keeps them.

The worker captures actual VM frames, excluding JavaScript frames. Native
stack formats and depth limits differ across engines. If an engine supplies
function indices without offsets, function names remain usable but lines
cannot be resolved. The host marks identity unresolved while a side module is
being instantiated or any guest side library is live; it does not assign the
main program's source map to another module's frame. A per-frame module-known
flag governs whether the header digest applies to that frame.

The Rust backend validates the complete packet and owns each frame's metadata.
Symbol lookup uses that owned frame, not a process-global last-capture cache;
bare-address lookup has no owning module and remains unresolved. Formatting
retains named frames when a native engine omits the PC. Source filenames are
diagnostic strings only: no source file is opened or fetched by capture or
resolution. Worker memory and guest views are neither transferred to a
persistent browser realm nor retained across an asynchronous operation.

## Stack fault version 1

Module `kandelo.stack-fault.v1` supplies `__kandelo_stack_fault_v1`:

```text
(address: pointer, may_catch: i32, reserved: i32) -> i32
```

libc's `__kandelo_stack_overflow` trampoline is the only caller. The SDK's
link-time pass calls that trampoline when a new `__stack_pointer` would leave
the thread's `[__stack_limit, __stack_base]` window, before the assignment
commits. The trampoline has no shadow frame, so the call needs no stack.

The host sends channel request 603 with the rejected pointer, and does not
defer signal delivery for it. The kernel, for the calling task only:

- with `may_catch` 1, a caught `SIGSEGV` disposition with `SA_ONSTACK`,
  `SIGSEGV` unblocked, and an enabled alternate stack that is not already in
  use, prepares a `SIGSEGV` delivery record (`si_code` `SEGV_MAPERR`,
  `si_addr` the rejected pointer) ahead of any pending signal, marks the
  alternate stack in use, applies `sa_mask`, `SA_NODEFER` and
  `SA_RESETHAND`, and returns 0;
- otherwise terminates the process with `SIGSEGV`. This is the outcome Linux
  produces when it cannot push a signal frame: no alternate stack, a handler
  without `SA_ONSTACK`, a blocked or ignored `SIGSEGV`, or an alternate stack
  that is already in use.

On 0 the trampoline reads the record's alternate stack from the channel,
moves the window and `__stack_pointer` to it, and runs the ordinary libc
signal dispatcher. The handler may leave with `siglongjmp`, which retires the
handler frame and clears `SS_ONSTACK`. If the handler returns, the faulting
assignment would fail again, so the trampoline calls the import with
`may_catch` 0 and the process dies with `SIGSEGV`. `reserved` must be 0.
A non-zero result is a negative errno and the trampoline traps.

## Kernel log version 1

Module `kandelo.klog.v1` supplies `__kandelo_klogctl_v1`:

```text
(buffer: pointer, capacity: i32, action: i32) -> i32
```

It is `klogctl(action, buffer, capacity)` over the kernel message ring, with
the arguments reordered to the `(pointer, i32, i32)` shape shared with stack capture. musl's `klogctl()` is replaced in the overlay
(`libc/musl-overlay/src/linux/klogctl.c`) to call it, so a program imports
the interface only if it links `klogctl()`; every other program keeps its
base identity. A non-negative return is `klogctl`'s result. An error is a
negative errno (`-22` invalid action, length or missing buffer, `-1` a
clear by a non-root caller, `-14` an unusable buffer), and the libc wrapper
turns it into `-1` with `errno` set. Actions 2–5, 9 and 10 are served.
Every other action is refused with `-22`, including the console-level
actions 6–8, because Kandelo has no console log level. The read actions render
`<pri>[seconds.microseconds] text` lines.

**Why an extension.** musl issues `SYS_syslog` (304), which the frozen
base program surface does not declare. Declaring it would add a syscall
number, a buffer descriptor and a scalar contract to that surface and so
change the digest every supported program carries. The kernel therefore
answers 304 with `ENOSYS`, and a program that needs the ring says so
through this import. A host that cannot serve it refuses the program
instead of handing it an empty answer.

**How the call reaches the kernel.** The ring is kernel state, so the
process worker serves the import by issuing kernel-host request
`extension_requests::KLOG_V1` (600) on the calling thread's own channel.
The kernel stages the buffer through that request's descriptor in
`host_abi::EXTENSION_REQUEST_DESCRIPTORS`, the same way it stages a
syscall's, so no log bytes pass through host code. The request number
and descriptor are kernel-host surface (`extension_requests` in
`abi/snapshot.json`), versioned by `HOST_ADAPTER_VERSION`, not by the
program digest. They are reachable only through this import: no
program's libc marshals 600.

See [optional source-line maps](fork-instrumentation.md#optional-source-line-maps)
and the [Rust debugging workflow](rust-target.md#source-diagnostics-and-backtraces).

## Side module mapping version 1

An executable that can open a named side module declares
`kandelo.loader.v1.__kandelo_map_module_v1`. Its arguments are a pointer
to a request in process memory, a byte length and an action. Its result
is an i32. Four pointer-width words form each request.

| Action | Request words | Result |
| --- | --- | --- |
| Inspect | Module bytes, byte count, response buffer, capacity | Encoded byte count or negative error |
| Map | Module bytes, byte count, guest mapping record, table high-water mark | Staged mapping token or negative error |
| Advance | Token and three output words | Positive table slot to call, zero when finished, or negative error |
| Retire | Guest mapping record and three reserved words | Zero on retirement or negative error |

Inspection returns the module's needed names, import rows and symbol
index in one transfer. Libc selects providers and builds a binding
vector before calling Map. The stable record contains addresses for
the binding and dependency vectors, their counts and the nonzero
mapping generation. Libc calls initializer slots from Wasm. Advance
returns the memory and table bases and tracks the table high-water
mark across Workers. Retire releases the process-selected mapping
after libc has applied its lifetime rules and called finalizers.

The extension preserves the base program ABI. The runtime still
recognizes artifacts using the ABI-56 host loader imports. SDK links
refuse those imports in new executables. Artifacts may declare one
loader interface. The host rejects mixed interfaces before execution.

## Stat cache version 1

Module `kandelo.stat-cache.v1` supplies `__kandelo_stat_cache_v1`:

```text
(path: pointer, output: i32, request: i32) -> i32
```

The low eight bits of `request` are the ordinary `stat`, `lstat`, or
`fstatat` syscall number. For `fstatat` the upper 24 bits carry its flags
and the directory argument is implicitly `AT_FDCWD`. The path is a guest
C string. A return of 1 writes the ordinary memory32 stat record to
`output`. A return of 0 leaves the output and guest errno alone. The SDK
then uses the ordinary syscall, including all error and signal handling.
Memory64 and native engines without the accelerator supply the 0 result.

The kernel certifies successful results for exact regular-file names on
KIFS v3. It checks pathname routing, search permissions, the process
credentials and cwd, and mount and inode generations. The host publishes
that detached result after request completion and closes the publication
before subsequent kernel ingress. One bounded publication per computer
can serve the exact process generation that holds its token. A later
mount, pathname, credential or inode change invalidates the affected
results. Fork children sharing an address space, pthreads, and other
ineligible requests use the syscall path.

The SDK adds this import to memory32 programs that link the syscall glue.
Those builds require a host that declares this extension. Existing
ABI-56 programs keep their original admission and syscall behavior.
The extension does not change the filesystem disk format.

## Process-shared POSIX synchronization version 1

Module `kandelo.psync.v1` supplies `__kandelo_psync_v1`:

```text
(info: pointer, capacity: i32, flags: i32) -> i32
```

The pointer is i32 for memory32 and i64 for memory64. The process worker
serves negotiation synchronously. With zero flags and at least 12 bytes of
capacity, it writes the following little-endian packet and returns 12.
Nonzero flags return `-22`, insufficient capacity returns `-105`, and an
unusable pointer returns `-14`. Errors leave the output buffer untouched.

| Offset | Type | Meaning |
|---|---|---|
| 0 | u32 | Four bytes `KSYN` |
| 4 | u32 | Version 1 |
| 8 | u32 | Kernel request number for this host adapter |

Libc caches the negotiation result in the executable's memory. A fork copies
that cache and an exec starts with a fresh cache. Linking `sem_init`,
`sem_open`, `pthread_spin_init`, or a pthread `*attr_setpshared` function
pulls in the required import, even if the caller chooses private mode at
runtime. The operation paths use weak references. An executable that
only operates on a process-shared object created by another image must
also opt in by linking one of these functions. Existing ABI-56 binaries
keep their original imports and legacy requests.

For a retained executable, the kernel takes the declaration from the bytes
it commits, including a prepared group image. The replacement's reservation
must succeed before exec retires the outgoing image. For fresh launches from
host-supplied modules, the host reports the import before the worker runs.

The negotiated request uses the calling thread's ordinary syscall channel
and receives `(operation: u32, object: pointer, initial: u32, clock: u32,
deadline: pointer, reserved: 0)`. Libc supplies the value recorded at init,
including on later calls, which lets a file-backed object start fresh when
the kernel table is empty. Pass zero for clock and deadline when they are
unused. The deadline points to an ABI timespec and is absolute in the
specified clock. The kernel resolves the address to a memory-object key
and never decodes musl's `sem_t`.

| Operation | Code | Successful result | Operation-specific errors |
|---|---:|---|---|
| `SEM_INIT` | 1 | 0 | `EINVAL` for an invalid value, `EBUSY` with waiters |
| `SEM_DESTROY` | 2 | 0 | `EBUSY` with waiters |
| `SEM_WAIT` | 3 | 0 | `EINTR` after a handler without `SA_RESTART` |
| `SEM_TRYWAIT` | 4 | 0 | `EAGAIN` when a permit is unavailable |
| `SEM_TIMEDWAIT` | 5 | 0 | `EINTR` after a handler without `SA_RESTART`, `ETIMEDOUT` at the deadline, `EINVAL` for an invalid clock or timespec |
| `SEM_POST` | 6 | 0 | `EOVERFLOW` at `SEM_VALUE_MAX` |
| `SEM_GETVALUE` | 7 | Current count | |

Errors are returned as negative errnos. `EINVAL` also covers a misaligned
address or a missing object in non-file memory. An inaccessible address
returns `EFAULT`. The kernel returns `ENOMEM` when object or wait admission
is exhausted. It returns `ENOSYS` for an unknown operation or a request
from an image that did not declare the import. The usual cancellation-point
glue handles semaphore cancellation. Both host adapters publish completions
through the existing wait queue transport and treat trywait's `EAGAIN` as
a final result.

Pthread operations use those same six slots as
`(operation, object, attributes, clock, payload, reserved)`. The clock
and attributes are u32 and the payload is a pointer. Unused slots are
zero. Mutex attributes use the low two bits for normal (0), recursive
(1) or error-checking (2), with bit 2 set for robust. Cond operations
pass the condition's initial clock as attributes, barrier operations
pass the participant count, and rwlock and spin operations pass zero.

| Operation | Code | Clock and payload | Operation-specific errors or results |
|---|---:|---|---|
| `MUTEX_INIT` | 0x10 | | `EBUSY` |
| `MUTEX_DESTROY` | 0x11 | | `EBUSY` |
| `MUTEX_LOCK` | 0x12 | Clock and optional timespec pointer | `EDEADLK`, `EAGAIN`, `ETIMEDOUT`, `EOWNERDEAD`, `ENOTRECOVERABLE` |
| `MUTEX_TRYLOCK` | 0x13 | | `EBUSY`, `EAGAIN`, `EOWNERDEAD`, `ENOTRECOVERABLE` |
| `MUTEX_UNLOCK` | 0x14 | | `EPERM` |
| `MUTEX_CONSISTENT` | 0x15 | | `EPERM`, `EINVAL` |
| `COND_INIT` | 0x20 | | `EBUSY` |
| `COND_DESTROY` | 0x21 | | `EBUSY` |
| `COND_WAIT` | 0x22 | Clock or 0xffffffff, condition input packet | `EPERM`, `ETIMEDOUT`, `EOWNERDEAD`, `ENOTRECOVERABLE` |
| `COND_SIGNAL` | 0x23 | | |
| `COND_BROADCAST` | 0x24 | | |
| `COND_SEQUENCE` | 0x25 | Pointer to an eight-byte output buffer | Writes the current notification sequence |
| `COND_WAIT_PRIVATE` | 0x26 | Clock or 0xffffffff, private-mutex condition input packet | `ETIMEDOUT`, internal `EINTR` |
| `RWLOCK_INIT` | 0x30 | | `EBUSY` |
| `RWLOCK_DESTROY` | 0x31 | | `EBUSY` |
| `RWLOCK_RDLOCK` | 0x32 | Clock and optional timespec pointer | `EAGAIN`, `ETIMEDOUT` |
| `RWLOCK_TRYRDLOCK` | 0x33 | | `EBUSY`, `EAGAIN` |
| `RWLOCK_WRLOCK` | 0x34 | Clock and optional timespec pointer | `ETIMEDOUT` |
| `RWLOCK_TRYWRLOCK` | 0x35 | | `EBUSY` |
| `RWLOCK_UNLOCK` | 0x36 | | `EPERM` |
| `BARRIER_INIT` | 0x40 | | `EBUSY` |
| `BARRIER_DESTROY` | 0x41 | | `EBUSY` |
| `BARRIER_WAIT` | 0x42 | | Returns 1 for the last arrival in a round |
| `SPIN_INIT` | 0x50 | | `EBUSY` |
| `SPIN_DESTROY` | 0x51 | | `EBUSY` |
| `SPIN_LOCK` | 0x52 | | |
| `SPIN_TRYLOCK` | 0x53 | | `EBUSY` |
| `SPIN_UNLOCK` | 0x54 | | `EPERM` |

The condition input packet holds three little-endian u64 fields. The
mutex pointer is at byte 0, its attributes at byte 8 and the optional
timespec pointer at byte 16. Narrow guest pointers are zero-extended.
Clock 0xffffffff selects the condition's stored clock. A zero timespec
pointer requests an untimed wait. Deadlines use `CLOCK_REALTIME` (0)
or `CLOCK_MONOTONIC` (1) and are converted once per park to the kernel's
monotonic clock.

A caller waiting on a shared condition with a private mutex reads the
condition sequence with `COND_SEQUENCE` while it holds the mutex.
The kernel writes a little-endian u64. Libc releases the mutex and sends
`COND_WAIT_PRIVATE` with two little-endian u64 fields. Byte 0 holds the
observed sequence, and byte 8 holds the zero-extended optional
timespec pointer. The clock and deadline rules are the same as for
`COND_WAIT`. If the sequence has changed, the wait returns immediately.
Otherwise the comparison and park are one kernel operation. Signal and
broadcast advance the sequence and wake registered waiters in the same
kernel entry. Libc reacquires the private mutex before returning or
acting on cancellation.

Pthread operations return zero on success except for the last barrier
arrival, which libc translates to `PTHREAD_BARRIER_SERIAL_THREAD`.
`EOWNERDEAD` (130) indicates acquisition of a robust mutex and
`ENOTRECOVERABLE` (131) indicates failure to acquire it. Condition waits
use the cancellation-point transport and delay cancellation until mutex
reacquisition. The kernel may report an internal interruption to libc
to run a signal handler and resume a pthread operation. Pthread callers
do not receive `EINTR` from these operations.

The host-to-kernel request, argument descriptors and image registration are
adapter-versioned. A program discovers the request number from the packet.
The ABI-56 program digest does not include any of these adapter details.

## Shared-memory execution, private growth and copy-on-write

A grouped executable requires the shared memory import
`kandelo.memory-group.v3.memory` and the function import
`kandelo.memory-group-growth.v1.__kandelo_memory_group_grow_v1`:

```text
(delta_pages: i32) -> i32
```

The delta is unsigned. The result is the previous private virtual page count,
or -1 on allocation refusal; zero delta queries that count without allocating.
The actual kernel image and frame-pool owners choose, zero, charge and retain
physical frames before publishing the new virtual extent. The worker supplies
only its admitted channel and transports the scalar request. Caught signals
remain pending until an ordinary request with the libc signal-return shim.

The normal SDK translator adds the exact function import and `kernelGrowth: 1`
metadata. Old grouped artifacts must be rebuilt; the ordinary ABI-56 baseline
and base libc linker allowance are unchanged. Hosts without grouped execution
refuse these required interfaces. The kernel-host transport is request 601,
versioned with the host adapter rather than the program digest.

This grows a process's private virtual memory. Resizing shared objects remains
a follow-up.

A grouped executable also requires the function import
`kandelo.memory-group-cow.v1.__kandelo_memory_group_break_cow_v1`:

```text
(virtual_address: i32) -> i32
```

Grouped fork shares each untouched private page between parent and child,
marked by bit 2 of its page-table entry. A store, an atomic read-modify-write,
an atomic wait or a notify on such a page first calls this import with the
virtual address. The actual kernel gives the page a frame that only the
calling image names, copying it if another image still shares the frame, and
rewrites every entry of the caller's table that names it. The result is the
physical address for the virtual one. It is -1 when the kernel refuses: the
channel errno is `ENOMEM` when no frame is free, or `EFAULT` when the page lost
its read rights. The translated program then traps, and no entry or byte has
changed. Reads, including atomic loads, never call it. The copy keeps the
page's rights, so a wait on a read-only page breaks it too. The program
re-reads its entry after the call and asks again if a sibling thread's fork
aliased the frame meanwhile.

The normal SDK translator adds the exact import and `kernelCopyOnWrite: 1`
metadata; grouped admission refuses an artifact without both. The kernel-host
transport is request 604, versioned with the host adapter. Caught signals stay
pending, as for growth. See [shared-memory groups](shared-memory-groups.md) for the
complete executable, ownership and preview limits.
