# Required program extensions

The supported ABI-56 base program snapshot and digest remain unchanged.
New independently versioned interfaces use reserved Wasm import modules
beginning with `kandelo.`. An import is a **required interface declaration**;
it is not advisory metadata that a host may ignore. Old base programs import
none of these interfaces. This mechanism does not relax base ABI admission.

`crates/program-abi/src/program_extensions.rs` owns the declarations.
`cargo xtask program-extensions` generates the extension manifest
`abi/program-extensions.json`, Rust standard-library wire
constants/import declaration, and combined SDK linker allowance. `--check`
verifies those generated files; `xtask dump-abi --check` includes this check.
The C headers and the host's constants,
`host/src/generated/program-extensions.ts`, are not committed: builds and
tests generate them (`xtask bindings`).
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

## Realtime clock version 1

Module `kandelo.clock.v1` supplies `__kandelo_clock_gettime_v1` with the
signature `(output: pointer, clock_id: i32, flags: i32) -> i32`. Flags must
be zero. Clock ID zero requests `CLOCK_REALTIME`. On success the Worker
writes signed 64-bit seconds followed by signed 64-bit nanoseconds, both
little-endian, and returns zero. It returns `-22` for invalid flags,
`-14` for an invalid output address, and `-38` if the host cannot serve
the requested clock locally. Errors leave the output unchanged.

The Worker reads the machine's existing realtime clock origin. No kernel
syscall or signal-delivery boundary occurs on success. Programs can use
this interface for frequent timestamp samples and fall back to ordinary
`clock_gettime` when unavailable. CPU-time clocks and deterministic
image-build clocks retain their existing kernel paths.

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

Only the engine can walk the stack, and it gives text. The worker hands that
text to the computer's generator Worker (`host/src/fork-resume-service.ts`) and
waits. The kernel's reader of Wasm files (`crates/wasm-reader`) runs there, on one
memory for all programs: Chromium can hold only about 120 Wasm memories.
`crates/wasm-debug-info` reads the text, names each frame and makes the packet
(`src/stack.rs`).

The reader takes that metadata from the program bytes on the first capture, and
keeps it until another program captures a stack.

The worker captures actual VM frames, excluding JavaScript frames. Native
stack formats and depth limits differ across engines. If an engine supplies
function indices without offsets, function names remain usable but lines
cannot be resolved. The host marks identity unresolved while a side module is
being instantiated or any guest side library is live; it does not assign the
main program's source map to another module's frame. A per-frame module-known
flag governs whether the header digest applies to that frame.

Source filenames are diagnostic strings only: no source file is opened or
fetched by capture or resolution. Worker memory and guest views are neither
transferred to a persistent browser realm nor retained across an
asynchronous operation.

## Stack capture version 2

Module `kandelo.stack.v2` supplies `__kandelo_stack_capture_v2`, with
version 1's signature, limits, errors and packet layout. Only two things
differ: the header's version is 2, and frame flag 16 (`FRAME_INLINED`)
marks a record for a function that was inlined into the next record.

Version 1 writes one record per engine frame, at the innermost source
position of its PC. When the compiler inlined a function there, that
position is inside the inlined function, while the record carries the
engine frame's own name, so the inlined function is missing from the
backtrace and its line is attributed to the caller. Version 1's meanings
cannot change, so the inlined functions get a new version.

Records stay innermost first. An engine frame whose PC is in inlined code is
written as its innermost inlined function's record, then each outer inlined
function's, then the engine frame's own record, which has no
`FRAME_INLINED` flag:

| Record | Name | Source position |
|---|---|---|
| Innermost inlined function | Its debug-map name | The PC's position |
| Each outer inlined function | Its debug-map name | Its call into the next inner one |
| The engine frame's own function | As in version 1 | Its call into the outermost inlined one |

All of an engine frame's records carry the same function index and PC.
Inlined records always have a PC, a known module and a source position, and
so does the engine frame's own record after them. Names of inlined functions
are the DWARF linkage names (mangled for Rust), like name-section names; an
inlined function without one has no name, and the engine's text is never
used for it, because that names the enclosing function. An engine frame
without a source position, or whose module is unresolved, is one record,
exactly as in version 1, and so is an engine frame whose PC is not in
inlined code.

`maximum_frames` and `MAX_FRAMES` (128) count records, not engine frames.
Truncation never splits an engine frame: when all of its records do not fit
in the frame limit or the capacity, capture stops before it and sets the
truncated flag.

The worker reads inlined call stacks from version 2 of the
`kandelo.debug.lines` map ([fork instrumentation](fork-instrumentation.md)).
Version 1 is still served, unchanged, to programs that import it.

The Rust backend imports version 2. It validates the complete packet and
rejects it if a `FRAME_INLINED` record is not followed by a record with the
same function index and PC, if the last record is inlined, or if a record of
an engine frame with inlined functions lacks a source position. It gives one
backtrace frame per engine frame, whose symbols are that frame's functions,
innermost first, as Rust's DWARF backend reports inlined frames on other
targets. Each frame owns its metadata. Symbol lookup uses that owned frame,
not a process-global last-capture cache; bare-address lookup has no owning
module and remains unresolved. Formatting retains named frames when a native
engine omits the PC.

**Link allowance.** `__kandelo_stack_capture_v2` is not in
`libc/glue/kandelo-link-imports.txt` (`linkAllowance: false` in
`abi/program-extensions.json`), as `kandelo.kgpu.v2` was not while v1 was
served beside it: that file is a build input of every package. The Rust
backend names the module itself (`#[link(wasm_import_module =
"kandelo.stack.v2")]`), and wasm-ld accepts an undefined function that
names its import module without an allowance. C code declares the import
the same way, with `import_module` and `import_name` attributes.

## Stack fault version 1

Module `kandelo.stack-fault.v1` supplies `__kandelo_stack_fault_v1`:

```text
(address: pointer, may_catch: i32, reserved: i32) -> i32
```

libc's `__kandelo_stack_overflow` trampoline is the only caller. The SDK's
shadow-stack check (inserted at link time or during preparation; see
[sdk-guide.md](sdk-guide.md#why-an-8-mib-main-thread-stack)) calls that
trampoline when a new `__stack_pointer` would leave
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

## GPU command submission version 1 (retired)

Version 1 of the `kandelo.kgpu` module (`__kandelo_kgpu_v1`, kernel-host
request 604) was the first GPU interface. The Rust GPU switch retired it with
`HOST_ADAPTER_VERSION` 50: it is no longer an implemented extension, so a
program that imports it is refused at admission, naming the import, like
any unknown required version. Request 604 answers `ENOSYS` like any
unassigned request and is never reused. Its header, `<kandelo/kgpu.h>`, is
gone from the sysroot.

## GPU command submission version 2

Module `kandelo.kgpu.v2` supplies `__kandelo_kgpu_v2`:

```text
(arg: pointer, size: i32, op: i32) -> i32
```

`op` selects one of six operations, each with its own argument struct
(`crates/shared/src/kgpu.rs`, generated into `<kandelo/kgpu_v2.h>` by
`cargo xtask program-extensions`, which also checks it for drift); the
[operations](#gpu-command-submission-operations) are listed below. It is
the interface of the Rust GL driver (`crates/kandelo-gl`), which the SDK's
`libEGL` and `libGLESv2` are. v2 is frozen once the Rust GPU branch
merges: a later change is a v3, never a new meaning under this name.

`size` must equal the op's struct size, or the result is `-22`. A
non-negative return is the op's result. An error is a negative errno and
never sets the caller's `errno`. The errors are exactly those the kernel's
v2 path can return (`kgpu_v2::ERRORS`); each names where it comes from:

| errno | meaning |
|---|---|
| `-1` `EPERM` | the context belongs to another process |
| `-2` `ENOENT` | a context destroyed or never created (also a wait parked on a context destroyed meanwhile); a BO handle the DRM file does not hold, or a PRIME file whose BO is gone |
| `-4` `EINTR` | a caught signal ended a call that was waiting: a submit waiting for fences or outbox room, a create waiting out a device restart, or a wait; nothing was committed |
| `-5` `EIO` | the context was lost (a fault, a lost renderer or a device reset) |
| `-7` `E2BIG` | a submission whose record could never fit the outbox |
| `-9` `EBADF` | a BO entry's descriptor is neither a DRM nor a PRIME file |
| `-11` `EAGAIN` | a `KGPU2_SUBMIT_NONBLOCK` submit that would have waited |
| `-12` `ENOMEM` | the kernel could not allocate the call's records |
| `-13` `EACCES` | a CPU BO of another memory group's storage |
| `-14` `EFAULT` | an unusable stream, buffer-table or buffer address |
| `-19` `ENODEV` | no renderer, or a device that stays down |
| `-22` `EINVAL` | an invalid size, op, flag or argument |
| `-24` `EMFILE` | a fence export with the descriptor table full |
| `-28` `ENOSPC` | the kernel's context limit |
| `-62` `ETIME` | a wait whose timeout passed (or a zero-timeout poll of pending work) |
| `-75` `EOVERFLOW` | sequence numbers or a BO's reference count exhausted |
| `-95` `EOPNOTSUPP` | a program outside a memory group |

The driver's answer to each is tested in
`crates/kandelo-gl/src/egl/tests.rs` (`errno_*_maps_to_*`): at context
creation `-28` and `-12` are `EGL_BAD_ALLOC`, `-5` and `-19`
`EGL_CONTEXT_LOST`, and the rest `EGL_BAD_ALLOC`; at a submit every error
loses the context, which the next swap reports as `EGL_CONTEXT_LOST`; each
writes one diagnostic naming the errno. `-4` is re-issued, never reported.

**Why an extension.** The ABI-56 base program surface is frozen, and
adding GPU ioctls to it changes the digest every supported program
carries. A program that links the GL driver imports this instead, so it is
refused on a host that cannot serve it, and every other program keeps its
base identity.

**How the call reaches the kernel.** The process worker, on Node and in
browsers, serves the import by issuing kernel-host request
`extension_requests::KGPU_V2` (605) on the calling thread's own channel.
The kernel stages the argument through that request's descriptor in
`host_abi::EXTENSION_REQUEST_DESCRIPTORS`, so no argument bytes pass
through host code. The request number and descriptor are kernel-host
surface, versioned by `HOST_ADAPTER_VERSION` (50), not by the program
digest.

**Bounded staging.** The descriptor sizes its buffer from `size`. Before
issuing 605, the import answers `-22` unless `op` is 1 to 6 and `size` is
that op's struct size, read from `KGPU2_OP_ARG_SIZES`, which `dump-abi`
generates from `wasm_posix_shared::kgpu` into `host/src/generated/abi.ts`.
The host therefore never stages more than the largest op struct. The
kernel checks the size again.

**Blocking.** A wait parks in the kernel like any other kernel-owned wait.
An op that finds the kernel's 256 KiB submission outbox full commits
nothing and answers `EAGAIN` to the host. The import sets no flag that
forbids the host's blocking retry, so the host re-executes the request once
a drain frees room, and the guest sees only the final answer: the
submission's real sequence number, or `-5` if its context was lost
meanwhile. A caught signal ends that wait with `-4` (the kernel decides,
`ProcessTable::interrupt_host_park`).

**Non-blocking submit.** `KGPU2_SUBMIT_NONBLOCK` (1) in `kgpu2_submit`'s
`flags` makes a submit that would wait (for outbox room, or for another
source's fences on its BOs) answer `-11` at once, having committed
nothing; any other flag bit is `-22`. The kernel decides that this `EAGAIN`
is the caller's answer and reports it to the host as
`wait_completion_wire::FINAL_EAGAIN_ERRNO`, which the host publishes as
`EAGAIN` instead of retrying, so the host keeps no policy of its own about
it. The flag lets a driver issue submits under its lock and re-issue a
refused one without it; `kandelo-gl` does not set it yet (that needs its
flush and every reader of a submission's sequence number moved out of the
locked section; architecture, "Userspace driver").

**The host GPU adapter.** The kernel owns the device, and the adapter only
moves records:

- The kernel calls the `host_kgpu_kick` import when its outbox goes from
  empty to non-empty. The host must not re-enter the kernel inside that
  call.
- From a later kernel entry, the host calls `kernel_kgpu_drain` into a
  buffer of at least `KGPU_OUTBOX_CAPACITY` bytes until it returns 0.
- It delivers the executor's records through `kernel_kgpu_complete`. That
  export returns 0, or a negative errno for a malformed batch, which applies
  no record and loses every context. The records are kernel-executor
  protocol 2 (`KGPU_PROTOCOL_VERSION`, `crates/shared/src/kgpu.rs`). A
  `Retired` arrives once the GPU has completed the work, not when the
  executor issued it, so a wait, and `glFinish` with it, means completion
  (GLES 2.0.25 §5.1). The `Vblank` kind is refused as malformed until
  display records exist.
- After either call, the host drains the kernel's wake events, so freed room
  or a decided wait reaches the guest.
- `kernel_kgpu_attach` says at init whether the host can run an executor, and
  whether it renders. Without a renderer, context creation answers `-19`.
- The kernel starts and stops the host's GPU worker with device notices, and
  `kernel_kgpu_worker_event` tells it when that worker serves or is gone.
- When a GPU worker is gone the kernel resets the device and decides about a
  restart (see [version 2](#gpu-command-submission-version-2)).
  The host says so after closing the worker's session port and
  terminating it. On Node the worker's exit is observed first. In browsers
  `Worker.terminate()` returns before the worker has stopped, but the GPU
  worker never writes guest memory: its readbacks travel on the session
  port and the kernel worker writes them (`docs/architecture.md`, "Readbacks
  travel through the kernel worker"). A worker that outlives `terminate()`
  reaches a closed port, so it cannot write frames the reset has released.
  In one step the
  reset loses every context and unpins every in-flight submission without
  retiring it, so those waits answer `-5`. It also discards the outbox and
  its backlog, and clears the renderer. The host sets the renderer again
  only after a new worker has started. The new executor never knew the old
  contexts, so destroying one sends no record.
- `kernel_device_pinned_frames` counts the group frames that device pins
  still hold.

**Losing a context.** When the executor reports `ContextLost` for a
context, the kernel unpins all of that context's in-flight submissions,
drained or not. The executor never touches a lost context's memory again.
Waits past the context's last retirement answer `-5`, and any later
completion for the context is ignored. Since kernel-executor protocol 2 a
submit retires only when the GPU completes it, so a submit that ran
before a later fault of its context, in the same batch or in one whose
fence had not yet signaled, is covered by the `ContextLost` and a wait on
it answers `-5`; protocol 1 answered success. The seqno-0 `Retired` that answers
a lost context's destroy names no submission, so it is accepted and
changes nothing. A malformed completion batch is different. There the
kernel concludes the adapter is out of step, and nothing promises the
executor has stopped, so drained work stays pinned until it is retired or
the host resets the device.

**The GPU worker.** On Node and in browsers, the kernel worker's
`KgpuHost` (`host/src/kgpu/kgpu-host.ts`) starts a disposable GPU worker
(`host/src/kgpu/gpu-worker.ts`) on the first kick. That worker runs the Rust
executor (`kandelo_gpu_executor32.wasm`, `crates/gpu-executor`) over one
WebGL 2 context. Records cross a 64 KiB shared byte ring in each direction
(`host/src/device-worker/ring.ts`), with payload-free `MessagePort`
doorbells and, from the GPU worker, readbacks. Neither worker blocks on
the other. The GPU worker copies each
submit's stream bytes from the group's shared backing into executor memory
once, before the executor reads them. It never writes guest memory: it
posts each readback on the session port, and `KgpuHost` writes it where the
kernel says (`kernel_kgpu_readback`). A completion's `aux` counts the readbacks
posted before it, and the kernel holds it back until those have come in. When the worker exits, errors, reports a
fault (including the loss of its WebGL context) or breaks the protocol, the
host terminates it, and only after
termination completes does it tell the kernel, which resets the device. The
kernel also stops the worker when the group backing it was given ends: records
name offsets into the current backing, which that worker cannot see. The
kernel then decides whether the device restarts (ruling G6; see
[version 2](#gpu-command-submission-version-2), "Loss and restart"): after
at most three resets in 60 s the host starts a new worker 100 ms later,
and past that the device stays down until the embedder's
`BrowserKernel.restartGpu()` or `NodeKernelHost.restartGpu()`. The
executor's memory has a
16 MiB ceiling. `host/src/kgpu/protocol.ts` gives the arithmetic, and
`runtime-memory-profile.ts` budgets it.

**Status.** `kandelo.kgpu.v2` is in the implemented-extension and
grouped-worker lists (Rust and TypeScript).
Every op from a program outside a memory group answers `-95`. A renderer
exists only where the embedder provides one. In browsers that needs
`BrowserKernelOptions.gpuExecutorUrl` and `OffscreenCanvas`.
`apps/browser-demos/test/kgpu-clear.spec.ts` runs `programs/kgpu-clear.c`
(a clear and a 4x4 readback) through that path in Playwright's Chromium,
Firefox and WebKit builds; native iOS Safari is unverified. On Node it needs
`NodeKernelHostOptions.kgpuWebGL2Factory`, a module whose
`createWebGL2Context()` returns `{ gl, canvas }`, since Node has no WebGL 2.
Without a renderer, context creation answers `-19`. The device addresses
group memory only while the machine has a single memory-group backing,
because records name backing offsets, not groups.

### GPU command submission operations

| op | name | struct | bytes |
|---|---|---|---|
| 1 | `KGPU2_OP_CONTEXT_CREATE` | `kgpu2_context_create { flags, context /*out*/ }` | 8 |
| 2 | `KGPU2_OP_CONTEXT_DESTROY` | `kgpu2_context_destroy { context, pad }` | 8 |
| 3 | `KGPU2_OP_SUBMIT` | `kgpu2_submit { context, flags, stream_addr, stream_len, buffer_count, buffers_addr, seqno /*out*/ }`; `buffers_addr` names `kgpu2_buffer` entries | 40 |
| 4 | `KGPU2_OP_WAIT` | `kgpu2_wait { context, flags, seqno, timeout_ns }` | 24 |
| 5 | `KGPU2_OP_CONTEXT_STATUS` | `kgpu2_context_status { context, flags, status /*out*/, reset /*out*/ }` | 16 |
| 6 | `KGPU2_OP_FENCE_EXPORT` | `kgpu2_fence_export { context, flags, seqno, fd /*out*/, pad }` | 24 |

- **Buffer entries.** `kgpu2_buffer { addr: u64, len: u32, access: u32,
  fd: i32, handle: u32 }` is 24 bytes. A memory entry has `fd` -1 and
  `handle` 0; any other value there is `-22`. A BO entry has
  `access & KGPU_ACCESS_BO` (4), `addr` 0 and `len` 0, and names the BO by
  a DRM fd with its GEM handle, or by a PRIME fd with `handle` 0, and
  must carry READ and/or WRITE (`-22` otherwise). A descriptor that is
  neither a DRM nor a PRIME file is `-9`; a handle the file does not
  hold, or a PRIME file whose BO is gone, `-2`; a CPU BO without memory
  group storage `-22`; a CPU BO of another
  group's storage `-13`. A submission whose BOs carry pending fences of
  another source waits for them before it commits, interruptibly (`-4`),
  or answers `-11` with `KGPU2_SUBMIT_NONBLOCK` (`docs/architecture.md`
  "kgpu buffer objects").
- **Fence export** (ruling G8) installs a close-on-exec `sync_file` for
  submission `seqno` of the caller's own context and writes its
  descriptor to `fd`. Its fence is pending until that submission retires,
  which the executor reports only once the GPU has completed it, then
  signals with no error; a context loss or device reset fails it with
  `-5`. A seqno at or below the context's last retired one (and 0, which
  names no work) gives an already signaled fence; a later seqno of a
  context already lost gives a fence failed with `-5`. A seqno never
  assigned, or one above every submission of the context still in flight
  (which the context will never reach), is `-22`, as is a nonzero
  `flags` or `pad`. The test is the context's own retirement, not whose
  submission the seqno was: another context's seqno at or below this
  context's last retired one gives a signaled fence, and one between
  that and this context's last in-flight submission a pending one; a context destroyed or never
  created is `-2`, another process's `-1`. Every export of one pending
  point shares one kernel fence, so their merge is that fence. The fence's
  driver is `kgpu` and its timeline `kgpu-<context>`
  (`SYNC_IOC_FILE_INFO`). It never blocks and queues nothing for the GPU.
  The driver's `EGL_ANDROID_native_fence_sync` exports through it.
- **Context status** answers from what the kernel stored, with no GPU
  work. `status` is 0 for a live context, else the negative errno it was
  lost with: the executor's own (`-71` a refused call, `-12` out of GPU
  memory, `-95` a renderer below the driver's limits), or `-5` for a lost
  renderer or a device reset. `reset` is the reset class:
  `KGPU_RESET_NONE` (0) while live, `KGPU_RESET_GUILTY` (1) for a fault of
  the context's own work, `KGPU_RESET_UNKNOWN` (3) for `-5`.
  `KGPU_RESET_INNOCENT` (2) is defined but never produced: one context's
  fault changes no other context. A context keeps its first loss's
  status: a later reset does not overwrite a fault the executor already
  reported. A context destroyed or never created answers `-2`, another
  process's `-1`, and a nonzero `flags` `-22`.

**Link allowance.** `__kandelo_kgpu_v2` is in
`libc/glue/kandelo-link-imports.txt` (`linkAllowance: true` in
`abi/program-extensions.json`), and v1's import is not. The Rust driver
also names the import's module itself
(`#[link(wasm_import_module = "kandelo.kgpu.v2")]`), and C code including
`kgpu_v2.h` gets the same through its `import_module` attribute.

**Loss and restart (ruling G6).** After a device reset the kernel starts a
new GPU worker 100 ms later if this is at most
the third reset in the trailing 60 s of host monotonic time
(`RESTART_LIMIT`, `RESTART_WINDOW_NS` in `crates/runtime-core/src/dri/kgpu`),
else the device stays down. Once the worker serves, the kernel replays the
device state to it: every live kgpu BO is created again with zeroed contents, as VRAM is
lost in a Linux GPU reset, then the current display state is applied.
Contexts are not replayed: every context of the dead executor is lost, and
a guest that wants one again creates it. That waits for the restart, and
answers `-19` if the device stays down. `BrowserKernel.restartGpu()` and `NodeKernelHost.restartGpu()` are
the manual restart for a device the kernel kept down.

**Guest robustness.** The driver reports a reset through
`GL_EXT_robustness` and `EGL_EXT_create_context_robustness`. When a kgpu
call answers `-5`, it asks the context's status once and writes
`kandelo-gl: <call>: GPU context lost: <errno name> (<meaning>)`. With
`EGL_LOSE_CONTEXT_ON_RESET_EXT`, `glGetGraphicsResetStatusEXT` reports the
reset once (`GL_GUILTY_CONTEXT_RESET_EXT` or
`GL_UNKNOWN_CONTEXT_RESET_EXT`), then `GL_NO_ERROR`; it answers from the
driver's model, with no kgpu call, so it learns of a loss only at the next
kgpu call the driver already makes (a submit, a wait or a flush poll).
With the default `EGL_NO_RESET_NOTIFICATION_EXT` it always answers
`GL_NO_ERROR`, though the context is lost all the same.
`GL_KHR_robustness` is listed beside it for ES 2.0 contexts (Rust GPU
slice 7, Open decision 2): wlroots detects a GPU reset only through
`glGetGraphicsResetStatusKHR`, which it loads once
`GL_RESET_NOTIFICATION_STRATEGY_KHR` answers
`GL_LOSE_CONTEXT_ON_RESET_KHR` (the EXT tokens' values). The KHR entry
points are the EXT ones' behavior under KHR names
(`glGetGraphicsResetStatusKHR`, `glReadnPixelsKHR`, `glGetnUniformfvKHR`,
`glGetnUniformivKHR`); `glGetnUniformuivKHR` is not defined, since the
extension removes it without ES 3.0. A context created with
`EGL_LOSE_CONTEXT_ON_RESET` now reports `GL_CONTEXT_LOST_KHR` from the
call that lost it and from every later call but `glGetError` and the
reset status query; such calls have no other effect. A context with
`EGL_NO_RESET_NOTIFICATION` reports nothing, as before.

**Status.** Served on Node and in browsers, and in the
implemented-extension and grouped-worker lists. v2 is frozen when the Rust
GPU branch merges: any later change is a new version. Its wire
contract (op numbers, argument struct sizes and field offsets, buffer
access bits and reset classes) is recorded as the kgpu2 entry's `wire` map
in `abi/program-extensions.json`, generated from
`wasm_posix_shared::kgpu`. A change to any of them fails
`cargo xtask program-extensions --check` until the record is regenerated,
so it shows in review as the ABI change it is. The record is not a
program-digest input.

See [optional source-line maps](fork-instrumentation.md#optional-source-line-maps)
and the [Rust debugging workflow](rust-target.md#source-diagnostics-and-backtraces).

## Memory groups version 1

Module `kandelo.memgroup.v1` supplies `__kandelo_memgroup_v1`:

```text
(arg: pointer, size: i32, op: i32) -> i32
```

A program uses it to create a [memory group](shared-memory-groups.md), open
one, select one for its next `exec`, read one's attributes and counts, or stop
one. The kernel owns groups: it creates them, charges each against the
machine's budget, checks who may join, and decides at every `exec` and spawn
whether the new image runs in a group. `<kandelo/memgroup.h>` declares the
import, the op numbers and the records. It is generated from
`crates/shared/src/memgroup.rs`, which the kernel and the `kandelo-memgroup`
utility also use.

Each op takes one record, and `size` must be exactly that record's size. A
non-negative return is the op's result. An error is a negative errno and does
not set the caller's `errno`.

| Op | Record | Result |
|---|---|---|
| `MEMGROUP_OP_CREATE` | `struct memgroup_create`: memory budget in bytes, process and task quotas, `MEMGROUP_GPU`, mode, optional name, `MEMGROUP_CLOEXEC`, and the option `MEMGROUP_JOIN_EXISTING` | A group descriptor carrying every right, or for a group joined with `MEMGROUP_JOIN_EXISTING` the rights its mode grants the caller |
| `MEMGROUP_OP_OPEN` | `struct memgroup_open`: a name, or an id when the name is empty; the rights wanted; `MEMGROUP_CLOEXEC` | A group descriptor carrying those rights |
| `MEMGROUP_OP_SET_EXEC` | `struct memgroup_set_exec`: a descriptor with the join right, or `MEMGROUP_NO_FD` to clear | 0 |
| `MEMGROUP_OP_STAT` | `struct memgroup_stat`: a descriptor with the read right, or `MEMGROUP_NO_FD` for the caller's own group | 0, and the record filled in |
| `MEMGROUP_OP_KILL` | `struct memgroup_kill`: a descriptor with the admin right | 0 |

**Sizes are bytes.** A budget is stated and reported in bytes. The kernel
rounds a requested budget up to its allocation granule (64 KiB on the
WebAssembly hosts) and reserves the rounded size, which `STAT` reports. A
budget of zero, or one below 128 KiB or above 4 GiB, is `EINVAL`. A budget
the machine cannot hold is `ENOMEM`; it is never reduced to fit.

**Create or join.** A name is unique among live groups, and `CREATE` of a
name in use is `EEXIST`. With `MEMGROUP_JOIN_EXISTING` in `options`, `CREATE`
instead opens the live group of that name, as `open(O_CREAT)` without
`O_EXCL` opens an existing file: the caller gets the rights the group's mode
grants it, which must include the join right (`EACCES` otherwise), and the
group's attributes are not compared with the request and do not change. The
option needs a name. It makes "create the group unless it is there" one
kernel decision, for groups that several launchers may each be the first to
need.

**Attributes are fixed at creation.** A group's budget is the declared
maximum of the shared memory behind it, which cannot change once that memory
exists. Quotas, the GPU attribute, the owner and the mode are fixed with it.

**Descriptors.** A group descriptor is an open file description. `close`,
`dup`, `fcntl(F_GETFD/F_SETFD)`, `fstat` (the group's owner and mode) and
`SCM_RIGHTS` work on it, and `fork` and `exec` inherit it subject to
`FD_CLOEXEC`. `read` fails with `EINVAL`, `lseek` with `ESPIPE` and `ioctl`
with `ENOTTY`. A descriptor carries the rights its opener was granted, so
passing a descriptor to another process passes those rights. That is the
delegation mechanism.

**Permissions.** A group has an owner uid, an owner gid and a mode, set from
its creator's effective ids. `OPEN` checks the requested rights against the
owner, group or other bits exactly as a file open does, with the caller's
effective uid, effective gid and supplementary groups. Effective uid 0 is
granted every right. The mode's `x` bit is the join right, `r` is the read
right and `w` is the admin right. The default mode in `kandelo-memgroup` is
`0700`: the owner only. The check happens when a process joins. Members can
read and write each other's memory from then on, whatever their ids become.

**The exec memory group.** `SET_EXEC` records a group on the calling process.
The process's next successful `exec` starts its new image in that group and
clears the record. A failed `exec` keeps it. `fork` and `posix_spawn`
children inherit it, so a `posix_spawn` child is created in the group. A
member cannot select a different group: `SET_EXEC` answers `EBUSY`, because
no `exec` in this version moves a process between groups.

**What `exec` answers.** A program runs in a group only through its grouped
build (a package's `shared_memory_from` output).

| Situation | Result |
|---|---|
| The process asked for a group and the program has a grouped build | The program runs in that group |
| The process asked for a group and the program has none | `ENOEXEC` |
| A member starts a program that has a grouped build | The program runs in the member's group |
| A member starts a program that has none | The program runs as an ordinary process, outside the group |
| The group is stopping | `EBUSY` |
| The group is at its process or task quota | `EAGAIN` |
| A grouped build is stale or does not match its program | `ENOEXEC` |

These are decided before the old image is given up, so a refused `exec`
returns to its caller. Only a missing grouped build makes a member's program
ordinary. A full or stopping group never does, so which backend a program
gets does not depend on how busy the group is. Set-user-ID and set-group-ID
bits are ignored when the new image runs in a group.

**Lifetime.** A group lives while it has a member, an open descriptor, or a
process whose exec memory group names it. When the last of those goes the
kernel seals the group and frees its name. When nothing owns its memory any
more the kernel drops the memory, removes the group and returns its budget
to the machine. `KILL` seals a group and sends `SIGKILL` to every member;
the same rule then removes it.

**Errors.**

| Value | Meaning |
|---:|---|
| `-1` | The operation is not permitted |
| `-2` | No such group |
| `-9` | The descriptor is not open |
| `-11` | The group is at a quota |
| `-12` | The machine's group memory or group count is exhausted |
| `-13` | The group's mode, or the descriptor's rights, do not allow it |
| `-14` | The record is not readable and writable |
| `-16` | The group is stopping; or a member asked for a different group; or another group has the GPU |
| `-17` | A live group already has that name |
| `-22` | A bad op, size, flag, name or attribute; or a descriptor that is not a group's |
| `-24` | The process has too many open files |
| `-95` | This machine has no memory groups |

**Why an extension.** Memory groups are a Kandelo addition to POSIX, and the
supported base program surface is frozen. Only a program that manages groups
imports this, so a host that cannot serve it refuses that program instead of
failing at first use, and every other program keeps its base identity.

**How the call reaches the kernel.** The process worker serves the import by
issuing kernel-host request `extension_requests::MEMGROUP_V1` (607) on the
calling thread's own channel. The kernel stages the record through that
request's descriptor in `host_abi::EXTENSION_REQUEST_DESCRIPTORS`. The
worker answers `-22` itself for an op or size that is not in the generated
table, which bounds what it stages; the kernel checks again. The request
number and descriptor are kernel-host surface, versioned by
`HOST_ADAPTER_VERSION`, not by the program digest.

**Read-only views.** The kernel renders the same ledger under procfs:

| Path | Content |
|---|---|
| `/proc/kandelo/memgroups/machine` | The machine's total and reserved group memory in bytes, the number of groups and the limit |
| `/proc/kandelo/memgroups/<id>/status` | One group's name, owner, mode, attributes, state, budget, allocation and counts |
| `/proc/kandelo/memgroups/<id>/procs` | One member pid per line; needs the read right |
| `/proc/<pid>/memgroup` | The group of that process's image, and its exec memory group |

The wire contract (op numbers, record sizes and field offsets, flags and
rights) is recorded under `wire` in `abi/program-extensions.json`. A change to
it fails `cargo xtask program-extensions --check` until the record is
regenerated, so it shows in review as the ABI change it is.

## Side module mapping version 1

An executable that can open a named side module declares
`kandelo.loader.v1.__kandelo_map_module_v1`. Its arguments are a pointer
to a request in process memory, a byte length and an action. Its result
is an i32. Four pointer-width words form each request; actions 1 to 6
are defined.

| Action | Request words | Result |
| --- | --- | --- |
| Inspect (1) | Module bytes, byte count, response buffer, capacity | Encoded byte count or negative error |
| Map (2) | Module bytes, byte count, guest mapping record, table high-water mark | Staged mapping token or negative error |
| Advance (3) | Token and three output words | Positive table slot to call, zero when finished, or negative error |
| Retire (4) | Guest mapping record and three reserved words | Zero on retirement or negative error |
| Reason (5) | Buffer, capacity, two reserved words | Copied length, or zero when no refusal is pending |
| TLS base (6) | Guest mapping record and three words; the second receives the base | Zero, or `-ENOENT` when the calling thread has no block for the module |

A negative result is a negated errno. `ENOEXEC` means the module is
not a Kandelo side module for the program's pointer width.
`EOPNOTSUPP` means the program cannot map modules: it can start threads
but lacks the instrumenter's table barriers
([fork instrumentation](fork-instrumentation.md#fork-sinks-and-compiler-facts)).
Libc's `dlerror()` names both causes.

Inspection returns the module's needed names, import rows and symbol
index in one transfer. Libc selects providers and builds a binding
vector before calling Map. The stable record contains addresses for
the binding and dependency vectors, their counts and the nonzero
mapping generation. Libc calls initializer slots from Wasm. Advance
returns the memory and table bases and tracks the table high-water
mark across Workers. Retire releases the process-selected mapping
after libc has applied its lifetime rules and called finalizers.

Reason copies the host's account of why it refused this Worker's last
Map or Advance (a grouped process's missing variant, a variant naming
other bytes, a link on the variant's path) into the buffer, and clears
it. The text is truncated at a UTF-8 boundary to capacity minus one and
always NUL-terminated; the result counts the bytes before the NUL. The
host clears a pending reason at the next Map, so a reason never outlives
the refusal it explains. Libc's `dlerror` uses it when it is nonempty and
appends the library's path when the reason does not name it.

TLS base answers the calling thread's thread-local block for a mapped
module: the base the loader gave this thread (in a fork child, the
forking thread's). `dlsym` of a thread-local symbol adds the symbol's
offset to it, so each thread names its own object, as POSIX requires.

Both actions are additive within ABI 56. An older host answers either
with `-EINVAL`; libc then keeps its generic "side module mapping failed"
message, and `dlsym` of a thread-local symbol fails with "no thread-local
block for symbol".

The extension preserves the base program ABI. The runtime still
recognizes artifacts using the ABI-56 host loader imports. SDK links
refuse those imports in new executables. Artifacts may declare one
loader interface. The host rejects mixed interfaces before execution.

New links use [version 3](#side-module-mapping-version-3); the SDK
linker allowance no longer offers version 1 or 2. The host keeps serving
version 1 for programs already built with it. **Removal condition:**
remove version 1 once no supported package artifact imports
`kandelo.loader.v1`.

## Side module mapping version 2

An executable that can open a named side module declares
`kandelo.loader.v2.__kandelo_map_module_v2`. It has version 1's
signature, actions 1 to 6, request words, results and errors. Three
things differ.

**Executable symbols come from the dynamic symbol index only.** The SDK
links every loader-capable executable with
`--kandelo-table-bound-dynsym`, so the symbols `-rdynamic` selects have
rows in the program's dynamic symbol index (table slot or address) and
no Wasm exports. The host binds a side module import that the
executable provides to the function in that row's table slot. It never
looks an executable symbol up by export name. Version 1 binds by export
name, including in a fork child, so its programs keep their exports.

**Inspect rows name their import module.** A version 1 row is the
binding kind (`u32`), then the name (`u32` length plus one, bytes,
NUL). A version 2 row is the kind, the import module in the same
length-prefixed form, then the name. Rows cover `env` functions,
`GOT.func` and `GOT.mem` as in version 1, plus function imports from any
module that is neither `env`, `GOT.*` nor a `kandelo.*` extension; the
host supplies the extension modules itself. Those provided-module rows
always bind directly (`loader_v2::program_binding`).

**Libraries can declare the import modules they provide.** The dynamic
symbol index (custom section `kandelo.dynsym.v1`, and the copy the
executable's lookup object reads) has two formats. Both have a 16-byte
header (magic, total byte size, row count, fourth word) and 16-byte
rows. In `KDS1` the fourth word is zero. In `KDS2` it is the byte
offset, inside the index and after the rows, of a provided-module list:
a `u32` count, then that many NUL-terminated names. Each name is an
import module that is neither `env`, `GOT.*` nor `kandelo.*`. wasm-ld
writes `KDS2` only for a link given
`--kandelo-provide-import-module=<name>`, and refuses that flag on a
link that writes no index. Every other link writes `KDS1`, which a
version 1 libc still reads. `loader_v2::INDEX_*` holds the layout
constants; libc reads them from the generated
`libc/glue/kandelo-loader-wire.h`.

Libc resolves an `env` row as before: the executable, then
`RTLD_GLOBAL` modules, then the module's own dependency scope. A row
from another module `M` is searched in the same order, but libc only
considers modules whose index lists `M`. An unresolved strong row fails
`dlopen()` with `unresolved side module binding: M.name: <library>`,
where `<library>` is the path of the module that needed it. `dlsym()`
ignores provided-module lists.

N-API is the first provided module. Node's headers declare N-API
functions in the `napi` import module, and the `spidermonkey-node`
executable links with `--kandelo-provide-import-module=napi`, so an
addon built with stock headers by node-gyp loads unchanged.

A program imports exactly one loader version. Native admission and the
host refuse an artifact that imports two versions, or any with the
ABI-56 host loader imports. The host answers `-EINVAL` to a request
through a version the program did not import.

**Removal condition:** remove version 2 once no supported package artifact
imports `kandelo.loader.v2`.

## Side module mapping version 3

An executable that can open a named side module declares
`kandelo.loader.v3.__kandelo_map_module_v3`. It has version 2's
signature, actions, rows and index formats. Three things differ.

**A library the host already compiled is mapped without its bytes.** The
kernel gives each content of a file a version, a number it never uses
again for other content. `fcntl(fd, F_KANDELO_FILE_VERSION)` (command
0x4b01) answers it for an open file, or 0 when the file has none to give:
one that not everyone may read, or one in a host directory that has just
changed. The host keeps one
compiled module per version and gives a new process those it holds, so
libc asks for the version before it reads the file.

| Action | Request words | Result |
| --- | --- | --- |
| Inspect version (7) | Version, response buffer, capacity, zero | Inspect's encoded byte count, with the buffer filled when it fits, or `-ENOENT` when this Worker holds no such module |
| Map version (8) | Version, zero, guest mapping record, table high-water mark | As Map |
| Name version (9) | Version, path, path length, zero | Zero, or a negative error; libc ignores both |

After `-ENOENT` libc reads the file and uses Inspect and Map. If the version
is still the same after the read, it calls Name version, so that later
programs receive the module. The path must be absolute. The host does not
trust the claim: the kernel worker reads the file at that path itself and
takes the module only if it was compiled from the same bytes. A host may
answer every Inspect version with `-ENOENT`; programs then only lose the
sharing.

In a memory group the module of a version is the library's admitted
translation. It keeps the library's import rows and symbol index, so the
answers are the same. Name version then only names the file: the kernel
worker finds and compiles its translation itself.

**libc runs constructors itself.** Advance takes a flag in its second word.
With 1, it finishes the mapping without the module's constructors. A
library lists them in its symbol index as `__wasm_call_ctors`, and libc
calls that slot when the host is done with the module. A constructor
may therefore start threads and fork. For the libraries a program was linked
against, libc calls the constructors after all libraries and the program are
bound, so a constructor can use a function or variable that the program
defines for the library. The host still runs the constructors of a library
without that row, as in version 2: until December 2026 only table-bound
libraries had it.

**Side module functions bind through table slots too.** The host binds a
row that a side module provides to its Wasm export when there is one, and
otherwise to the function in the row's table slot. wasm-ld writes a library
without exports for its indexed symbols when given
`--kandelo-table-bound-dynsym` with `-shared`. Programs on version 1 or 2
cannot load such a library.

### Programs linked against libraries

A program linked against shared libraries imports version 3 and nothing from
its libraries. wasm-ld writes a `kandelo_dynlink` data segment, which libc
reads and fills in before any library or program constructor runs:
`__wasm_call_ctors` calls libc's `__kandelo_start_libraries` before the first
constructor whose priority is above 100. All words are
little-endian `u32` unless noted; offsets count from the segment's start.

| Part | Content |
| --- | --- |
| Header | Magic `KDL1`, segment size, library count, symbol count, run path offset or 0, copy table offset or 0 |
| Library names | One name offset for each library, in link order |
| Symbols, 8-byte aligned | Name offset, kind (1 function, 2 data), `u64` address |
| Text | NUL-terminated names, then the run path's directories joined with `:` |
| Copy table, 8-byte aligned | Count, zero, then rows: name offset, size, `u64` address |

libc stores each symbol's address in its row: a function's table slot or a
variable's address. The program calls a library function through a stub that
loads the row and calls that slot. It reads other addresses from Wasm globals,
which the exported `__kandelo_set_got` loads from the rows in every instance,
so each thread calls it once. `__wasm_apply_data_relocs` stores the addresses
in the program's initialized data, once per process.

Code compiled without `-fPIC` has fixed addresses in it, so the program itself
defines each library variable or function whose address such code uses. The
libraries use the program's definition, because the loader searches the program
first. A function is a stub that calls the library's. A variable is a copy:
libc fills each copy table row's address with the library's initial value,
after that library's relocations and before any constructor. ELF systems do the
same with canonical PLT entries and copy relocations.

The custom section `kandelo.dynlink` repeats the library names, each
NUL-terminated, for hosts and tools. The kernel worker uses it to compile the
libraries before the program starts. In a library, the custom section
`kandelo.soname` holds the name that programs record for it, and
`kandelo.link-default` holds `shared` or `static`: how wasm-ld links programs
against it unless they choose. A program cannot be linked against a shared
object without that section. `kandelo.dynsym-sizes` holds one `u32` for each row
of the library's symbol index: the size of a variable that a program may copy,
else 0.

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

## Syscall submit version 1

Module `kandelo.syscall-submit.v1` supplies `__kandelo_syscall_submit_v1`:

```text
(channel: pointer, flags: i32, reserved: i32) -> i32
```

The program writes a request into its syscall channel exactly as for the
channel path (number, arguments, request flags and any marshalled record)
and calls the import. A return of 0 means the channel holds the result,
as if the program had published `PENDING` and waited itself; the program
then reads the result, stores `IDLE` and delivers signals as before.
Version 1 defines no flags: a nonzero `flags` or `reserved` returns `-22`
without touching the channel. The import does not return when the host
retires the calling thread (exec, exit or teardown); the call traps
instead.

How the request reaches the kernel is the host's decision, not the
program's. The kernel carries a small Wasm module (`crates/syscall-submit`)
built twice, for memory32 and memory64 programs; the host instantiates the
one of the program's width on the program's memory and passes the program
one of its exports. That export runs an
eligible call in the Worker's [in-thread kernel](in-thread-kernel.md) when
the kernel has one, and otherwise publishes the request and waits on the
channel, bounding each wait with a heap safepoint on engines that need one
(see "JavaScriptCore garbage collection and blocked workers" in
`docs/browser-support.md`). It never calls program code, so a fork from a
signal handler sees an ordinary leaf import. Grouped address spaces get the
same behavior from a JavaScript implementation, and the Wasmtime runner
(`crates/host-native`), which runs memory32 programs, links the memory32
module itself.

Programs built with an SDK from before version 2 import this version;
current builds import version 2. Existing ABI-56 programs, and Go programs
built before the Go runtime imported either version, keep their own
channel wait and their original admission.

## Syscall submit version 2

Module `kandelo.syscall-submit.v2` supplies `__kandelo_syscall_submit_v2`,
with version 1's signature, flags and transport. The host gives both
imports the same submit-module export.

What version 2 changes is how a program ends a caught signal handler. A
version 1 program calls `rt_sigreturn` with no arguments, then decides
from the delivered action's flags and its own list of calls whether
`SA_RESTART` applies, and restores the pre-handler mask with
`sigprocmask`. A version 2 program leaves both to the kernel. Its
`rt_sigreturn` says how the handler ended:

```text
rt_sigreturn(ending, nr, a1, a2, a4_nonzero) -> 0 or 1
```

| `ending` | Value | Meaning |
|---|---|---|
| `SIGRETURN_RETURNED` | 1 | The handler returned. The signal arrived after a call that did not complete with `EINTR`. |
| `SIGRETURN_INTERRUPTED` | 3 | The handler returned, and the call it interrupted completed with `EINTR`. `nr`, `a1`, `a2` and `a4_nonzero` are that call's number, first and second arguments, and whether its fourth argument was nonzero. |
| `SIGRETURN_ABANDONED` | 2 | The handler left by `longjmp`, `siglongjmp` or an exception. |

For a returning handler the kernel restores the mask it recorded when it
delivered the signal. If the handler interrupted a mask-swapping wait
(`ppoll`, `pselect`, `sigsuspend`, `pause`) that is not restarting, the
wait is over, and the kernel restores the mask the wait replaced. For
`SIGRETURN_INTERRUPTED` it returns 1 (`SIGRETURN_RESTART`) when the
delivered action has `SA_RESTART`, the operation did not suppress it (a
timed wait, or a socket with `SO_RCVTIMEO` or `SO_SNDTIMEO`), and the call
is one that restarts (`crates/runtime-core/src/syscall_restart.rs`). The
program then submits the same request again; a restarted `ppoll` carries
the time it has left. Before reporting an interrupted cancellation point,
libc checks for a pending cancellation the request would act on; if there
is one it reports `SIGRETURN_RETURNED`, so the request ends with `EINTR`
and its cancellation check runs.

An abandoned handler keeps the handler's mask, as on Linux, where such an exit
skips `rt_sigreturn`; `siglongjmp` then installs the mask its
jump buffer saved. A mask-swapping wait the abandoned handler interrupted
is discarded without exposing the mask it replaced.

The kernel tells the two protocols apart by `ending`: version 1's zero
argument keeps version 1's behavior. A program that follows version 2
imports it so that a host without version 2 refuses the program at
instantiation, instead of running it on a kernel that would leave every
handler's mask in place.

The SDK adds this import to memory32 and memory64 programs that link the
syscall glue, and the Go runtime (`sdk/go/patches`) imports it as well;
their syscalls all travel through it. Those builds require a host that
declares this extension. The next program ABI removes version 1
(see "Required changes for the next program ABI" in
[ABI versioning](abi-versioning.md)).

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

## Fork continuation tables version 1

Module `kandelo.fork-tables.v1` lets a fork-instrumented module import no
tables. ABI-56 fork instrumentation imports two: the resume table
`env.__wpk_fork_resume_table` (funcref) and the Wasm-GC transit table
`env.__wpk_fork_ref_gc_transit` (anyref). Imported tables take the lowest
table indices, so the program's own function table moved from index 0 to 2.
Some engines compile `call_indirect` through a nonzero table much more
slowly; Chromium's baseline tier made every C function-pointer call in an
instrumented program pay for it. With this interface the program's
function table keeps its index.

| Import | Signature | Meaning |
|---|---|---|
| `__kandelo_fork_resume_peek_v1` | `(i32) -> i32` | Slot of the next replay frame's resume thunk, or 0 |
| `__kandelo_fork_gc_transit_get_v1` | `(i32) -> anyref` | Read one Wasm-GC transit slot |
| `__kandelo_fork_gc_transit_set_v1` | `(i32, anyref) -> ()` | Write one Wasm-GC transit slot |

The peek's argument is a diagnostic type index, as for the ABI-56
`env.__wpk_fork_resume_peek`. A module importing the peek must export one
32-bit funcref table named `__kandelo_fork_resume_table_v1` with no
maximum. The returned slot indexes that table. The host grows it and keeps
every slot identical to the process-wide resume table, so a slot names the
same thunk in every main and side module of the Worker. The host may leave
a slot empty until the peek first returns it. A thunk may belong
to another module because replay can resume a side module's frame from the
main program's transport, and the reverse. A module imports only the
functions it calls: one without Wasm-GC state has no transit imports.

The transit accessors read and write the same host-owned slots that ABI-56
modules import as a table. The host's fixed provider module exports both the
table and the accessors, so a GC reference never crosses the JavaScript
boundary in either form. Slot contents and their transaction lifetime are
unchanged.

The instrumenter emits this form for every module it instruments. Existing
ABI-56 artifacts keep their `env` tables and run unchanged; neither the base
snapshot nor the program digest changes. Admission refuses a module that
mixes the `env` resume table, peek or transit table with this interface,
imports an unknown name or signature, or imports the peek without the
exported table. A host without the interface refuses the module before
instantiation.

## Fork resume version 1

Module `kandelo.fork-resume.v1` declares a program whose saved fork frames
are resumed by code the host generates, not by replay code compiled into
the program (`wasm-fork-instrument --resume on-demand`, the default; see
[on-demand resume](fork-instrumentation.md#on-demand-resume)).
The program saves its frames as a replay program does, but never reads them
back, so it imports its frame storage from this module and none of the
replay imports. The pointer is i32 for memory32 and i64 for memory64; a
wide program's frame nodes hold 64-bit links, so its payload starts 32 bytes
into the node instead of 24.

| Import | Signature | Meaning |
|---|---|---|
| `__kandelo_fork_frame_reserve_v1` | `(size: pointer) -> pointer` | Reserve a frame payload of the given size in the current fork capture; 0 means frame storage is exhausted. Bit 0 set means the payload took the room the host keeps for the last frame, and the frame must resume in place |
| `__kandelo_fork_frame_commit_v1` | `(payload: pointer) -> ()` | Commit the frame reserved at the payload address |
| `__kandelo_fork_resume_in_place_v1` | `() -> ()` | After committing a frame whose reservation had bit 0 set, or a fork sink's frame: end the capture (as a failed fork when storage ran out, by forking at a sink) and store the entry of the continuation that resumes the committed frames, this one outermost, in slot 0 of `__kandelo_fork_resume_in_place` |
| `__kandelo_continuation_sites_v1` | `(sites: pointer, count: i32) -> i32` | Only in a program that links the SDK's guest-local continuations and was built before [`kandelo.continuation-resume.v2`](#continuation-resume-version-2), which replaced it. `sites` holds `count` pairs of little-endian u32, the activation and call ordinals of saved frames. Append one resume function per pair, in order, to the table `__kandelo_continuation_sites` and return the first slot |

The reserve and commit functions mean what `env.__wpk_fork_frame_reserve`
and `env.__wpk_fork_frame_commit` mean for a replay program, except for
bit 0. The host keeps room for that last frame in every capture, so every
module importing this interface must import the resume-in-place function.
A fork sink, a function whose fork child never returns to its caller,
calls it after committing its own frame instead of continuing the unwind,
as a replay program calls `env.__wpk_fork_boundary`. The frame calls the
stored entry, whose type is `() -> R` for its function's results `R`, and
returns its results; the fork returns its result, `-ENOMEM` when storage
ran out
([on-demand resume](fork-instrumentation.md#on-demand-resume)).
A program with sinks lists them in `kandelo.wpk_fork.boundaries`, as a
replay program does, but has no `wpk_fork_resume_sink` entry, so each
record's sink entry case is `0xffffffff`.
A module importing this interface must also:

- export a 32-bit funcref table named `__kandelo_fork_resume_in_place`
  with at least one slot;
- carry the on-demand bit `WPK_FORK_CAP_ON_DEMAND_RESUME` in its
  `kandelo.wpk_fork.capabilities` section, which no other program may claim;
- carry exactly one `kandelo.wpk_fork.resume_map` section, in version 6 of
  the format `WPK_FORK_RESUME_MAP_SECTION` describes in `crates/program-abi`,
  or a later version that it
  [declares](#resume-map-version-1). It names
  the program's three memory accessors, through which the generated code
  reaches program memory;
- carry exactly one `kandelo.wpk_fork.resume_header` section, in the format
  `WPK_FORK_RESUME_HEADER_VERSION` describes, with the largest payload of
  any map entry. The host reads it to size frame storage, and the generator
  refuses a program whose header and map disagree;
- export one 32-bit funcref table, `__wpk_fork_resume_functions`, holding
  every function the generated code may call;
- export a growable 32-bit funcref table named `__kandelo_continuation_sites`
  with at least one slot, if it imports `__kandelo_continuation_sites_v1`;
- have one process memory, memory32 or memory64.

It must not import `env.__wpk_fork_frame_reserve`, `commit`, `next` or
`peek`, or `kandelo.fork-tables.v1.__kandelo_fork_resume_peek_v1`.
Admission refuses a module that breaks any of these rules, imports an
unknown name or signature, or claims the capability bit without importing
this interface. A host without the interface refuses the module before
instantiation. The resume header and map formats and the exports the generated code
imports are part of this version: packages are built before the kernel that
resumes them, so an incompatible change to either needs a new module
version, or a module of its own that declares the change. The generated code
itself is internal to the host and its kernel.

## Resume map version 1

Module `kandelo.resume-map.v1` declares that the module's
`kandelo.wpk_fork.resume_map` section has the format
`WPK_FORK_RESUME_MAP_VERSION` names, version 7, instead of version 6. It
applies to every interface whose modules carry a map:
`kandelo.fork-resume.v1`, the `kandelo.continuation-resume` versions and
`kandelo.continuation-library.v1`. The instrumenter now adds it to every
program and side module it writes a map for. Hosts keep running modules
with version 6 maps, which do not import it.

| Import | Signature | Meaning |
|---|---|---|
| `__kandelo_resume_map_v1` | `() -> ()` | None. Nothing calls it; importing it is the declaration |

The kernel's generator reads a map only when a frame resumes, so a host that
did not know the format would otherwise run the program until its first fork.
It refuses the unknown module before instantiation instead. The import is a
module of its own because the format is all that changed: a new version of
each of those interfaces would repeat all of their names.

## Continuation resume version 1

Module `kandelo.continuation-resume.v1` declares a program that suspends the
SDK's [guest-local continuations](../sdk/kandelo/continuation), cannot fork,
and leaves the code that resumes them to the host
(`wasm-fork-instrument --resume on-demand`). A program that can
fork declares its continuations through `kandelo.fork-resume.v1` instead.
The instrumenter now produces
[version 3](#continuation-resume-version-3); hosts keep running programs
built for this one.

| Import | Signature | Meaning |
|---|---|---|
| `__kandelo_continuation_resume_sites_v1` | `(sites: pointer, count: i32) -> i32` | The same request as `kandelo.fork-resume.v1`'s `__kandelo_continuation_sites_v1` |

A module importing this interface must also:

- carry exactly one `kandelo.wpk_fork.resume_header` and one
  `kandelo.wpk_fork.resume_map` section, in the formats
  `kandelo.fork-resume.v1` uses. The map names what the continuations resume
  through;
- export the 32-bit funcref tables `__wpk_fork_resume_functions` and
  `__kandelo_continuation_sites`, as a `kandelo.fork-resume.v1` program
  does;
- have one process memory, memory32 or memory64. The provider supports
  memory32 only.

It must not import `kandelo.fork-resume.v1`, and needs none of the fork
exports, imports or sections. A separate module declares this because
`kandelo.fork-resume.v1` requires the on-demand capability bit, which only a
program with the whole fork interface may claim. Admission refuses a module
that breaks these rules, and a host without the interface refuses the module
before instantiation. As in `kandelo.fork-resume.v1`, an incompatible change
to the header, the map or the exports that generated code imports needs a
new module version.

## Continuation resume version 2

Module `kandelo.continuation-resume.v2` declares a program that suspends the
SDK's [guest-local continuations](../sdk/kandelo/continuation) and leaves the
code that resumes them to the host (`wasm-fork-instrument --resume on-demand`,
the default). The instrumenter now produces
[version 3](#continuation-resume-version-3); hosts keep running programs built
for this one. Its resume code brings back one saved function at a time: the
innermost one first, and each caller when control returns to it
([on-demand resume](fork-instrumentation.md#on-demand-resume)). In version 1
and in `kandelo.fork-resume.v1`'s `__kandelo_continuation_sites_v1`, a resume
brings back every saved function at once.

| Import | Signature | Meaning |
|---|---|---|
| `__kandelo_continuation_resume_sites_v2` | `(sites: pointer, count: i32) -> i32` | The same request as `kandelo.fork-resume.v1`'s `__kandelo_continuation_sites_v1`, for functions of the kind the resume map asks for |

A program that can fork imports this beside `kandelo.fork-resume.v1`. One that
cannot imports it alone, and then needs none of the fork exports, imports or
sections. A module importing this interface must also:

- carry exactly one `kandelo.wpk_fork.resume_header` and one
  `kandelo.wpk_fork.resume_map` section, in the formats
  `kandelo.fork-resume.v1` uses. The map's flags are
  `WPK_FORK_RESUME_MAP_FLAG_FRAME_CONTINUATIONS`, and it names the provider
  functions, table and tag that the generated functions use, which
  `crates/program-abi` describes;
- export the 32-bit funcref tables `__wpk_fork_resume_functions` and
  `__kandelo_continuation_sites`, as a `kandelo.fork-resume.v1` program
  does;
- have one process memory, memory32 or memory64. The provider supports
  memory32 only.

It must import neither `kandelo.continuation-resume.v1` nor
`__kandelo_continuation_sites_v1`: a program has one resume map, which asks
for one kind of resume code. Admission refuses a module that breaks these
rules, and a host without the interface refuses the module before
instantiation. An incompatible change to the formats or to what the map names
needs a new module version.

## Continuation resume version 3

Module `kandelo.continuation-resume.v3` replaces
[version 2](#continuation-resume-version-2) for programs instrumented now. Its
continuations can suspend while functions of `dlopen`ed side modules are on
their stacks, so a request says which module instance its sites belong to.

| Import | Signature | Meaning |
|---|---|---|
| `__kandelo_continuation_resume_sites_v3` | `(activation: i32, sites: pointer, count: i32) -> i32` | Version 2's request for functions of one module instance. Activation 0 is the program; any other value is one the host gave a side module as `__kandelo_continuation_library_activation_v1`. The slots are always in the program's `__kandelo_continuation_sites` table |

Everything version 2 requires holds here too, and a program imports only one of
the versions. A program that can load side modules also exports what
[continuation library version 1](#continuation-library-version-1) lets them
import.

## Continuation library version 1

Module `kandelo.continuation-library.v1` declares a wasm32 side module whose
functions a guest-local continuation of the program can suspend. Every side
module instrumented to resume on demand declares it. The module saves its
frames in the program's continuation storage or, for a fork, in the host's,
and `__kandelo_continuation_library_kind_v1` says which.

The program that
declares [continuation resume version 3](#continuation-resume-version-3) and
can load side modules exports each of these under the same name, except the
activation, which the host defines. The host binds the imports to those
exports as they are: some take or return an `exnref`, which JavaScript cannot
pass on.

| Import | Type | Meaning |
|---|---|---|
| `__kandelo_continuation_library_activation_v1` | `i32` | This instance's process-unique, non-zero ID |
| `__kandelo_continuation_library_kind_v1` | `mut i32` | Non-zero while a continuation's frames, not a fork's, are being saved or read |
| `__kandelo_continuation_library_record_v1` | `mut i32` | The address of the suspending continuation's record, whose first word is the address of the frame being saved |
| `__kandelo_continuation_library_cursor_v1` | `mut i32` | The node of the saved frame that resumed code restores |
| `__kandelo_continuation_sites` | funcref table | The program's resume functions |
| `__kandelo_continuation_library_reserve_v1` | `(activation: i32, size: i32) -> i32` | Reserve a frame payload |
| `__kandelo_continuation_library_commit_v1` | `(payload: i32) -> ()` | Commit it |
| `__kandelo_continuation_library_vector_{begin,append,finish,get}_v1` | see `FUNCTIONS` in `continuation_library_v1` | The frame's vector of saved references |
| `__kandelo_continuation_library_{encode,decode}_{funcref,externref,exnref,anyref}_v1` | `(T) -> i32`, `(i32) -> T` | Save and restore one reference |
| `__kandelo_continuation_library_restored_v1` | `() -> ()` | A resumed function has read its frame |
| `__kandelo_continuation_library_leave_v1` | `() -> i32` | A resumed function is done; returns its caller's slot, or 0 |

The module's resume map sets `WPK_FORK_RESUME_MAP_FLAG_LIBRARY_CONTINUATIONS`,
and names these imports where a program's map names its own functions. The
constants are in `crates/program-abi/src/program_extensions.rs`.

A program without continuations, one built for version 1 or 2, and one built
with `--resume replay` do not export the functions. The host then binds a
kind that stays zero and functions that nothing calls, so the module still
loads, and forks as before. If a continuation of such a program does suspend
in the module, the module asks for the host's fork storage outside a fork,
and the host ends the process with an error naming it. A program built with
`--resume replay` exports only the kind, which tells `dlopen` that the
program has continuations and must not load an uninstrumented module.

## Machine checkpoint version 1

Module `kandelo.checkpoint.v1` lets a machine freeze store each thread's
call stack in that thread's own memory. The fork instrumentation unwinds
the stack and Kandelo resumes it on demand; this interface names where the
unwind starts and whether it can. [Architecture](architecture.md#machine-freeze)
describes the freeze.

| Import | Signature | Meaning |
|---|---|---|
| `__kandelo_checkpoint_unwind_v1` | `() -> ()` | Unwind the calling thread's stack for a freeze |
| `__kandelo_checkpoint_covered_v1` | `() -> i32` | 1 when every frame on the calling thread's stack can be unwound, else 0 |

A program says that it reads checkpoint requests by setting channel request
flag `REQUEST_FLAG` (bit 4) on a request. A request arrives in the signal
record of a completion. When the record holds no caught signal (its signal
number is 0), its handler word holds the request bits:

| Bit | Value | Meaning |
|---|---|---|
| `REQUEST_UNWIND` | 1 | A freeze is armed. Call the unwind import if the covered import answers 1. |
| `REQUEST_RESTART` | 2 | The kernel ended this call with `EINTR` so that its thread reaches a completion. No signal was caught. Submit the same request again. |

A completion that delivers a caught signal carries no request; the kernel
asks again on a later completion while the freeze lasts. A wait whose
request has no flag is never ended early, so a program built before this
extension runs unchanged, and a freeze reports its threads as not parked.

libc clears the request, then calls the unwind import. The capture code
unwinds the calling thread's stack into its own memory instead of
returning. The process Worker then submits channel request
`PARK_SYSCALL` (416) on the thread's channel, from outside the program,
and the kernel answers it when the freeze ends. The resumed stack returns
from the unwind import, and libc submits the call again when the request
had `REQUEST_RESTART` and the call completed with `EINTR`. A restarted
`ppoll` carries the time it has left; every other timed wait starts its
timeout again. When the covered import answers 0, libc submits such a call
again without `REQUEST_FLAG`.

The instrumenter rewrites only the frames a thread idles on, so a program
asks the covered import before it relies on an unwind. An instrumented
module exports a mutable `i32` global named `__kandelo_checkpoint_cover_v1`.
The host writes 1 into it before it enters `_start` or a thread start
function. The instrumenter replaces each call to the covered import with
the calling frame's own coverage. The host's own answer is 1 in a Worker
whose program resumes on demand and has its memory to itself, and 0
otherwise: for a program without fork instrumentation or built with
`--resume replay`, a vfork child before `exec`, and a process in a memory
group.

A module imports only the functions it calls, and the exported global is
optional: admission requires no export. Admission refuses an unknown name,
a wrong import kind or a mismatched signature, and a host without the
interface refuses the module before instantiation. Neither import is in
`libc/glue/kandelo-link-imports.txt` (`linkAllowance: false` in
`abi/program-extensions.json`): a C declaration names the module with
`import_module` and `import_name` attributes. Neither the base snapshot
nor the program digest changes.

The SDK's syscall glue imports both functions and sets the flag on every
request it completes in its post-syscall hook. The Go runtime
(`sdk/go/patches`) does not follow this extension, so a freeze reports a Go
program's threads as not parked.

## Shared-memory execution and private growth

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
a follow-up. See [shared-memory groups](shared-memory-groups.md) for the
complete executable, ownership and preview limits.
