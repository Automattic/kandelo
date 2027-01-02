# ABI versioning

User programs are compiled against the kernel's binary interface. When the
kernel changes that interface in a way that breaks old binaries, running an
old binary against a new kernel would silently corrupt state. To prevent
this, the project maintains:

1. A single integer [`ABI_VERSION`](../crates/program-abi/src/lib.rs) that every
   compiled binary carries and the kernel exports.
2. A structural snapshot of the ABI surface at
   [`abi/snapshot.json`](../abi/snapshot.json), regenerated from source.
3. A CI check that refuses to let the snapshot drift from source, and
   refuses no-bump snapshot changes unless they are narrowly additive.

A binary of another version does not start: `execve` and `posix_spawn` give
`ENOEXEC`. The kernel says why, with the binary's name and both versions, on
the caller's terminal and in the kernel log.

**Agents and humans alike: do not change the kernel ABI incompatibly
without bumping `ABI_VERSION`.** The check is structural, not a
convention — CI enforces it.

## Host adapter 58: kernel-owned memory groups

The kernel creates memory groups and decides which one a launch runs in
([reference](shared-memory-groups.md#creating-joining-and-ending-groups)).
Programs keep ABI 56 and its digest: no syscall, struct or existing extension
changed. Rebuild the kernel and host together.

- **Guest interface.** Kernel-host request 607 carries the new program
  extension `kandelo.memgroup.v1` (`__kandelo_memgroup_v1(arg, size, op)`,
  ops `CREATE`, `OPEN`, `SET_EXEC`, `STAT`, `KILL`), with one in/out record
  per op. A program that imports it declares it, as for every extension; no
  existing program does. The records are in
  `crates/shared/src/memgroup.rs` and the generated `<kandelo/memgroup.h>`.
- **Machine budget.** `kernel_memory_group_configure_machine(total_bytes,
  maximum_groups, platform_flags)` replaces the host choosing one group's
  size. `platform_flags` carries the adapter's fact that a shared memory's
  maximum is reserved at construction.
- **Launch decisions.** `kernel_memory_group_launch_target(pid)` and
  `kernel_exec_target_backend(pid, target)` answer which group, if any, a
  root, a spawn child or an exec runs in.
  `kernel_launch_exec_target_bind_image(pid, target, image)` binds a
  grouped build for the group the kernel decided.
  `kernel_memory_group_launch_create` and `kernel_memory_group_launch_join`
  relay a host-launched root's request with the root's own credentials.
- **Backings.** `kernel_memory_group_storage_ensure(group)` has the kernel
  create a group's backing, `kernel_memory_group_storage_resource(group)`
  names it, and the existing `host_group_memory_drop` import tells the host
  when the kernel has dropped one. `kernel_memory_group_next(after)`
  enumerates the ledger.
- **The GPU's group.** `kernel_memory_group_serves_gpu(group)` says whether
  the GPU device serves a group. `kernel_kgpu_reset` answers -3 when no
  group has the GPU: the host runs no GPU worker until the kernel creates
  the backing of one that does.
- **Removed.** The optional exports
  `kernel_initial_group_exec_target_admit` and
  `kernel_group_exec_target_bind_image`, with which the host named a group
  for the kernel to check, are gone. The host options they served
  (`experimentalMemoryGroup`, `executionBackend`) are replaced by the
  machine budget and the launch decisions above. The exports with which
  a host created and ended a group and its backing itself are gone too:
  `kernel_memory_group_configure`, `kernel_memory_group_create`,
  `kernel_memory_group_seal`, `kernel_memory_group_remove`,
  `kernel_memory_group_storage_create`, `kernel_memory_group_storage_drop`
  and `kernel_memory_group_storage_sweep`. Every group is created for a
  process, by request 607 or the launch relay, and the kernel ends it by
  its lifetime rule.

The kernel manifest requires an exact adapter version, so an old host and a
new kernel refuse each other at boot instead of running with one side's
assumptions.

## Fork worker launch failures

Host adapter 55 adds `kernel_fork_launch_errno(resource_busy,
worker_startup_failed) -> i32`. After rolling back an ordinary fork launch,
the host reports whether a resource was temporarily busy and whether the
child Worker emitted a startup error. Rust returns the guest errno for the
parent. Rebuild the host and kernel together. Existing guest binaries use
the same fork interface and keep program ABI 56.

## File block metadata

Host adapter 54 extends the kernel-host stat record from 96 to 112 bytes.
It carries the preferred I/O size at byte 96 and the allocated-block count at
byte 104. The host import and inspection paths use the versioned
`wasm_stat_wire` snapshot layout. The existing `marshalled_structs.WasmStat`
entry records the historical prefix that ABI 56 already binds.
Rebuild the host and kernel together.

The guest's existing 112-byte stat layout and 256-byte statx layout retain
their sizes, offsets, and units. Already-linked libc reads the same fields,
so program ABI 56 and its digest stay unchanged.

## Task CPU time

Host-adapter 53 adds the kernel import `host_task_cpu_time(pid, tid,
user_ns_ptr, system_ns_ptr) -> i32`. It writes a live task's estimated user
and system CPU nanoseconds, and returns `-ESRCH` when the host has no channel
for that task. The kernel owns the totals (`runtime_core::cpu_time`) and reads
a thread's time when `getrusage`, a CPU-time clock, a thread exit, an exec or
a process exit needs it. Rebuild the kernel and host together. Programs keep
ABI 56: no syscall or descriptor changes, and libc answers `times()` from
`getrusage` and the monotonic clock.
Host adapter 136 removed the import again.

## Grouped syscall capture and dispatch

Host-adapter 52 adds the `captureDispatch` grouped completion command. It
captures a fresh request and selects dispatch in the same Rust entry. An
automatic completion or a grouped memory growth request returns the caller's
capture token before the host advances that path, since later effects can
select another task's interrupt token. Rebuild the kernel and host together.
Existing executable artifacts keep their program ABI.

The experimental `captureExecute` command can also return the result
of a fresh grouped leader's raw `getpid` with the `executed` flag. The host
still runs its diagnostic and completion path with that scalar result.

## Deferred resource resolution

Host-adapter 51 moves deferred resources (files and lazy archives an image
names but does not carry) to the kernel from their first byte. The kernel
asks the host to resolve a URI with the new `host_resolve_resource(request,
uri, size_lo, size_hi, reload)` import and can stop it with
`host_resolve_cancel`; the host hands every byte over through the required
`kernel_resolve_data` export, restarts with `kernel_resolve_restart`, and
reports the outcome through `kernel_resolve_end`; each returns 0 or a
negated errno. The kernel keeps the bytes in a scratch store the host provides
through `host_resolved_store_read` and `host_resolved_store_write`, and checks
the stored bytes against the image's SHA-256 in background steps, apart from
the transfer. The kernel asks for those steps through the `host_kernel_wake`
import (bit 1: background work is pending; bit 2: a resource settled, so
waiting readers should retry). The host records the request and later calls
the required `kernel_background_step` export, one call per task, yielding to
other work between calls; it never runs a step from inside the wake. Each
transfer call and each step is its own kernel entry, queued in order with the
kernel's other ingress.
`host_resolution_rejected` reports refused bytes to the operator. This removes `host_fetch_deferred`, `host_discard_deferred` and
`kernel_rootfs_deferred_transfer_size_address` (host-adapter 42). Rebuild the
kernel and host together. Program ABI 56 and its digest are unchanged.

## Host adapter 50: the Rust GPU switch

Host-adapter 50 removes the old GL stack's kernel-host boundary. The kernel
no longer imports a host renderer: the fifteen `host_gl_*` imports and
`host_gbm_gpu_bo_create` are gone, and the `dri_cleanup_status` imports no
longer include `host_gl_unbind`.

The kernel worker's own KMS presenter is gone too. A kgpu display machine
presents its scanout, cursor and color stage through kgpu display records,
which its GPU worker draws, so the kernel no longer tells the host about
framebuffers, latches, gamma or the cursor:

- the imports `host_kms_addfb`, `host_kms_rmfb`, `host_kms_set_fb` and
  `host_kms_set_gamma` are removed, and `dri_cleanup_status` no longer
  lists `host_kms_rmfb`;
- the cursor record transport is removed: the exports
  `kernel_kms_cursor_configure` and `kernel_kms_cursor_read`, the
  `kms_cursor_transport` section and the generated
  `KMS_CURSOR_PROTOCOL_VERSION`, `KMS_CURSOR_RECORD_BYTES` and
  `KMS_CURSOR_FRAMEBUFFER_OFFSET` constants. Only a display machine
  advertises a cursor plane now;
- the host GL fence source is removed: the exports
  `kernel_dri_fence_host_requests` and `kernel_dri_fence_host_signal`,
  and the `IDX_FENCE_HOST_WORK` wake event (`fenceHostWork` in
  `WAKEUP_EVENT_RESERVED_INDICES`). Only the deleted host renderer
  exported such fences.

Off a display machine the kernel makes no presentation call at all: the
KMS state machine still runs (modesets, flips, events, vblanks), but
nothing presents its scanout.

The host's GBM buffer-object registry is gone as well. A dumb BO's storage
is its memory-group object, which every grouped mapping aliases, and only
grouped processes map BOs, so the host kept mapping metadata that nothing
read. The imports `host_gbm_bo_create`, `host_gbm_bo_destroy`,
`host_gbm_bo_bind_group` and `host_gbm_bo_unbind` are removed, and
`dri_cleanup_status` lists only `host_kms_drop_master`. A BO's last
release now reaches no host; a kgpu BO's still reaches the kgpu device.

Removing imports is compatible on its own, but the switch also removes
exports and requests under this same version before it is released: the
exports above, the kernel worker's KMS presenter exports, the
`kernel_kgpu_set_display` export (every machine is a kgpu display machine)
and request 604 (`KGPU_V1`, retired and never reused). The same version
adds `wait_completion_wire::FINAL_EAGAIN_ERRNO` to the channel result: an
`EAGAIN` the kernel marks as the caller's answer (a
`KGPU2_SUBMIT_NONBLOCK` submit), which the host publishes instead of
retrying. The program extension `kandelo.kgpu.v1` is retired with it; a
program that imports it is refused at admission, which changes no program
digest (extensions are outside it). A kernel or host
built before the switch fails the exact version check against one built
after it. Rebuild the kernel and host together. `dump-abi
--classify-compat` treats a kernel-host section that a snapshot drops
entirely (here `kms_cursor_transport`) as a kernel-host change, so the
retirement needs this version and not a program ABI bump.

Program ABI 56 and its digest are unchanged. The old stack's requests are
program surface, and programs linked against the C `libEGL`/`libGLESv2`
that the SDK shipped before the switch still carry them, so their records
stay byte-identical and frozen: the `GLIO_*` session requests and the
`gl` module's op tables, query ops and marshalled structs, the
`WPK_BIND_FOREIGN_TEXTURE`, `WPK_IMPORT_IMAGE`, `WPK_IMPORT_PLANAR_IMAGE`,
`WPK_EXPORT_IMAGE` and `WPK_EXPORT_FENCE` requests, and their ioctl
contracts. The kernel answers every one of those requests with `ENODEV`
on any machine, before any argument check, and changes no state. The first
refusal in each process writes one kmsg line: "old-stack GL request
refused: the Rust GPU switch removed it; relink against the SDK's
libEGL/libGLESv2". `ENODEV` is what libEGL reports as an initialization
failure, and what a kgpu display machine already answered old-stack
contexts under program ABI 56, so a saved ABI-56 program observes only a
behavior that ABI already had. `WPK_CREATE_GPU_BO` still allocates a kgpu
BO on a kgpu display machine; without one it answers `ENODEV`, because the
host-texture BO tier is gone. A program ABI bump would also invalidate
every saved program, against the frozen-baseline policy
(`docs/persistent-program-compatibility.md`).

## Integrated kgpu contracts after develop's adapter 48

Host-adapter 49 combines develop's adapters 43 through 48 (below) with the
Rust GPU branch's kgpu and grouped side-module contracts: the
`kandelo.kgpu.v1` request and kgpu host boundary, slice 5's kgpu protocol
2, `kandelo.kgpu.v2` request and display, BO and watchdog exports, slice
7's `kernel_kms_report_display` export, the `GROUPED_SIDE_MODULE_V1`
request, and the kernel's copy of a thread-fork child's loader words
(`fork_loader_control_words_wasm32`). Before it merged develop's 48, that
branch carried those contracts as 48; before develop's 43 through 47, as
44; and before an earlier develop merge, as 42 and 43. None of those
branch-only numbers was released: 42 through 48 keep develop's meanings.
Develop's `kandelo.psync.v1` request kept 602 and its
`kandelo.stack-fault.v1` request 603, so the branch's extension requests
moved above them: `KGPU_V1` is 604, `KGPU_V2` 605 and
`GROUPED_SIDE_MODULE_V1` 606. The combined kernel and host require the
fresh matching version 49. Program ABI 56 and its digest are unchanged;
the request numbers are kernel-host surface, and the process worker, not
program code, issues them.

## Guest TCP peer identity

Host-adapter 47 adds the guest process ID and effective user and group IDs
to the `host_net_connect` and `host_net_connect_from` imports. The host uses
those scalars to identify new connections to embedder services. Rebuild the
kernel and host together. Existing programs continue to use program ABI 56.

## Caller-sized getgroups capacity

Host-adapter 45 forwards the caller's `getgroups` count unchanged. The host
still lends at most `NGROUPS_MAX` entries, and Rust derives the same extent
from the shared descriptor's result bound. Before, the host rewrote a larger
count to `NGROUPS_MAX`, so a wasm32 `getgroups(-1, list)` (whose `int`
arrives as a `size_t`) succeeded instead of failing with `EINVAL`. An older
kernel would refuse the unclamped count, so rebuild the kernel and host
together. Program ABI 56 and its digest are unchanged.

## Synchronous stack-fault request

Host-adapter 48 transports extension request 603, the channel request behind
the `kandelo.stack-fault.v1` program extension (see
[program-extensions.md](program-extensions.md#stack-fault-version-1)). A
program whose linear-memory stack check fails calls that import with no shadow
frame. Rust decides, under the kernel lock, whether the faulting task can run
its `SIGSEGV` handler on its alternate stack; otherwise it records death by
`SIGSEGV` through the ordinary signal-exit path. An older kernel answers
request 603 with `ENOSYS`, so rebuild the kernel and host together. Program
ABI 56 and its digest are unchanged: old programs import none of this, and a
new program declares the extension explicitly.

The per-task alternate stack moved from `Process` into
`PerThreadSignalState`. POSIX gives each thread its own `sigaltstack`, and the
overflow decision needs the faulting task's own stack and `SS_ONSTACK` state.

## Positioned root filesystem

Host-adapter 42 publishes the address of a read-only, little-endian u64
through `kernel_rootfs_deferred_transfer_size_address()`. During the
six-argument `host_fetch_deferred` import, that word holds the resource's
declared length. The kernel clears it to `u64::MAX` when the import returns.
The host snapshots the length before invoking its byte provider and uses it to
bound deferred storage. The snapshot requires no reentrant kernel call or
full namespace walk. Rust verifies the resource before use. Rebuild the
kernel and host together. Program ABI 56 and its digest are unchanged.

The optional rootfs stat lease is gated by
`kernel_rootfs_supports_stat_lease()`. A mounted filesystem that supports it
can certify an ordinary stat result through `kernel_rootfs_stat_lease()`.
Grouped-memory programs use the ordinary stat syscall.

Host adapter 75 replaced `kernel_rootfs_compact_kifs_v3()`, which wrote a
compact snapshot of a quiescent volume, with `kernel_rootfs_export_image`.

## Kernel-owned SysV detach

Host-adapter 43 sends `shmdt` through the ordinary syscall channel. Rust
publishes and detaches the surviving fragments, including after a partial
unmap or fixed replacement. The old host sequence unmaps the original
contiguous range and could remove replacement mappings. The kernel and host
must be rebuilt together. Program ABI 56 and its digest stay unchanged.

## Integrated grouped and ordinary host contracts

Host-adapter 38 combines the grouped ownership interfaces below with develop's
length-derived select-family bitmap transport. The two branches independently
used adapter version 8; the combined kernel and host require a fresh matching
version. Ordinary large TLS and thread-born fork reservations remain supported.
Program ABI 56 and its frozen executable contract remain unchanged.

## Kernel-owned SDK private growth

Host-adapter 37 adds kernel-host extension request 601 for the optional
`kandelo.memory-group-growth.v1` SDK interface. Its exact function
`__kandelo_memory_group_grow_v1(i32) -> i32` takes an unsigned page delta and
returns the old virtual page count or -1 on allocation refusal. The normal
translator adds this import and requires `kernelGrowth: 1` metadata; existing
grouped artifacts without it must be rebuilt. Ordinary program ABI 56, its
base libc imports and its frozen executable contract are unchanged.

The admitted channel supplies the exact image and task. Its existing Rust
completion owner checks stopped/default-signal state and serializes retries.
Actual storage and frame-pool owners select, zero, charge and retain frames
before publishing new mappings and the virtual extent. Allocation refusal
leaves the extent unchanged; uncertain publication contains the image and
retains charges. The intrinsic defers caught signals until a normal guest
request with the libc signal-return shim. TypeScript transports scalar values
and performs only existing kernel-requested foreign-memory effects.

## Kernel-selected grouped shutdown

`kernel_memory_groups_stop() -> i32` seals every group there is and ends its
running and stopped members with a normal SIGKILL. It returns before their
Workers and storage have retired. The host passes on what the kernel then tells
it, and never chooses group members.

The retained root owner also issues `cancelPreparedWorker` for an exited
current image whose Worker was constructed but has not received guest memory.
It requires that exact Worker's terminal fact, or completed native retirement,
before advancing. TypeScript retains only the pending readiness observation
and executes the existing scalar-only cancellation protocol. Program ABI 56
and its frozen executable contract are unchanged.

## Kernel-selected grouped native retirement

Host-adapter 35 adds `WORKER_CONTAINED` to the existing retirement control
interface and `CONTAIN_WORKER`, `WAIT_THREAD_RETIREMENT` and
`JOIN_IMAGE_RETIREMENT` effects. The actual `ProcessTable` selects the exact
execution receipt and retains containment and retirement ordering. Reference
disposal requires the selected native operation's acknowledgement; Node
requires an actual join unless constructor absence was sealed. A prior
accepted native join or sealed absence already satisfies containment. If a
native fact arrives after containment was issued, its acknowledgement remains
outstanding until that exact native operation settles. A later join still
upgrades the proof after a terminal fence without retiring logical admission
twice. Browser termination never supplies a join or replaces a terminal
execution fence.

A whole-image retirement waits for an already-started pthread retirement,
including its acknowledgement. A later pthread retirement joins the existing
image operation. Missing host objects or process removal do not prove either
operation completed. TypeScript locates the exact native operation and
executes the requested effects. Matching rebuilt host and kernel are required;
program ABI 56 and its frozen executable contract are unchanged.

## Kernel-owned grouped completion control

Host-adapter 33 retains optional `kernel_group_completion(input_ptr, input_len,
out_ptr, capacity) -> i32`. Rust declares its 80-byte request and 112-byte
reply, commands, effects and retirement markers. Replies preserve all signed
64-bit result bits. The host must rebuild with the kernel; program ABI 56
and its supported digest remain unchanged.

The actual `ProcessTable` retains each grouped request, consumed flags,
result, prepared signal and exact native observation. Binding a prepared
task permits transport setup, not request capture or dispatch. Actual Rust
thread exit, process exit and exec commit grant their distinct terminal
unwinds. The ordinary signal dequeue refuses grouped tasks, and grouped
kernel-owned transfers complete through this owner rather than the direct
host publication import. Copied backing inspection appends
`pendingCompletions`; physical retirement removes idle completion metadata.
Native settlement and host acknowledgement remain separate from permission
to publish or reclaim storage. These interfaces do not establish final
desktop, browser-memory, conformance or performance acceptance.

Adapter 33 also replaces root start/cancel facts with exact native-effect
entry grants. Root, fork, exec and pthread owners check pending default
signals before construction or launch delivery. Exec readiness and delivery
are separate effects. The host reports actual callback settlement before
acknowledging an effect; a queued transaction callback is not completion.
Stopped operations stay in Rust rather than the ordinary host constructor
registry. These host-only changes require matching rebuilt adapters and
leave the program baseline unchanged.

## Descriptor-backed SDK group variants

(Host adapter 58 replaced this export with
`kernel_launch_exec_target_bind_image(pid, target, image)`, which takes the
group from the kernel's own launch decision. The binding rules below are
unchanged.)

Host-adapter 26 adds optional `kernel_group_exec_target_bind_image(pid, target, imageTarget, group)`. Both retained targets must have the same live execution owner. Rust admits the ordinary source and grouped implementation, verifies the SDK declaration’s source SHA-256 against the retained source, and verifies the implementation has not changed since observation. The derived executable retains the source inode, permissions, credentials and diagnostic path while holding its implementation OFD independently of the temporary target. Binding creates no group membership; initial, spawn and exec commit keep their existing authority. Program ABI 56 and its frozen contract remain unchanged.

## Optional initial grouped path validation

(Removed by host adapter 58: the kernel now decides the group of an initial
launch itself. This section records the capability as it was.)

`kernel_initial_group_exec_target_admit(pid, target, expectedAbi, out, capacity,
group)` adds an optional kernel-host capability using the existing bounded
admission reply. It validates a fresh root or pending spawn child's exact
retained token and configured group, without reserving an image or changing
membership. A spawn child must name its real parent in that parent's group.
Initial/spawn commit and subsequent execution admission retain their existing
semantics. Opted-in path launch refuses a kernel without this capability.

This is an additive optional export: existing signatures, required capabilities,
program ABI 56 and its digest remain unchanged. The regenerated snapshot records
the new export and optional manifest entry. This does not establish full-app or
lifecycle acceptance.

## Grouped descriptor I/O and offset mappings

Host-adapter 25 adds `host_group_object_write(group, objectLo, objectHi, offsetLo, offsetHi, pointer, length)`. The kernel lends a read-only source interval; the host copies those bytes before passing them to the worker-local backing owner. Descriptor writes within an existing tmpfs/memfd object update the same storage as live shared mappings. Writes that extend EOF and size-changing truncation remain unsupported.

Mapping-description protocol 6 retains its 136-byte layout. A new descriptor object's population names the complete object: `populationAddress = 0` and `populationLength = sharedLength`. Its first VMA may map a bounded nonzero-offset slice. This initializes bytes outside that first VMA before the kernel releases its original storage; subsequent aliases retain the same backing and offsets. Anonymous shared creation still requires an exact whole-object mapping. Kernel and host must rebuild together; program ABI 56 and executable format4 remain unchanged. These interface changes still require full SDK, browser-memory and conformance acceptance.

## Grouped CPU graphical buffer bindings

Host-adapter 24 requires `host_gbm_bo_bind_group(pid, bo, address, length,
boOffset, group, object, objectLength)`. Rust passes the exact kernel-owned
BO/group object identity with scalar virtual mapping metadata. The host
accesses the admitted object through its worker-local group store, rather
than treating virtual addresses as offsets into a raw process Memory.
Mapping-description protocol 5 keeps its 136-byte layout and permits bounded
non-anonymous prefixes to name their full descriptor backing. Anonymous
creation still requires an exact whole-object extent. The ordinary
`host_gbm_bo_bind` interface remains unchanged. Program ABI 56,
its supported digest and executable format4 remain unchanged; kernel and
host must rebuild together. This interface does not establish final browser
memory, resource or desktop acceptance.

## Supported persistent-program baseline

Kernel-host adapter version 21 extends internal grouped mapping descriptions
from 112 to 136 bytes (mapping protocol v4). The added u64 object ID, initial
backing length and mapping offset are zero for private effects. Anonymous
shared creation binds the ID to its exact preparation token; inherited remaps
retain that identity under their own token. Kernel-owned capabilities persist
through live MM inheritance and fragments; host pages are not kernel IDs.
Executable format4 and program ABI 56/digest remain unchanged. This does not
advertise public grouped launch, descriptor-object or graphics support.

Kernel-host adapter version 20 requires the scalar
`kernel_get_process_exit_published(pid)` query: 0 before host exit
acknowledgement, 1 afterward, and `-ESRCH` for an absent or reaped process.
It reads Rust's existing publication bit. A late generic exec finalizer can
therefore suppress a duplicate exit callback after old host registration
retirement without accumulating host PID tombstones. Program ABI 56 and its
supported digest remain unchanged; host and kernel rebuild together.

Kernel-host adapter version 19 retains a committed exec's unexposed future
image until Start transfers its custody to the execution receipt or explicit
unconstructed image retirement ends cancellation. Parent waits cannot reap
that process while this host-owned hold remains. Image retirement revisits
parked child waits and already-published synthetic-init reaping after the hold
ends. Program ABI 56 and its digest are unchanged; host and kernel rebuild
together.

Kernel-host adapter version 15 adds exact on-demand grouped pthread control
reservation. Rust stages a host-reserved interval for the same unconstructed
TID; the host commits its pages through the image mapping transaction before
attaching the thread. The descriptor format is unchanged, and controls remain
protected from guest remapping. Program ABI 56 and its supported digest are
unchanged; the host and kernel must be rebuilt together.

Kernel-host adapter version 14 connects exact grouped Worker stop receipts
to execution admission retirement. Grouped child exit waits remain pending
until all execution admissions retire, and the final receipt wakes parked
waits and retries already-published synthetic-init reaping. Browser Worker
termination alone is insufficient proof. Physical pages remain charged pending
the broader retirement work. The host and kernel must be rebuilt together;
program ABI 56 and its supported digest are unchanged.

Kernel-host adapter version 8 adds opt-in memory-group admission metadata,
exact task/image receipts and kernel-owned custody to version 7's entropy
and I/O contracts. The host and kernel must be rebuilt together. This stage
advertises admission only; grouped execution is not available through the
normal launcher. Guest program ABI 56 and its supported digest are unchanged.

Kernel-host adapter version 8 uses length-derived bitmap slots for the
`select` family above `FD_SETSIZE`. The original slots are unchanged for
smaller requests. This transport update leaves the program ABI digest
unchanged.

Kernel-host adapter version 7 adds bounded entropy-read continuations, a
nonallocating process-range validation import, and a private guest-address I/O
transport. Selection, allocation admission and retained write payloads are
kernel-owned; ordinary readv dispatch needs no separate entropy probe. The host and kernel must be rebuilt together. Guest program ABI
56 and its supported digest are unchanged; existing guest binaries remain valid.

Program ABI 57 is the supported baseline.
The separate `abi/supported-program-baseline.json` gate preserves the current program digest across
kernel/host rebuilds; ordinary snapshot regeneration or a program version bump
does not bypass it. The gate also refuses additive changes to the base
program surface. New interfaces use independently versioned, explicitly
required [program imports](program-extensions.md) with their own admission
checks. Kernel-host-only changes remain independently versioned and do not
affect this baseline.

Run `cargo xtask check-program-baseline` for the focused check. The ordinary
ABI check and package/build/stamping entry points enforce it as well.
Already-built fixtures under `abi/program-fixtures/v57` must not be rebuilt to
make compatibility tests pass. The programs of ABI 56 are kept only to test that
they are refused. See the [persistent-program compatibility
contract](persistent-program-compatibility.md) for exact scope and remaining
release validation.

Rust ABI/thread-slot constant inspection borrows module bytes rather than
copying or cataloging all function bodies. It preserves SDK constructor calls
and follows trivial direct-call marker wrappers to a bounded depth. This is
metadata inspection, not execution of candidate code. Native allocation tests
cover a large unrelated body and many unrelated bodies; they do not establish
application startup performance or total artifact-admission memory bounds.

## ABI staging rollout status

The checked-in ABI staging foundation is local and inert. It defines strict,
canonical data contracts for VFS products, consumer selection, staging
requests and records, guard policy, builder inputs and reports, and legacy
retirement conditions. The miniature fixture exercises those contracts with
ABI values read from fixture data and requires an exact generic `N` to `N + 1`
transition; the reusable implementation contains no concrete ABI number.

The local proof builds from the exact declared PR-head identity, derives
Formula roots from selected VFS products, preserves embedded and lazy
materialization, publishes into isolated content-addressed fixture
namespaces, verifies through an anonymous reader, promotes unchanged layer
bytes, and recomposes the final VFS with canonical references. It also proves
that prior-ABI history must be protected and verified before successor
promotion and that incomplete Pages inventory retains the last complete
local site.

The next checked-in layer derives a request only from an exact same-repository
pull-request head. Its current identity is the complete tuple of head,
requirements digest, request-policy version and digest, and guard-registry
version and digest. A later policy issuance for the same head appends a new
content-addressed request; it does not overwrite or invalidate the earlier
request. Request assets use
`candidate-request-<full-head-sha>-sha256-<request-digest>.json`.

Request publication and tap reconciliation both remain in `observe` mode.
The Kandelo workflow has no Release write while that mode is active. The tap
workflow anonymously validates public GitHub data and reports deterministic
pull-request lifecycle decisions, but cannot dispatch builds or write package,
branch, or Check state. The local cross-repository fixture proves derivation,
append/no-clobber behavior, policy reissuance, pull-request advance, historical
head completion, close, reopen, and merge handling without using the network.

Neither workflow revision has reached protected `main`, and there is no hosted
canary evidence for this layer. It therefore does not currently issue hosted
requests, execute candidate code, publish candidate or canonical artifacts,
update a GitHub Check, create or protect an ABI branch, or deploy Pages. Those
operations require the later staging layers and their hosted evidence.
Existing ABI release and VFS behavior is unchanged.

## ABI 52 futex deadlines and multicast delivery

The termchat changes join the same ABI 52 batch as the heap safepoint
process import described below. Regenerate the complete snapshot and
rebuild artifacts against the combined contract; sharing the version does
not make artifacts from an earlier ABI 52 snapshot interchangeable.

This batch also corrects `FUTEX_WAIT_BITSET` to interpret its timeout as an
absolute deadline in `CLOCK_MONOTONIC`, or `CLOCK_REALTIME` when requested.
`FUTEX_WAIT` retains a relative timeout. Rust's timed thread parking uses
the absolute form; treating it as relative could make short waits last
far longer than requested. Timeout values retain the existing time64 layout.

IPv4 multicast now reaches matching sockets in other local processes and
machines on a connected virtual network session. The kernel remains the
authority for group membership, interface and source filtering. Disabling
multicast loopback suppresses local copies while retaining remote delivery.
Virtual TCP bindings no longer also reserve a physical Node listener port.

These corrections change existing blocking and networking semantics, so
artifacts must be rebuilt through the ordinary ABI-bound build path. The
termchat changes introduce no further syscall numbers, channel layouts, or
public Wasm import/export signatures.

## ABI 51 epoll delivery and stream readiness

ABI 51 changes existing observable semantics: edge and one-shot delivery,
rearming, stream read-half-close, unsupported-object rejection, nested-epoll
validation, fair batching, original-description lifetime, raw create size
validation, and DEL's ignored event pointer. These require a new ABI even
where the event layout itself remains unchanged. Both guest targets retain
the 16-byte event stride and data at offset eight.

The host adapter requires `kernel_epoll_wait_token` and
`kernel_epoll_wait_finish(pid, tid, token)` for exact parked-wait lifetime.
The kernel additionally requires the host import
`host_net_readiness_generation(handle, direction) -> i64`; negative means
that a backend cannot provide notification history, in which case
edge/exclusive waits report EOPNOTSUPP. This import is required for kernel
instantiation and must be supplied on both hosts, even when networking is
unavailable. The snapshot includes the expanded event constants and wait
exports. ABI 51 also reaches the existing scheduled promotion of the KMS
cursor exports; their implementation is unchanged.

Rebuild kernels, hosts, libc, programs, package archives and VFS products
through the ordinary ABI-bound build path. Prior-ABI artifacts must not be
restamped or admitted as ABI 51. See the [epoll contract](epoll.md) for the
behavior matrix and remaining boundaries.

## What counts as an ABI change

### Persistent journal tail backpressure

Program ABI 56 is retained for the correction of false `ENOSPC` at the
active journal tail bound. Regular-file operations already permit waiting:
for example, writing a deferred base file can return the kernel's internal
`EAGAIN` while copy-on-write obtains its original bytes. The guest already
waits through the host-owned retry protocol. The tail bound is another
internal readiness condition, not a guest-visible capacity limit or a new
nonblocking guarantee. `ENOSPC` continues to mean actual capacity or quota
exhaustion; its erroneous use for maintenance pressure is corrected.

This does not change syscall arguments, return-value meanings, channel
layouts, or the existing permission to block for regular-file storage.
The frozen ABI-56 program cohort and declared program digest stay unchanged.
The new required `kernel_rootfs_take_compaction_request` export does change
the kernel-host capability contract, so `HOST_ADAPTER_VERSION` advances
from 4 to 5 and both hosts are rebuilt with the kernel. A genuinely new
guest blocking or interruption contract would still require a program ABI
bump under the rules below.

### Kernel message ring and the `kandelo.klog.v1` extension

The kernel message ring is 128 KiB of kernel memory, which raises the
kernel Wasm's `env.memory` minimum from 19 pages to 21. Hosts read that
minimum from the kernel module, so they need no change (see [Imports
classify in reverse](#imports-classify-in-reverse)).

`klogctl` is served as the `kandelo.klog.v1` [program
extension](program-extensions.md), not as base syscall 304. The process
worker forwards the import as kernel-host request
`extension_requests::KLOG_V1`, whose buffer descriptor lives in the new
`extension_requests` kernel-host section rather than in
`syscall_arg_descriptors`. Every program-surface section is therefore
byte-identical to the ABI-56 baseline, and the program digest is
unchanged. The kernel now answers 304 with `ENOSYS` rather than the old
fake success. Together these are kernel-host changes, so
`HOST_ADAPTER_VERSION` advances from 5 to 6.

### Process-shared POSIX synchronization extension

`kandelo.psync.v1` uses a required Wasm import to negotiate the request
for process-shared POSIX synchronization. Libc sends operations over the
ordinary syscall channel so signals and cancellation follow the same rules
as other blocking syscalls. Opt-in occurs at link time. A newly linked
binary that uses a shared-capable initializer may require the extension
even if it selects private mode at runtime.

Direct-image admission, the request descriptor and the final
`EAGAIN` classification are kernel-host surface. They advance
`HOST_ADAPTER_VERSION` from 43 to 44. The base ABI remains 56 with the same
program-contract digest and requests 400–414. Exec installs admission from
the committed executable. The pthread operations use the same descriptor,
admission and completion transport, so they require no further adapter bump.
See the packet and operation contract in [program extensions](program-extensions.md#process-shared-posix-synchronization-version-1).

### The `kandelo.kgpu.v2` extension (Rust GPU slice 5)

`kandelo.kgpu.v2` is a new [program extension](program-extensions.md#gpu-command-submission-version-2),
served beside `kandelo.kgpu.v1`, not a change to v1: a v2 program imports
`kandelo.kgpu.v2.__kandelo_kgpu_v2`, which a host that does not serve it
refuses before instantiation. The process worker forwards it as kernel-host
request `extension_requests::KGPU_V2` (603 on the branch, 604 after the
2026-12-04 develop merge, 605 after the 2026-12-05 one), whose descriptor is in the
`extension_requests` section. Every program-surface section stays
byte-identical, so the program digest is unchanged and `ABI_VERSION` stays
56. The request, its descriptor, and `kernel_kgpu_reset` now answering a
restart delay are kernel-host changes. Slice 5 bumped
`HOST_ADAPTER_VERSION` once for all of its kernel-host changes, because
the slice's parts merge together. The branch numbered that bump 43; the
merge with develop's adapter 42 carried it as 44, the merge with
develop's adapter 47 as 48, and the merge with develop's adapter 48
carries it as 49 (see "Integrated kgpu contracts after develop's adapter
48" above).

`__kandelo_kgpu_v2` is kept out of `libc/glue/kandelo-link-imports.txt`
(`linkAllowance: false` in `abi/program-extensions.json`): that file is a
build input of every package. Its header is generated outside the sysroot
(`crates/kgpu-stream/include/kandelo/kgpu_v2.h`) for the same reason, and
`<kandelo/kgpu.h>` (v1) is unchanged. Slice 8 retires v1 and moves both in
one world rebuild. The admission lists that name v2 (`crates/program-abi`,
`crates/wasm-artifact`) are inputs of the fork-instrumentation tool, so
fork-instrumented program packages rebuild once; no other package does.

Slice 5 Task 5 implements op 6 (fence export) in the kernel. The op, its
struct and the request were defined in Task 4, and no record kind, import,
export or descriptor changed, so `HOST_ADAPTER_VERSION` (43 on the branch,
44 after the first develop merge, 48 after the second, 49 after the
third), protocol 2 and
the GPU shell interface 4 are unchanged. v2's wire contract is recorded in
the kgpu2 entry's `wire` map of `abi/program-extensions.json`
(`cargo xtask program-extensions --check` fails on any change to it).

Slice 5 Task 6 implements v2's BO entries. Their guest layout
(`KgpuBufferV2`) was defined and recorded in Task 4, so the `wire` map and
the program digest are unchanged. The kernel-host side changed and extends
slice 5's `HOST_ADAPTER_VERSION` bump (43 on the branch, then 44 and 48, now 49): the `kernel_kgpu_set_display` export, and BO
records whose payloads are `BoCreatePayload` (16 bytes) and
`BoDestroyPayload` (8 bytes; the codec now lets `BoDestroy` carry a
payload). Ruling F17's GPU hang watchdog adds the `kernel_kgpu_watchdog`
export, extending that bump too. The executor's `bo_create` and `bo_destroy` backend imports
raise the GPU shell interface to 5. The kgpu protocol stays 2, which
defined both record kinds, and the command stream is unchanged.

Rust GPU slice 7 (review I2) moves the connector's preferred mode into
the kernel. The host reports its display through the new
`kernel_kms_report_display` export (the pane's size in 1/256 pixel, the
image's maximum mode, the physical size, and whether the size is a
reference grid), and Rust derives the mode and the physical size. The
`host_kms_mode_info` and `host_kms_connector_mm` imports are removed.
These are kernel-host changes that extend the same `HOST_ADAPTER_VERSION`
history line (slice 7 ruling J10), 44 on the branch, 48 after the
2026-12-04 develop merge and 49 after the 2026-12-05 one. The program digest and `ABI_VERSION` 56 are unchanged.

Slice 7 Task 9's review (I1) adds extension request 606 (604 on the
branch before develop's `PSYNC_V1` took 602, and 605 before develop's
`STACK_FAULT_V1` took 603),
`GROUPED_SIDE_MODULE_V1`, and its descriptor (`fd`, a 32-byte In digest, a
32-byte Out digest): a grouped `dlopen` has the kernel admit a side
module's translated variant (`runtime_core::side_module_variant`). It is a
kernel-host request like 600-605, so it extends the same history line (49).
Request 606 is reachable from guest code: the process worker issues it on
the thread's syscall channel, which is guest memory, so the kernel cannot
tell the worker's request from a raw `syscall(606, ...)`. That is
harmless by construction. The request only reads a file the caller
already holds open, at a root-owned content address it could hash
itself, and answers that file's SHA-256 or an errno. The kernel streams
the file through a fixed 64 KiB window, so a repeated request costs time,
never kernel heap that a Wasm memory cannot give back: at most
`MAX_MARKER_WRAPPER_DEPTH + 1` passes over a file of at most 64 MiB
(`crates/runtime-core/src/side_module_variant.rs`, `admit_variant`).

### Fork continuation tables extension

`kandelo.fork-tables.v1` replaces the two tables ABI-56 fork
instrumentation imports, `env.__wpk_fork_resume_table` and
`env.__wpk_fork_ref_gc_transit`, with a module-defined, exported resume
table and two transit accessor functions. Imported tables moved the
program's function table off index 0. The instrumenter now emits this form,
and every newly instrumented module requires the extension. The `env`
entries stay in the snapshot's fork contract because existing artifacts
still import them and both hosts still serve them. Every program-surface
section, the program digest and `HOST_ADAPTER_VERSION` are unchanged. See
[ABI 57](#program-abi-57), which removed this extension.

### The `kandelo.stack.v2` extension

`kandelo.stack.v2` is a new [program extension](program-extensions.md#stack-capture-version-2),
served beside `kandelo.stack.v1`, not a change to v1: it adds a record for
each inlined function, which v1's meanings cannot carry. v1's signature,
wire fields and packets are unchanged. The process worker serves both
versions itself; neither issues a kernel request, so no kernel export,
import, request or kernel-host wire format changes, and
`HOST_ADAPTER_VERSION` is unchanged. Every program-surface section stays
byte-identical, so the program digest is unchanged and `ABI_VERSION` stays
56. The kernel's `uname` extension digest changes, because it covers every
served extension.

As with `kandelo.kgpu.v2` beside v1, `__kandelo_stack_capture_v2` is kept
out of `libc/glue/kandelo-link-imports.txt` (`linkAllowance: false`),
because that file is a build input of every package; the Rust standard
library names the import's module itself. What rebuilds: the admission
lists that name v2 (`crates/program-abi`, `crates/wasm-artifact`) are
inputs of the fork-instrumentation tool, so fork-instrumented program
packages rebuild once; the program policy module and the standalone
resolver bundle are derived from the same lists; and the Rust standard
library backend now imports v2, so the Rust sysroot and every Rust
program rebuild. A Rust program built before this change keeps importing
v1 and runs unchanged.

### Frozen baseline records

A program can depend on behavior that a frozen supported baseline never
digested. The libc of ABI 56, for example, sent process-shared pthread requests
400 to 414, but the digested `syscalls` section did not list them. Adding them
there would have changed the program digest and refused every existing program.

`xtask dump-abi` therefore has a third surface, `frozen_baseline_record`
(`abi_surfaces.frozen_baseline_record`), beside `program` and
`kernel_host`. A section on it is:

- **observable by programs:** existing binaries issue or read what it
  describes;
- **checked:** `dump-abi --check` regenerates it from its source and
  fails on drift. Its producer also verifies the record against the code
  that uses it;
- **not hashed:** `local_abi_identity` leaves it out of the program
  digest, so recording it keeps every existing program valid;
- **frozen:** its first appearance is additive. Any later change to it
  is classified like a program-surface change and needs an `ABI_VERSION`
  bump. Its meaning can only change with a new baseline.

At the next program baseline, a frozen record either joins the digested
surface or is removed with the behavior it describes, as those requests were
with ABI 57. No section is on this surface now. Do not use this surface
for new interfaces. New interfaces belong in the digested surface under
a new baseline, or in a [program extension](program-extensions.md).

### Host adapter version 9

The kernel owns blocking epoll waits and writes events to the guest address.
`direct_readiness_address_slots` records the raw arguments the adapter passes
through its kernel scratch channel. The guest already writes these words in
its syscall mailbox. They keep their representation in ABI 56 and existing
binaries retain their program digest. The five `kernel_epoll_wait_*` and
`kernel_*_poll_sigmask` exports used by the old host retry path are retired.
Update the kernel and host together.

### Scheduled optional kernel exports

`shared::abi::HOST_ADAPTER_KERNEL_EXPORTS` declares host-facing kernel
exports once. Each entry is required, optional indefinitely, or optional
until a declared ABI version. For example, an interface introduced during
ABI 50 can be scheduled with
`HostAdapterKernelExport::optional_until("kernel_example", 50, 51)`.
The example name is illustrative; only implemented exports belong in the
declaration table.

The current `ABI_VERSION` determines the generated required and optional
lists at compile time. At ABI 50 the example stays optional; at ABI 51
and later it becomes required automatically, even when that ABI bump was
made for another reason. The host startup validator, TypeScript binary
resolver, Rust package validator, and artifact validation scripts consume
those derived lists. There is no separate host-specific promotion rule.
Normal snapshot and binding regeneration after an ABI bump is still
required; it computes the promotion without a manual list edit.

Scheduled deadlines are recorded in the snapshot and generated TypeScript
as `HOST_ADAPTER_KERNEL_EXPORT_LIFECYCLES`. The generator rejects missing
exports, invalid dates, and effective lists that disagree with a deadline.
Adding a future schedule is compatible; moving an interface into the
required list within the current ABI remains incompatible. Removing or
changing an existing schedule is also rejected as a no-bump change.
After promotion, retain its declaration rather than rewriting its history.

Interfaces declared `optional(...)` have no deadline and remain optional
across ABI bumps. Making a cursor interface required would establish that
host/kernel protocol as a baseline; it would not require a visible display
or enable unsupported rendering capabilities. A new required WebAssembly
host import is still an incompatible change: optional kernel exports and
required host imports have different instantiation requirements.

This scheduling mechanism does not migrate existing imports. Converting a
required host callback to an optional kernel-export interface is a separate
transport change, with its own capability negotiation and compatibility
validation.

The KMS cursor transport uses this mechanism: `kernel_kms_cursor_configure`
and `kernel_kms_cursor_read` are optional in ABI 50 and required from ABI
51. The current unpublished ABI 56 / host 3 family negotiates protocol 3,
whose 40-byte record includes exact master-lease and framebuffer identity.
Protocols 1 and 2 are refused; matching numeric versions alone do not admit
artifacts from an earlier source checkpoint. The `kms_cursor_transport`
snapshot section belongs to the kernel-host surface, leaving the program
contract digest unchanged. No cursor host import is required. See
[the cursor transport contract](architecture.md) for the record layout and
ownership rules.

Exit acknowledgement used it too, until host adapter 94 removed the export.
`kernel_publish_process_exit` was
optional in ABI 53 and required from ABI 54. Orphan adoption itself
happens inside the kernel; the export only lets init reap once the host
has seen an exit. A new host that loads an ABI-53 kernel built without
the export keeps that kernel's old behavior, with no adoption.
Reparenting changes what `getppid()` and `wait()` observe for orphans,
but no existing program depends on the old observations: they were the
unreapable-zombie gap, not a contract. The syscall numbers, marshalling,
and status encodings are unchanged, so existing binaries remain valid
and no `ABI_VERSION` bump is needed. See [orphan
adoption](architecture.md#orphan-adoption).

Host compatibility and local artifact admission are separate checks. The
local build stamps kernels and programs with a digest of the complete ABI
snapshot; runtime admission rejects differently stamped programs even when
the ABI number matches. An additive snapshot update therefore still needs
rebuilt guest artifacts under the current policy. Optional cursor exports
allow an older host adapter to instantiate the new kernel; they do not
bypass that program/kernel digest check. Cross-version host checks must
use guest artifacts stamped for the kernel being tested.

### Changes that require a version bump

There are two versions, one per audience (see [Which changes force a
program rebuild](#which-changes-force-a-program-rebuild)):

- `ABI_VERSION` is the program epoch. Every program carries it, so a bump
  rebuilds every program. It moves only for program-surface changes.
- `shared::abi::HOST_ADAPTER_VERSION` is the kernel-host version. The kernel
  records it in its host-adapter manifest and the host refuses any other
  value at boot, so a stale kernel/host pairing fails loudly. It moves for
  incompatible changes only the kernel and host can see: adding or changing
  a kernel host import, changing or removing a kernel export the host uses,
  changing host-adapter metadata (including making an optional export
  required), the export filter, or a kernel-host wire format (wakeup events,
  wait completions, the process-table snapshot, process-metadata kinds, the
  PCM transport). A semantic change to an existing kernel export bumps it
  too. Programs stay valid.

`check-abi-version.sh` enforces the split: a breaking change to a
`kernel_host` section passes without an `ABI_VERSION` bump only when
`HOST_ADAPTER_VERSION` changed, and a breaking change to a `program` section
always needs `ABI_VERSION`. An `ABI_VERSION` bump starts a new epoch for
everything.

Anything that could make an old compiled binary misbehave against a new
kernel requires an `ABI_VERSION` bump. Specifically:

- Removing, renaming, or reassigning a syscall number.
- Changing an existing syscall argument descriptor used by the host for
  pointer marshalling, including direction, size source, multipliers,
  fixed byte lengths, pointer nullability/requiredness, or return-value copy
  adjustments.
- Changing the channel header layout (field offsets or sizes in
  [`crates/shared/src/lib.rs`](../crates/shared/src/lib.rs)
  `channel` module).
- Changing the data-buffer size or the signal-delivery area layout.
- Adding, removing, or reordering fields of a marshalled `repr(C)` struct
  (`WasmStat`, `WasmDirent`, `WasmFlock`, `WasmTimespec`, `WasmPollFd`,
  `WasmStatfs`), or changing a field's type in a way that shifts offsets
  or span.
- Changing the required `wpk_fork_*` export names or the save-buffer /
  frame format emitted by
  [`wasm-fork-instrument`](fork-instrumentation.md) into every
  fork-using user program. The kernel does not read these exports
  directly, but the host runtime in `host/src/program/main.ts` does —
  a rename here silently breaks fork for every already-built binary.
- Changing the linked musl/glue syscall function types or argument-slot widths,
  including the wasm32 cancellation-point `__syscall_cp` path. These are not
  currently visible in the structural snapshot, but stale objects and archives
  can otherwise link with incompatible Wasm function signatures.
- Changing the name, version, encoding, or role semantics of the
  `kandelo.wpk_fork.capabilities` custom section. The host uses these claims to
  decide whether a main/side-module pair can safely coordinate fork replay and,
  in ABI 43, whether the artifact satisfies activation-state ownership.
- Renaming the ABI custom section or the process-expected globals.
- Changing the meaning of a syscall argument, errno, or blocking
  behavior without changing its signature. **This is not caught
  structurally — reviewers must flag it and bump anyway.**

The fork-capability section has an explicit ABI transition rule. ABI 16 accepts
an absent section through the pre-existing five-export fallback, while treating
a present marker as authoritative. ABI 17 was intentionally skipped; ABI 18
was the first epoch above 16 and made the role marker mandatory. ABI 43 adds
`FORK_CAP_ACTIVATION_STATE_SAFE` and requires it on every fork-instrumented
main or side module. An ABI 42 artifact does not become ABI 43-compatible by
copying the new capability byte: the embedded ABI version and the capability
contract are validated together.

ABI 26 also makes `kernel_get_process_exit_signal` a required host-adapter
export. The host uses the query unconditionally to distinguish signal death
from ordinary high exit statuses, so a kernel without it must fail manifest
validation rather than silently treating the process as live.

ABI 31 makes `kernel_prepare_write_operation` required. Host-backed writes use
that preflight unconditionally before splitting one guest operation into
scratch-buffer chunks, so a kernel without it must fail manifest validation
rather than bypassing operation-wide file-size enforcement.

ABI 39 makes `kernel_posix_timer_fire` required. The host uses it for every
host-scheduled POSIX timer expiration so the kernel can preserve exact
`SIGEV_THREAD_ID` targets, `SI_TIMER` metadata, overruns, and signal-wait wake
selection. A kernel without it must fail manifest validation rather than fall
back to process-wide delivery.

ABI 40 moves advisory file-lock authority into the Rust kernel. It removes the
required `host_fcntl_lock` import and the public host-package `SharedLockTable`
API, distinguishes lock conflicts (`EAGAIN`) from bounded-manager exhaustion
(`ENOLCK`), and adds exact `FileId` plus machine-wide `OfdId` state to fork/exec
serialization version 12. Kernels, hosts, libc, guest programs, packages, and
VFS images from ABI 39 must be rebuilt rather than mixed with ABI 40 artifacts.

Pure internal refactors (renaming a kernel-side function, reorganizing
a source file, tightening a bound in a non-ABI type) are *not* ABI
changes and do not require a bump.

The following snapshot changes are backward-compatible additions and do
not require an `ABI_VERSION` bump:

- Adding a new named syscall number while leaving every existing syscall
  entry unchanged.
- Adding a new host-intercepted syscall number while leaving every
  existing host-intercepted entry unchanged.
- Adding a new kernel-wasm export while leaving every existing export's
  kind, signature, type, mutability, and tracked value unchanged.
- Adding a new marshalled struct name while leaving every existing
  marshalled struct layout unchanged.
- Adding a syscall argument descriptor for a syscall that previously had
  no descriptor, while leaving every existing descriptor unchanged.
- Adding the initial `host_adapter` snapshot section or adding new
  optional host-adapter metadata while leaving required existing fields
  unchanged.
- Adding a new named VFS metadata category, such as `statfs_flags`, while
  leaving every existing VFS metadata category unchanged.

These additions still require regenerating and committing
`abi/snapshot.json`. They do not permit older kernels to run newer
programs that require the new surface; they only permit older programs
to keep running on newer kernels in the same `ABI_VERSION` epoch.

### ABI 41 fork-continuation reserve

ABI 41 increases each fork-continuation save buffer from 16 KiB to 60 KiB.
The reserve occupies the upper part of an existing 64 KiB scratch page and
leaves a 4 KiB prefix for host-owned control metadata. It covers the measured
49,232-byte Bash continuation with 12,208 bytes of headroom while
retaining truthful post-unwind detection for continuations above the fixed
bound.

The host passes the buffer's absolute address to every instrumented main
module, pthread worker, and fork-capable side module; neither that address nor
the capacity is baked into instrumented code. ABI 39 and 40 programs still need
rebuilding because the public process-memory layout belongs to ABI 41. ABI 41
candidate programs created before publication remain mechanically valid when
only this host-supplied reserve grows and the frame format stays unchanged.

### ABI 42 kernel-owned task identities and scalable fork continuations

ABI 42 makes the Rust `ProcessTable` the sole authority for process and thread
identities. One monotonically increasing positive signed task-ID sequence starts
at 100 and serves top-level process creation, fork, non-forking `posix_spawn`,
and thread-style clone. IDs are not reused after process reaping or thread exit;
allocating `i32::MAX` succeeds, and only the following allocation returns
`EAGAIN`. PID 1 is created separately as the synthetic init reservation and
never names a user Wasm worker.

The kernel implementation enforces that ownership with a linear
`AllocatedTaskId`: only `ProcessTable` can mint one, and production `Process` or
`ThreadInfo` construction consumes it. PID, TID, and thread-membership views are
not mutable outside that path. Caller-selected constructors remain test-only,
and fork deserialization restores non-identity state into an already-authorized
child instead of constructing a PID from serialized or host input. These are
internal Rust invariants rather than additional Wasm exports.

The kernel creation exports now return their assigned identities:
`kernel_create_process()` takes no PID, and
`kernel_create_process_with_stdio(stdin_kind, stdout_kind, stderr_kind)` takes
only stdio kinds. `kernel_fork_process(parent_pid, caller_tid)` takes no child
PID and returns the allocated child. The new
`kernel_spawn_process(parent_pid, caller_tid, blob_ptr, blob_len)` signature
likewise names the already-existing calling task, not a proposed child
identity. The kernel validates that `caller_tid` is the parent's live main task
or one of its live kernel-allocated threads before either operation; an unknown,
stale, or cross-process caller returns `ESRCH`. The caller-selected
`kernel_init(pid)` and `kernel_init_from_fork(..., child_pid)` constructors are
removed. Host `createProcess` asks the kernel for an identity, while
`registerProcess` only attaches memory, channels, and worker metadata to
existing kernel state; no host allocator or task-ID watermark remains.
Thread-style clone likewise validates its bound caller against the owning
process before consuming a task ID. The host adapter manifest and kernel
artifact gates require the create, fork, spawn, exact exec, and thread-exit
exports, so a stale kernel cannot defer a missing authority or lifecycle path
until the first child, exec, or thread exit.

Exec is an exact-caller two-step operation. The required
`kernel_exec_prepare(pid, caller_tid)` export validates the live task and
applies deferred file actions before the irreversible transition. The required
`kernel_exec_setup_for_thread(pid, caller_tid)` export performs the in-place
exec reset while preserving the calling task's mask and directed signal state.
The required `kernel_thread_exit(pid, tid)` export removes only that process's
exact live thread; unknown, already-exited, and cross-process TIDs return
`ESRCH` rather than falling back to a host-side lifecycle decision.

Fork and spawn use the validated caller identity to select the calling task's
blocked signal mask. A fork child inherits that mask, and a spawn child inherits
it unless `POSIX_SPAWN_SETSIGMASK` supplies a replacement. The obsolete
`kernel_reset_signal_mask` export is removed; clearing the fork child's mask in
the host would violate pthread-fork semantics. On the child rewind path, libc
refreshes the copied pthread TID from the kernel through `set_tid_address`
before returning from `fork()`.

Channel identity binding is kernel-validated in the same epoch.
`kernel_set_current_tid(pid, tid) -> 0 | -errno` replaces the former unchecked
one-argument setter. It accepts only the process's main task or a thread that
the same `ProcessTable` has already allocated for that process; a host cannot
invent a TID or bind one process's channel to another process's task. The
read-only `kernel_validate_task(pid, tid)` export lets the host validate channel
registration without installing dispatch authority. Clone callbacks attach a
mailbox by consuming a one-shot host transport proof whose immutable PID/TID
pair comes from that exact kernel clone result. The public attachment path does
not accept a numeric TID, and rejects proof replay, duplicate offsets, duplicate
TID ownership, and attempts to substitute a different valid sibling task. A
successful `kernel_set_current_tid` binding authorizes exactly one
`kernel_handle_channel` call and is cleared after every return. Because
the reusable kernel's exit transaction returns through the dispatcher, its
normal epilogue restores the kernel shadow stack and clears that binding. The
separate guest `kernel_exit` import traps only after the host completes the
exit-channel handshake, preserving `_exit`'s non-returning program contract
without trapping the reusable kernel instance. Missing, rejected, stale, or
exited task bindings fail closed with `ESRCH`; no PID-only ambient selector
remains.

ABI 42 host runtimes also accept the deliberate trap emitted by older ABI 42
kernels after a committed exit, but still require authoritative `Exited` state
before publishing success. This preserves old/new host-kernel compatibility
while fixed kernels return through their shadow-stack epilogue.

All host-initiated guest mutations that previously depended on such a selector
now carry their authority explicitly. `kernel_dequeue_signal(pid, tid,
out_ptr, out_capacity)`, `kernel_wait_child_poll(parent_pid, caller_tid,
target_pid, event_mask, flags, out_ptr, out_capacity)`, and
`kernel_prepare_write_operation(pid, tid, fd, offset, len, positioned)`
validate the exact live caller before consuming signal or wait state or
applying write-limit side effects. Guest SysV shared
memory calls use `kernel_ipc_shmat_for_task(pid, tid, ...)` and
`kernel_ipc_shmdt_for_task(pid, tid, ...)`; lifecycle-only inheritance,
rollback, and teardown use the separate explicit-process
`kernel_ipc_shmat_for_process` and `kernel_ipc_shmdt_for_process` exports.
The former `kernel_set_current_pid` export is removed.

ABI 43 also moves host-bridged TCP listener selection into the process table.
`kernel_pick_tcp_listener_target(port, exclude_pid, out_ptr, out_capacity)`
writes one little-endian `{ u32 pid, i32 fd }` record into eight bytes of kernel
scratch when `out_capacity` is exactly eight and returns `1`, returns `0` when
no live listener exists, or returns a negative errno. Rust filters
authoritative process, descriptor, open-file-description, and socket state and
owns the per-port round-robin cursor. The
shared Node/browser host retains only the platform listener objects, stable
accept-wakeup identities, and their lifecycle mirrors.

Process teardown in ABI 43 also consumes platform-timer cleanup from Rust via
`kernel_take_process_timer_cleanup(pid, out_ptr, out_capacity)`. Each bounded
little-endian list begins with `{ u32 cancel_alarm, u32 posix_count }` and is
followed by `posix_count` timer IDs. Rust clears exactly those process-owned
identities before a parent can reap the zombie; the shared Node/browser host
uses the detached list only to cancel its `setTimeout`/`setInterval` handles.
An oversized list returns `ERANGE` without consuming any Rust state. The host
may use its remaining handle maps only at that bounded-output fallback or after
Rust reports `ESRCH`, which is the explicit post-reap worker-detachment
boundary.

ABI 43 publishes the existing kernel wake stream as the generated
`wakeup_event_wire` contract. Each packed record is five bytes: a
little-endian `u32` identity followed by a one-byte reason bitset. Rust owns
the offsets and the readable, writable, accept, datagram-writable,
process-stopped, process-continued, and advisory-lock bits. The shared
Node/browser host decodes the stream only through generated constants before
rescheduling its platform-owned retry queues. This metadata adds no extra
host-to-kernel call; it makes the already-observable stream explicit in the
ABI snapshot.

`kernel_take_pty_readiness_changed() -> u32` is an additive kernel export.
It returns 1 once for coalesced PTY queue/mode/hangup readiness changes, then
0 until another change occurs. It adds no fields or reason bits to the packed
wake stream and changes no guest syscall signatures or layouts. Existing
hosts retain their readiness retry timers; updated hosts consume the
notification under the same entry gate as the packed stream. The existing
ABI version is retained because guest calling conventions remain compatible.
The strict snapshot-digest gate still requires artifacts stamped against the
previous snapshot to be rebuilt through the normal package/fixture path.

The pending ABI 43 contract additionally makes the Rust `Process` authoritative
for each System V shared-memory attachment's process address, segment id, and
size. After the host has materialized an attachment and its byte-coherence
mirror, it commits that identity through
`kernel_ipc_shm_record_mapping_for_task(pid, tid, addr, shmid, size)`. Fork
materialization uses the corresponding `for_process` form because the child
does not have a running guest task yet. `shmdt` first calls
`kernel_ipc_shm_lookup_mapping_for_task(pid, tid, addr)`, whose nonnegative
`i64` result packs the size in the upper 32 bits and shmid in the lower 32
bits; negative values are negated errno values. After publishing dirty bytes,
the host calls `kernel_ipc_shmdt_addr_for_task`; lifecycle rollback and teardown
use `kernel_ipc_shmdt_addr_for_process`. The older segment-id detach export is
used only to roll back a `shmat` that acquired `nattch` but failed before an
address record could be committed.

These address records are not serialized in the ordinary fork wire image.
The existing host inheritance transaction records each child attachment only
after `shmat` succeeds and rolls back by exact address before publishing child
bytes. Successful exec drains the records and decrements `nattch` in Rust at
the irreversible image commit; failed exec leaves both records and host byte
mirrors intact. Process removal provides the final Rust-owned cleanup path.
The host mirror remains necessary because separate WebAssembly memories do not
share physical bytes, but it no longer determines attachment identity or
lifetime.

The Rust kernel Wasm's obsolete direct `kernel_fork` export and its
host-supplied `host_fork` and `host_clone` imports are also removed. Guest libc
still imports `kernel_fork` from its process-worker adapter; that adapter routes
the request through the centralized host, which calls
`kernel_fork_process(parent_pid, caller_tid)` and uses the PID returned by
`ProcessTable`.

Exact-thread signal delivery is strict in ABI 42. `tkill` and `tgkill` deliver
only to a retained live task record in the calling process. TID 0 and unknown
or exited TIDs return `ESRCH`; they are not reinterpreted as process-wide
signal requests. Cross-process exact-thread delivery remains unsupported.
Machine-wide `kill` target selection, including process groups and `kill(-1)`,
now runs entirely against `ProcessTable`; the former `host_kill` import and
host-side `DeliverSignalMessage` routing path are removed.

These removals and signature/return-semantics changes, including task
creation, `kernel_set_current_tid`, signal dequeue, child wait, write prepare,
SysV attachment, exact exec, and exact thread exit, are incompatible kernel
Wasm changes. Kernels, hosts, packages, guest binaries, and VFS images from
ABI 41 must be rebuilt rather than mixed with ABI 42 artifacts.
#### Scalable fork continuations

ABI 42 replaces the fixed-capacity contiguous save buffer with dynamically
mapped linked chunks. Instrumented modules carry the strict version-1
`kandelo.wpk_fork.linked_frames` descriptor and import
`env.__wpk_fork_frame_reserve`, `env.__wpk_fork_frame_commit`, and
`env.__wpk_fork_frame_next`. The host validates the descriptor, owns chunk
allocation and cleanup, and rejects incomplete or stale instrumentation.

The transition is incompatible: generated postambles depend on
reserve-before-write and commit-after-write semantics, replay uses a validated
linked-node order, and instrumented modules require the seven-export control
set including `wpk_fork_abort_begin` and `wpk_fork_abort_end`. The old
channel-adjacent area is only an active-root handoff anchor. ABI 41 and older
programs must be rebuilt with the ABI 42 instrumenter, and package/VFS
artifacts must be rebuilt from source for the new ABI epoch.

Version 1 keeps inherited chunks at the parent's virtual addresses in the
child. Relocating and rebasing a serialized continuation is not part of this
ABI. The linked descriptor requires transactional-node and abort-unwinding
flags. A typed allocation failure before unwind returns its errno directly; a
later failure enters `ABORT_UNWINDING`, reconstructs the committed inner
frames, releases the partial continuation, and returns the errno from the
original `fork()` call without terminating the parent.

### ABI 43 activation-owned fork replay

ABI 43 batches two incompatible platform contracts: activation-owned fork
replay and capacity-bound kernel scratch transfers. The replay contract closes
the remaining dependency on mutable state in the parent Wasm instance. A fork
child receives copied linear memory but a newly instantiated module, globals,
tables, exception tags, and host Store. Module-static reference tables
therefore cannot prove that a replay value survived fork.

Every ABI 43 fork artifact carries the version-1
`kandelo.wpk_fork.capabilities` section with
`FORK_CAP_ACTIVATION_STATE_SAFE`. Instrumentation, package guards, Node and
browser executable resolution, worker launch, pthread launch, and side-module
loading treat the capability as part of the artifact contract. Missing,
duplicate, malformed, unknown-version, unknown-bit, or safety-bit-free
capabilities fail before execution.

ABI 43 also gives the process fork import an explicit transaction mode.
`kernel.kernel_fork` changes from `() -> i32` to `(i32) -> i32`, where mode 0
is ordinary fork and mode 1 is vfork. The process Worker maps those modes to
`SYS_FORK` and `SYS_VFORK`, carries the selected mode through capture, parent
replay, abort replay, child launch, and Worker initialization, and rejects a
different mode at the inherited call site. The centralized host passes the
same mode to the incompatible
`kernel_fork_process(parent_pid, caller_tid, mode)` export; Rust rejects any
unknown value with `EINVAL`. Artifact admission requires the exact import
signature, and the ABI snapshot owns both values.

For mode 1, the instrumented process Worker also places the exact aligned
private-prefix bytes in host-intercepted `SYS_VFORK` argument 0 and the
page-rounded reference/exception scratch high-water in argument 1. The host
admits at most 61,440 prefix bytes and 65,536 scratch bytes and returns
`EAGAIN` before the Rust child allocation when either bound is exceeded. This
is an ABI 43 semantic channel contract: it changes no syscall number, linked
frame encoding, kernel import/export signature, or structural snapshot field.
Ordinary `SYS_FORK` keeps all six arguments zero.

Mode 1 now selects the shared-memory vfork lifetime. A separate child Worker
retains the parent's existing `Shared WebAssembly.Memory`; it constructs no
child process Memory and copies no address-space bytes. The child receives a
private syscall channel, bounded replay workspace, Wasm instance, loader, and
continuation controller. The asynchronous import keeps only the calling parent
thread parked until successful exec commit or exact `_exit()`/signal/trap
teardown, while sibling pthreads remain runnable. Failed exec returns to the
child without ending the lifetime. Ambiguous forced termination contains the
whole shared address space rather than publishing an unsafe parent return.
Ordinary fork behavior is unchanged.

The exact-generation lifetime records and Node/browser Worker messages used to
coordinate launch and teardown are host-private protocol, not persisted guest
ABI. No new linked-frame field, marker getter, or public kernel export was
needed beyond the ABI 43 mode-aware import/export and bounded workspace
arguments described above. Release still requires the broader conformance,
upstream CRuby, and resident-memory proofs; those gates do not alter
the structural ABI decision.

The instrumenter also rejects any input that already carries fork control
exports, linked-frame imports, or fork metadata. This prevents a transformed
ABI 42 module from being run through the ABI 43 tool merely to acquire the new
safety claim; package builds must instrument raw linker output.

The frame contract remains version 1 and keeps its existing 16-byte header.
Offset `+8` carries the exact dynamic catch selector and the formerly
reference-stash-related word at `+12` carries a process reference-vector
ordinal. The instrumenter no longer creates
`_wpk_fork_funcref_stash`, `_wpk_fork_externref_stash`, or
`_wpk_fork_exnref_stash`.

Live reference locals, parameters, call operands/results, `call_ref` callees,
mutable reference globals, typed table entries, and complete exceptions use
one process-owned KFRV (Kandelo Fork Reference Vectors) list, named by the KFMS
(Kandelo Fork Module State) arena and copied through linear memory. Only the
kernel reads and writes the list, so its layout is not part of the program ABI
([how references are saved](fork-instrumentation.md#how-references-are-saved)).
Function/static-root catalogs reconstruct fresh instance-local identities;
typed GC recipes preserve concrete layout, cycles, aliases, and externalized
views. Materialization also re-registers weak constructor provenance for the
new object, including packed segment operands and nullable recipe-zero seeds,
so that the child can itself become the parent of a later fork. A value of the
host has no recipe: a program that holds one cannot fork.
Generated module-state helpers restore globals, table length/content, and
segment lifetime before frame replay. A generation-published sparse table
journal keeps pthread and late-dlopen replicas coherent without copying
WebAssembly functions or `exnref` values through JavaScript.

ABI 43's POSIX dynamic-loader path is staged and non-reentrant.
`__wasm_dlopen_prepare` validates and owns a private transaction without
entering Wasm. Each `__wasm_dlopen_next` advances host-only
compilation/instantiation as needed and returns one initializer table entry.
Instrumentation removes the native start section and exposes its initialization
as an explicit bootstrap stage, so instance construction cannot run that guest
path; libc invokes each returned entry only after the import returns.
Instrumentation lowers the historical canonical two-, four-, and five-argument
`__wasm_dlopen` imports to the same protocol before computing fork
reachability. The two-argument form retains its historical
`dlopen:<buffer-address>:<byte-length>` identity. The original imported
function identity becomes a local tail adapter, preserving table and `ref.func`
aliases without leaving a host callback under initialization.
Artifact publication and host launch reject an ABI 43 safety claim if the
legacy import or a native start section remains. Input modules may use a start
section, but an accepted completed transform must expose it only through
`wpk_fork_module_bootstrap`. The lower-level `DynamicLinker.dlopenSync()`
driver is an embedder API, not an accepted process import. The process Worker
must perform final instantiation and Store-local function/tag registration
even when kernel policy coordinates the load, because those identities cannot
be cloned from the kernel Worker.

ABI 43 also assigns channel-header offset 68 to `request_flags`.
`REQUEST_FLAG_DEFER_SIGNAL_DELIVERY` marks a request whose completion is
consumed by process-worker JavaScript rather than libc's ordinary post-syscall
signal trampoline. The kernel leaves a caught signal pending for such a
completion instead of dequeuing it into a channel record that JavaScript
cannot deliver. After `fork`, `clone`, or a staged-loader import returns, libc
issues a side-effect-free `getpid` checkpoint through the ordinary channel
path; that completion owns normal handler delivery and signal-mask restoration.
The flag occupies bit 2. Bits 0 and 1 independently record cancellation-point
membership and cancellation-wake authority, so all three meanings can be
preserved in one captured request snapshot. The flag changes neither the
continuation encoding nor any activation's frame size.

Statically tagged scalar `Catch`/`CatchRef` arms serialize their exact selector
and maximum live scalar tag tuple. During rewind the tool executes `throw` with
that reconstructed payload; the original clause creates a fresh
child-instance exnref. Reference/vector payloads, `CatchAll`, `CatchAllRef`,
and normalized legacy-EH cleanup paths use the
complete-exception recipe and likewise throw inside Wasm. Transaction cleanup
clears temporary tables and roots after replay or abort.

The capability therefore attests to present reconstruction machinery, not a
conservative source-shape rejection pass. Valid reference-bearing code outside
the fork closure remains unmodified; valid reference-bearing code inside the
closure receives the typed ownership path. Artifact validation still rejects
malformed/version-mismatched contracts and pre-instrumented ABI 42 input before
execution.

This is an incompatible artifact epoch even though the linked-frame descriptor
version is unchanged. All fork-instrumented programs, side modules, package
archives, binary indexes, shell closures, and VFS images must be rebuilt from
source. Existing C++ modern-EH outputs that retain exnref locals or use
`CatchAllRef`, and the Dash `expandstr` cleanup path, are supported rebuild
inputs through those recipes; they are not candidates for metadata relabeling
or package-specific bypasses. The ABI 43 development shell/rootfs closure can
be rebuilt from source. Broad package, index, shell, and image publication still
requires explicit release coordination. The exact archive-generation,
rootfs/image, and package sequencing and isolation boundary is recorded in
the [ABI 43 activation-state-safe artifact rebuild
plan](plans/2026-07-25-abi-43-activation-state-safe-rebuild-plan.md).

### ABI 43 capacity-bound kernel scratch transfers

PR #1097 merged as
`c7d039794a43788acfa0b0aea30a700c257f57cb` with ABI 42, and this work is
based on that exact merged result. ABI 43 is therefore required for the actual
incompatible export and wire changes below, including the added
`kernel_wait_child_poll` output-capacity argument. The version change is not
bookkeeping for generated constants. Exact final-head validation is a PR
readiness gate recorded with the commit SHA it actually exercised; this section
records the durable ABI contract rather than a mutable readiness claim.

ABI 43 makes variable-size host writes into reusable kernel scratch an
explicit ownership protocol. A host write is valid only after it
independently proves the caller source range, the kernel-owned destination
allocation, the allocation's declared capacity, the current kernel-memory
range, the allocation lifetime, exclusion of overlapping replacement, and
lossless wasm32/wasm64 pointer conversion. The fact that a destination range
fits somewhere in the kernel's total WebAssembly linear memory does not prove
that the Rust allocator assigned those bytes to the destination object.

Ordinary channel-sized transfers carry the kernel pointer and capacity
together in a host-side `KernelScratchRegion` and can be accessed only through
a synchronous lease. The `kernel_handle_channel` export now takes
`(channel_offset, channel_capacity, pid, retry_token)`; Rust rejects a capacity
other than the canonical complete channel allocation before decoding it. Token
zero starts an operation, while a positive token reactivates the exact
Rust-owned target retained for a represented retry. This signature change is
incompatible with an ABI-42 host or kernel.

ABI 43 also assigns the channel header's former four-byte reservation at offset
68 to generated `request_flags`. The cancellation-point and wake-authority
bits occupy bits 0 and 1. The deferred signal-delivery authority occupies bit
2. They are written before status publication, captured and cleared once by
the host, and retained with every asynchronous request snapshot. Unknown bits
and wake-without-cancellation-point fail closed. This is observable wire state,
not a host-only implementation detail.

`kernel_blocking_retry_token(pid, tid, syscall_nr)` returns the exact positive
token for a classified Rust target, zero for an authoritative host-only
snapshot, or a negated errno. `kernel_blocking_retry_release` consumes a
positive token. The trailing retry token on
`kernel_transfer_io_execute`, `kernel_transfer_channel_execute`,
`kernel_sendmsg`, and `kernel_recvmsg` prevents replay from resolving a numeric
fd, queue descriptor, or System V id that may have been closed and reused.
Completion and cancellation consume the token before the host deletes its
immutable snapshot.

Every generated pointer descriptor is explicitly and exclusively `required`
or `nullable`. Positive-extent null pointers fail unless the shared descriptor
permits null; an argument-sized null pointer with zero extent is canonicalized
to an allocator-owned empty range. The host pre-captures every caller-owned
`u32` used by a `Deref` size before planning any suballocation, then uses that
one value for both the dynamic buffer and its staged length record. Rust
validates the canonical ordered, aligned, non-overlapping descriptor layout
and the complete allocation range before dispatch. Because the generic wire
does not encode an unpadded capacity beside every descriptor, Rust cannot
independently detect a hypothetical staged-length change that stays within one
eight-byte alignment bucket; the exact capacity comes from the host's
pre-captured value under the single synchronous, non-reentrant lease. Adding a
second per-descriptor capacity would itself be a future ABI design change.

ABI 43 describes `getgroups` and `setgroups` through that generic pointer
table. Their count is a caller-native process-size scalar and their vector is
exactly `count * sizeof(gid_t)` bytes, bounded by `NGROUPS_MAX` before scratch
allocation. `getgroups` adds a generated return-value copy-out rule: the host
copies `return_value * sizeof(gid_t)` bytes, so a count-only query lends no
destination and a larger caller buffer keeps its unused tail. The public
`kernel_getgroups` export consequently takes only `(size, list)`; the former
host-selected capacity argument and special one-group handler are removed.

The same unpublished ABI 43 batch advances the exact fork and test-only exec
state record to version 15. After the parent identity it stores real,
effective, and saved UID; real, effective, and saved GID; an ordered bounded
supplementary-group vector; and the kernel-owned `secure_exec` bit. Versions
14 and 16, malformed counts, truncation, and trailing bytes are rejected
instead of reconstructed through a compatibility fallback. The complete
record is validated before the credential value or `secure_exec` is installed.

`prctl` deliberately has no generic pointer descriptor. Only `PR_SET_NAME` and
`PR_GET_NAME` interpret argument 1 as a required exact 16-byte scratch buffer;
other options preserve its low 32-bit scalar value. Treating that slot as one
shape for every option would either dereference a scalar or replace it with an
unrelated scratch pointer.

Large scalar and vector I/O uses a separate Rust-owned, single-use
reservation. `kernel_transfer_scratch_begin`,
`kernel_transfer_scratch_pointer`, and
`kernel_transfer_scratch_capacity` publish one initialized allocation only
while its positive token is `Reserved`. `kernel_transfer_io_execute` or
`kernel_transfer_channel_execute` consumes that token and enters
`Executing` before releasing the reservation mutex and calling any host
import. A normal return makes it `Ready`; `kernel_transfer_scratch_cancel`
then drops the allocation. The execute exports accept no host-selected
pointer, so allocation capacity cannot be separated from ownership.

ABI 43 also permits a narrower, read-only use while a transfer token remains
`Reserved`. `kernel_get_cwd`, `kernel_get_fd_path`, and
`kernel_get_dirfd_path` produce complete canonical path snapshots before an
asynchronous spawn, exec, or shared-mapping callback. A zero destination
capacity queries the exact byte length without dereferencing the pointer; a
positive short capacity returns `ERANGE` without writing. The host first tries
the ordinary region, reserves the exact required transfer capacity only when
needed, invokes the producer synchronously, detaches every byte, revokes the
region, and cancels the still-`Reserved` token. It does not call an execute
export for this case: the getter itself is the one Rust operation, and the
`Reserved` state already prevents another reservation from moving or replacing
the allocation.

Canonical CWD and descriptor paths are not limited to `PATH_MAX`. `PATH_MAX`
bounds one caller-supplied pathname; resolving that input against an
already-deep directory can create a longer internal absolute spelling.
Publishing a truncated prefix could select a different executable or mapping
backing. `kernel_get_dirfd_path` additionally requires the descriptor to name
a directory and returns `ENOTDIR` otherwise, while `kernel_get_fd_path`
retains the ordinary descriptor behavior required by `AT_EMPTY_PATH`.

A host-import trap can strand a reservation in `Executing`, where cancellation
must reject rather than free memory that a callback may still have partially
observed. The host therefore treats such a trap as a fatal kernel-generation
failure and admits no later ingress. This fail-closed lifetime rule, the
removed public raw scalar/vector exports, and the new required transactional
exports are incompatible ABI changes folded into the still-unreleased ABI 43;
they are not an additive ABI-42 extension.

Large `SYS_SPAWN` blobs use a Rust-owned reusable
`Vec<u8>` with a tokenized transaction:

1. `kernel_spawn_scratch_begin(minimum_capacity)` returns a fresh positive
   reservation token or a negated errno. Begin is nonblocking; mutex
   contention returns `EBUSY`.
2. `kernel_spawn_scratch_pointer(token)` and
   `kernel_spawn_scratch_capacity(token)` are read after begin; both return
   zero for a stale or non-current token or for mutex contention. The separate
   pointer-free
   `kernel_spawn_scratch_retained_capacity()` export reports the retained
   high-water allocation for diagnostics without granting write authority and
   likewise returns zero on contention.
3. The host proves the complete pointer-plus-capacity range and copies without
   yielding.
4. `kernel_spawn_reserved_process(parent_pid, caller_tid, token, blob_len)`
   consumes that exact token, parses into Rust-owned data, and releases the
   scratch lock before process-table work or host imports.
5. After every successful begin, the host calls
   `kernel_spawn_scratch_cancel(token)` in a `finally` block, including setup
   and copy failures. Success releases an unconsumed matching token; `EINVAL`
   means the never-reused token was already consumed or is stale. For the
   just-issued in-contract token after commit, the consumed case is expected.
   Commit and cancellation wait on the same no-host-import critical section,
   so both return with a definitive token state instead of stranding authority
   on transient contention.

Every large operation begins a new reservation even when the retained vector
already has enough capacity. Stale tokens, concurrent reservations, and
reentrant host operations cannot replace bytes being consumed. The previous
pointer-returning `kernel_spawn_scratch_reserve` interface and fixed
worst-case compatibility fallback are not part of ABI 43.

The same ABI 43 spawn transaction requires
`kernel_publish_spawn_child(parent_pid, child_pid)`. Rust marks a newly
reserved spawn child as unpublished, so wait selection cannot consume it while
the host performs asynchronous exact-target read, validation, compilation,
commit, and Worker launch. Publication verifies the exact parent/child pair,
clears that state once, and returns `-1` for a live child, zero for ordinary
exit, or the positive terminating signal. `-ESRCH` remains authoritative
child absence and is not a live sentinel; `-ECHILD` means the exact hidden
child remains owned but its bound parent is absent or has already exited, so
rollback must remove it.
The host publishes the successful spawn
result in the same serialized entry before waking queued waiters; failure uses
the existing exact removal path and also wakes them. That detached completion
does not depend on the parent mailbox registration remaining live, while every
parent-memory write still requires the exact active channel. No older export can own
that atomic boundary: target commit necessarily precedes a fallible Worker
launch, and process removal is the opposite, failure-only transition. This is
an additive structural change to the still-unpublished ABI 43 export set, so
the ABI snapshot and generated host manifest carry it without inventing ABI
44 or permitting a fallback.

ABI 43 requires `host_pread` and `host_pwrite` so positioned regular-file I/O
keeps a signed 64-bit offset lossless and does not mutate a shared
open-file-description cursor through seek emulation. It also requires the
paired append imports. `host_append(handle, pointer, length, limit_lo,
limit_hi)` performs one EOF/limit/write transaction, and
`host_append_position(handle, written)` consumes the matching one-shot ending
offset. Rust validates the returned prefix and ending position before
publishing its cursor. A backend that cannot provide this exact outcome must
return `EOPNOTSUPP` before mutation.

ABI 43 also makes System V IPC control-structure sizing explicit. Required
pointer-width queries report the target musl layouts: `msqid_ds` is 96 bytes
on wasm32 time64 and 120 bytes on wasm64 LP64, `semid_ds` is 72/88 bytes, and
`shmid_ds` is 88/112 bytes. The process width is authoritative even when it
differs from the kernel Wasm width. The host stages `msgctl`/`shmctl`
`IPC_STAT` and `IPC_SET` according to the command and carries that width in its
private sixth kernel-dispatch slot. The required
`kernel_semctl_array_bytes(pid, tid, semid, command)` export performs the
permission-aware GETALL/SETALL size preflight; the host does not substitute a
read-only `IPC_STAT` query for a write-only SETALL operation. (ABI 46 moves this marshalling into the kernel and
removes the sizing exports and the private sixth-slot width; see "ABI 46".)

Generated process-layout descriptors apply the same caller-width rule to
`stack_t` (12/24 bytes), the kernel-facing four-native-`long` `itimerval`
(16/32), `mq_attr` (32/64), `sigevent` (64/64), `statfs` (88/120), and
`sysinfo` (312/368), and `siginfo_t` for `rt_sigqueueinfo` (128/128). The host
stages exactly the selected record and carries the process width in its
private sixth dispatch slot. Rust rejects any other width and parses or
serializes the exact bounded slice; padding and reserved output bytes are
initialized. This prevents the kernel Wasm's own wasm32 data model from
truncating a wasm64 process record. Fixed generated descriptors separately
carry `stat` (112 bytes) and `sched_param` (48 bytes); those records do not use
width selection or the private process-width slot.

The channel `setsockopt` path uses the otherwise private sixth dispatch slot
for the same independently known caller width. The generated native
`group_req` layout is 132 bytes with its group at offset 4 on wasm32 and 136
bytes with its group at offset 8 on wasm64; `group_source_req` is 260/264
bytes with its source at offset 132/136. Rust accepts only widths 4 and 8.
Neither `optlen` nor padding bytes may select a data model. The public
five-argument `kernel_setsockopt` export is structurally unchanged and uses
the kernel's native width for direct calls; only channel dispatch consumes the
host-private width. Adding the generated layout constants and correcting this
interpretation remain part of unpublished ABI 43 and do not create ABI 44. (ABI 46 replaces the private sixth-slot width with
the process's registered pointer width.)

Signal and timer transport also change incompatibly in ABI 43. The
`kernel_timer_create` export grows from three arguments to
`(clock_id, sigevent_ptr, timerid_ptr, process_pointer_width)`, and its second
argument names the complete generated caller-native 64-byte `sigevent` instead
of a private four-`i32` prefix. The channel signal-delivery record grows from
44 to 56 bytes, while its reserved area grows from 48 to 56 bytes. Its
`si_value` slot is an unaligned eight-byte raw `union sigval`; wasm64 delivery
preserves all bits and wasm32 delivery uses the target-native low 32 bits.
`kernel_dequeue_signal` and `kernel_wait_child_poll` each gain an explicit
output-capacity argument so validation happens before either operation consumes
kernel state. POSIX message-queue notification now queues the authoritative
`SI_MESGQ` record in Rust, including the full raw value and sender credentials;
the eight-byte host record only tells the host which task to wake. These are
observable export and wire changes, not generation-only bookkeeping.

The ABI 43 required host-adapter export set retains the ABI 42-required
`kernel_spawn_process` and adds
`kernel_blocking_retry_release`,
`kernel_blocking_retry_token`,
`kernel_commit_process_exit`,
`kernel_get_cwd`, `kernel_get_dirfd_path`, `kernel_get_fd_path`,
`kernel_msqid_ds_bytes`, `kernel_semctl_array_bytes`,
`kernel_semid_ds_bytes`, `kernel_shmid_ds_bytes`,
`kernel_process_metadata_begin`, `kernel_process_metadata_cancel`,
`kernel_process_metadata_commit`, `kernel_process_metadata_stage`,
`kernel_set_cwd`,
`kernel_spawn_reserved_process`,
`kernel_spawn_scratch_begin`,
`kernel_spawn_scratch_cancel`, `kernel_spawn_scratch_capacity`,
`kernel_spawn_scratch_pointer`, and
`kernel_spawn_scratch_retained_capacity`, plus
`kernel_transfer_channel_execute`, `kernel_transfer_io_execute`, and the four
`kernel_transfer_scratch_*` exports described above. The required capabilities
and synchronization semantics changed, so this is incompatible rather than
bookkeeping around additive constants. Kernels, hosts, packages, guest
binaries, and VFS images from ABI 42 must be rebuilt rather than mixed with
ABI 43 artifacts.

`kernel_enum_procs` keeps its existing two-argument export signature, but its
producer contract is now atomic and capacity-derived. Rust computes the
complete snapshot with checked arithmetic using the packed 36-byte
per-process header defined by
`wasm_posix_shared::process_snapshot_wire`, returns `ENOSPC` before any write
when the supplied allocation is short, and constructs only the exact required
output slice on success. Generated TypeScript constants and the ABI snapshot
pin the same count/header sizes and every field offset; the host fails closed
on a malformed later record instead of returning a valid prefix. This corrects
the former 40-versus-36-byte accounting mismatch and removes cross-language
layout duplication without granting authority from the remainder of linear
memory or introducing another ABI epoch.

ABI 43 has not been published as a compatibility epoch. The retry-token,
large-transfer, fatal-lifetime, positioned-I/O, and append corrections amend
that same pending ABI-43 contract and snapshot. They do not justify inventing
ABI 44 merely to preserve an unreleased draft, and they must not be hidden
under released ABI 42.

The pending epoch also makes ordinary mount state authoritative for set-ID
execution. A retained executable's owner and `S_ISUID`/`S_ISGID` bits produce
the effective-credential transition on every mount that does not report
`ST_NOSUID`, including a writable VFS image. There is no private product
capability, immutable-image exception, or first-party executable allowlist in
that decision. The host retains and revalidates the executable handle, bytes,
metadata, mount flags, and inode identity before the kernel commits the
transition. Existing ABI-43 binaries must be rebuilt with this final
unpublished execution contract; preserving the earlier draft would not justify
creating ABI 44.

The same pending epoch also makes process-startup argv/environment reads
complete-or-`ERANGE`. A zero destination capacity queries the exact immutable
entry length; a positive short capacity writes nothing, and an exact-capacity
retry must return the same complete length. The signed C/Rust result still has
the same Wasm `i32` function type, but the error semantics and rebuilt CRT are
an observable contract change. The CRT validates the generated 4,096/4,096
entry caps and pointer-width-aware 4 MiB representation before allocating
guest-process memory through ordinary `mmap`; it never clamps a count or
copies a prefix into fixed 64/128 KiB buffers. This semantic correction belongs
in unpublished ABI 43 rather than being hidden under released ABI 42 or
creating an ABI 44 for an unreleased intermediate draft.

The four metadata-transaction exports and cwd setter are required because
process registration uses them unconditionally. Begin returns a positive
process-bound token; each stage synchronously copies one capacity-checked
scratch entry into Rust-owned storage; commit swaps the complete argv and
environment pair without a fallible allocation or host import; and cancel
drops an uncommitted token without changing live metadata. A failed stage
permanently makes its token uncommittable. Partial replacement is not part of
the contract: the host supplies both vectors or neither, so its generated
count and aggregate `ARG_MAX` validation never ignores bytes preserved from
an earlier pair. This prevents both an allocation overflow and the subtler
clear-then-push failure in which a later `ENOMEM` exposed a live prefix. The
complete CWD, fd-path, and directory-fd-path getters are required
because relative spawn/exec and shared-mapping resolution cannot safely fall
back to a fixed or truncating query. A same-version kernel may not use the
historical aggregate argv setter or clear/push metadata exports, silently
ignore initial cwd, or omit one of those path queries: each fallback would
accept boot while losing the bounded, capacity-owned transfer and atomic
replacement contracts that ABI 43 advertises.

The authoritative platform and spawn-wire constants remain generated from the
Rust ABI sources. Moving identical constants to that generation path would not
by itself require a bump; the required transactional exports and semantics do.
Making each `WasmPosixKernel` wrapper a one-generation, one-shot initializer is
host-side lifetime hardening for cached scratch allocations. It changes no
kernel export, wire layout, manifest capability, or accepted guest limit, so it
does not require an additional ABI epoch beyond 43.
The option-sensitive `prctl` operation values and the fixed scratch widths for
thread names, Fcntl lock records, and signal masks likewise have one shared
Rust authority and generated TypeScript consumers. Centralizing those
unchanged values is bookkeeping, not another ABI change.
The channel-handler signature, exhaustive pointer-nullability semantics, and
option-sensitive `prctl` marshalling are also incompatible contract changes
within ABI 43, not bookkeeping-only generation changes. Buffer sizing was
selected first for ownership and lifetime correctness. Retained-capacity,
peak-memory, and timing comparisons are not ABI facts: exact baseline and
candidate source identities, runtime-artifact fingerprints, workloads, and
separate Node.js/real-Chromium results belong in the draft PR evidence ledger
after the candidate is frozen. No latency improvement or broad performance
no-regression is claimed here.

### ABI 44 device identity and the Wayland stack

ABI 44 exists because `WasmStat` changed shape: it grows from 88 to 96
bytes with a trailing `st_rdev: u64` (offset 88, the slot libc's
`struct kstat` already reserved). Virtual device nodes report a
Linux-encoded `dev_t` -- `/dev/input/event{N}` is char major 13, minor
64+N -- because the real libinput path backend is handed only a node's
`st_rdev` (`udev_device_new_from_devnum`) and must recover the node from
it. Every artifact built against ABI 43 must be rebuilt; strict
`__abi_version` equality already refuses to mix them.

The rest of the Wayland stack's contract changes ride the same epoch. The
structural ones are recorded in the snapshot; the semantic ones change
what an existing call returns, which the snapshot cannot see, so they are
listed here:

- **`SO_PEERCRED`** (`struct ucred {pid, uid, gid}`), with Linux's
  capture points: an accepted AF_UNIX stream socket reports the process
  that called `connect()`, the connecting socket reports the listener as
  of `listen()`, a socketpair and a listener report their creator, and a
  socket with no AF_UNIX peer reports `{0, -1, -1}`. Before this epoch
  the kernel did not implement the option: `getsockopt(SO_PEERCRED)`
  failed with `ENOPROTOOPT`.
- **evdev ioctls**: `EVIOCGPHYS`/`EVIOCGUNIQ`/`EVIOCGPROP` join the
  caller-length `E`-magic families that libevdev issues while it
  constructs a device.
- **`DRM_IOCTL_WPK_BIND_FOREIGN_TEXTURE`**: an in/out ioctl that binds a
  bo imported from another process as a GL texture on the caller's GL
  session (GPU compositing).
- **Blocking `read()` of `/dev/dri/card0`** with no event queued now waits
  for one (the host parks it until the vblank tick delivers flip
  completions), as Linux's `drm_read` does. It used to return 0 -- end of
  file -- which libdrm's `drmHandleEvent` took as "no event", so a program
  that page-flipped and then waited flipped again into `EBUSY`.
- **`lseek()` on a prime-bo fd** behaves like a Linux dma-buf: only
  offset 0 with `SEEK_SET` or `SEEK_END`, and `SEEK_END` reports the
  buffer's size. It used to fail as an unsupported seek.
- **epoll registrations** are keyed on (fd, open file description), as on
  Linux: one survives `close(fd)` while a `dup` keeps its description
  open, ends once the last fd to it closes, and a new file reusing the fd
  number is a separate registration. Before, a registration was keyed on
  the fd number alone and outlived its file. Epoll instances now also cross
  `fork()` and `posix_spawn()` with their registrations (the child's
  inherited epoll fd used to name no instance), and the host's `epoll_wait`
  evaluates the kernel's registrations instead of keeping its own mirror;
  the new `kernel_epoll_watched_fd(pid, index)` export lists the fds a
  parked wait registers wakeups on. Fork state moves to `FORK_VERSION` 16
  to carry the instances (and each socket's peer credentials).
- **An epoll fd inside `poll()` or another epoll** reports `POLLIN` when
  one of its registrations is ready, as on Linux (nesting is followed four
  levels deep). It used to report never ready, so an event loop that
  watches an inner epoll fd -- libinput's inside libwayland's -- never woke.
- **A PRIME buffer fd passed over `SCM_RIGHTS`** holds its own reference
  to the buffer while in flight, as a Linux dma-buf fd does. The sender
  may close its copy as soon as `sendmsg()` returns; that used to drop the
  last reference and destroy the buffer before the receiver imported it.

Each semantic change corrects behavior toward Linux without changing a
layout. They share this epoch rather than taking their own because a
binary built against ABI 43 cannot run against an ABI 44 kernel at all;
no artifact can observe the old semantics under the new number.

### ABI 45 the DRI desktop stack

The Hyprland-class compositor, the toolkit ports behind foot, Waybar and
mako, the Omarchy desktop shell, Qt with Quickshell, and ScummVM change
the kernel's host-facing contract, so they take a new epoch. Every artifact built against ABI 44
must be rebuilt.

Structural changes (recorded in the snapshot):

- **`host_gl_present` returns a status.** The kernel import changed from
  `(i32) -> ()` to `(i32) -> (i32)`, so a GPU-tier present can report
  failure to the guest's `eglSwapBuffers`. A host built for ABI 44
  provides the old signature and cannot instantiate this kernel.
- **GPU-tier buffer objects.** `DRM_IOCTL_WPK_CREATE_GPU_BO` used to fail
  with `ENOSYS`; it now allocates a bo backed by a host WebGL2 texture and
  framebuffer through the new `host_gbm_gpu_bo_create` import, and joins
  the ioctl contract table. Without a shared GL context (headless Node, or
  before the compositor's context exists) the host returns `ENOSYS` and
  the guest falls back to a CPU dumb bo.
- **`GLIO_CREATE_SURFACE` attributes** grow from 12 to 20 bytes: a
  reserved field names the bo whose framebuffer the window surface
  renders into.
- **A new `host_kms_connector_mm` import** reports the display's physical
  size, which `DRM_IOCTL_MODE_GETCONNECTOR` now returns in
  `mm_width`/`mm_height` (they were always 0). A host built for ABI 44
  lacks the import and cannot instantiate this kernel. Host imports are not
  in the structural snapshot, which is why this is listed by hand.
- **`kernel_swap_poll_sigmask` / `kernel_restore_poll_sigmask`** exports
  let the host hold an epoll_pwait signal mask for the whole wait. The
  host still runs epoll_pwait itself (it converts the wait to poll
  retries), so without them the mask argument would be ignored and a
  signal the caller unblocks only inside the wait would never arrive.

Semantic changes (not visible to the snapshot):

- **epoll_pwait's signal mask covers the whole wait,** and a signal that
  the mask allows ends a parked wait so its handler runs. Before, a
  thread parked in epoll_pwait never saw a signal until the wait ended
  on its own (foot reaps children with SIGCHLD from exactly that wait).
- **SA_RESTART alone decides** whether a wait interrupted by a handler
  restarts; a handler without it now makes the call fail with `EINTR`.
- **sendmsg and recvmsg gather every iovec,** not only the first.
- **A new thread's initial stack pointer is 16-byte aligned,** which C++
  and varargs code require.
- **The GL command stream gains three ops and a query:**
  `OP_DETACH_SHADER`, `OP_VERTEX_ATTRIB_4FV`, `OP_DELETE_FRAMEBUFFERS` and
  `QOP_GET_SHADER_PRECISION_FORMAT` (`crates/shared` `gl` module,
  `libc/glue/gl_abi.h`). A guest GLES library that emits them needs a host
  that decodes them.
- **`/dev/input/event1` is an absolute pointer.** It no longer advertises
  `REL_X`/`REL_Y` (only the wheel axes stay relative), so consumers such as
  SDL's evdev backend read its `EV_ABS` positions, and its `EVIOCGABS`
  range follows the connector mode the display advertises. Before, the host
  faked absolute positions by pegging a relative cursor to the origin.
- **`inotify_init`, `inotify_add_watch` and `inotify_rm_watch` fail with
  `ENOSYS`.** They used to succeed with an fd that never delivered events,
  which kept Qt's and glib's file watchers from taking their polling
  fallback.
- **A `MAP_FIXED` mapping inside an existing mapping carves it,** leaving
  the rest of the old mapping in place, rather than evicting the whole
  mapping.

These share one epoch because a binary or host built for ABI 44 cannot
run against an ABI 45 kernel at all.

### ABI 46 fork metadata that survives wasm-opt

Fork instrumentation used to be the last step before a binary shipped.
From ABI 46 the instrumenter runs `wasm-opt -O2` over its own output,
which shrinks the code section of every measured program by 3–6% (see
"Optimization around instrumentation" in
[fork-instrumentation.md](fork-instrumentation.md)). wasm-opt is free to
delete imports nothing calls and to renumber the rest, so this epoch
removes the instrumenter metadata's dependence on import positions. Every
fork-instrumented artifact built against ABI 45 must be rebuilt.

Structural changes (recorded in the snapshot):

- **`kandelo.wpk_fork.imported_globals` and
  `kandelo.wpk_fork.imported_tables` move to format 2.** Each record's
  word at offset 20 used to hold the import's position in the import
  section. It is now reserved and must be zero. Hosts find the import by
  its kind, module name and field name instead. If several imports share
  that identity, the k-th record pairs with the k-th such import, and the
  counts must agree. A format 1 section fails validation.

Semantic changes (not visible to the snapshot):

- **Fork-runtime imports are optional when absent and exact when
  present.** Instrumentation is proven by the capability section, the
  `wpk_fork_*` control exports and the descriptors, which wasm-opt keeps.
  Imports are not: a module cannot use an import it does not declare, and
  wasm-opt removes the ones nothing calls. Two rules remain. The
  linked-frame core (`__wpk_fork_frame_reserve`, `commit`, `next`) is
  all-or-nothing, and a module with those frame imports must import the
  private unwind tag, because every instrumented frame catches it. A module
  with no fork-path frames of its own (it only re-exports `env.fork`, or
  wasm-opt removed every fork-path function) imports neither. Previously
  hosts, the shell guards and package publication required every
  `__wpk_fork_*` import, the resume table and the activation global, and
  required the frame core whenever fork was imported.
- **Instrumented modules declare every Wasm feature they use** in
  `target_features`. The instrumenter scans its output (operators, value
  and block types, memories, tables, tags) and adds what is missing. Its
  reference codecs use GC instructions such as `ref.test (ref i31)`,
  exception codecs return tuples (multivalue), and shared memories get
  atomic guards; wasm-opt enables only the features a module declares, so
  without the declaration it rejected every instrumented module.

Fork sinks (prototype; see
[plans/2026-10-02-fork-sinks.md](plans/2026-10-02-fork-sinks.md)) share
this epoch:

- **New optional import `env.__wpk_fork_boundary`, new export
  `wpk_fork_resume_sink(i32)`, and a new custom section
  `kandelo.wpk_fork.boundaries`** (`KFSB`, format 1: a count, then one
  record per boundary of a frame ordinal and a thunk-signature index).
  They are present only when the instrumenter found a boundary. A
  boundary is a function whose child, after fork, never returns to its
  caller.
- **Fork can complete below `_start`.** The parent's unwind stops at the
  deepest boundary on the stack. That function calls
  `__wpk_fork_boundary`, during which the host seals the capture, sends
  `SYS_FORK` and begins parent or abort replay. It then restarts its own
  callees in place. A child whose outermost replay frame is a boundary
  enters through `wpk_fork_resume_sink` instead of `_start`. That entry
  returns only if the sink itself returned, which the host reports as
  "fork child returned through its sink frame". A trap in the child's own
  code ends the process by its signal, like any other trap.
- **New custom section `kandelo.wpk_fork.dlopen_contract`** on a
  dlopen-capable main module analysed with compiler facts. Its text form
  is `v1`, a `mode` line (`traced-entries` or
  `assume-all-entries-fork-returning`), an `address-taken` line (`0` or
  `1`) and one `fork-returning <export>` line per exported function whose
  fork child can return to its caller. Under `traced-entries`, hosts
  refuse at `dlopen` a side module that imports a listed export (as an
  `env` function or a `GOT.func` slot), and every side module when
  `address-taken` is `1` (today's instrumenter never emits that
  combination; it switches such a module to
  `assume-all-entries-fork-returning`). A module without the section loads side modules
  as before; the instrumenter then never assumed anything about them.
  `kandelo.calltypes` and `kandelo.calltypes.code-sha256` are build inputs
  to the instrumenter, which removes them; they are not part of the ABI.
- **The crt no longer passes `main` as a pointer, and
  `__libc_start_main` calls its stage 2 directly**, so neither function
  is in the indirect function table. This is not an ABI surface by
  itself. The fork analysis relies on it.
- **A vfork child may `fork()` and `posix_spawn()`.** Both used to fail
  with `EAGAIN`. The fork copies the borrowed memory, and the grandchild
  adopts the vfork child's own continuation root (worker init field
  `forkLaunchRootFromCaller`). This is a host and kernel behavior change
  with no layout change. A binary built for an earlier ABI 46 host gets
  success where it got `EAGAIN`, which no correct program relied on. A
  nested `vfork()` and `pthread_create()` from a vfork child still fail
  with `EAGAIN`.

Additive changes within ABI 46 (no bump; see "Additive changes within an
ABI epoch" below):

- **`/dev/kandelo/clipboard`, the host clipboard device.** Five new
  kernel exports, listed as optional host-adapter exports, so a host
  checks for them and reports "unsupported" against a kernel without
  them: `kernel_clipboard_stage(ptr, len, offset)`,
  `kernel_clipboard_offer()` and `kernel_clipboard_ack(seq)` carry host
  text to the agent and its answer back, and
  `kernel_clipboard_guest_generation()` and
  `kernel_clipboard_guest_read(out_ptr, out_capacity, offset)` read back the
  desktop selection the agent reports (copy-out). A new
  `clipboard_device_abi` snapshot section records the guest-visible
  record header `{u32 version, u32 kind, u32 seq, u32 len}`, its two
  kinds (`KIND_OFFER_TEXT` = 1, host to agent; `KIND_GUEST_TEXT` = 2,
  agent to host), the acknowledgement `{u32 seq, i32 status}` and their
  constants, generated into `<kandelo/clipboard.h>` and
  `host/src/generated/abi.ts`. A `write()` to the device is either an
  8-byte acknowledgement or one whole `KIND_GUEST_TEXT` record. The new
  device path changes `open("/dev/kandelo/clipboard")` from `ENOENT` to
  success and adds `/dev/kandelo` to `ls /dev`; no binary built before it
  depended on either, and an agent built against it fails with `ENOENT`
  on an older ABI 46 kernel, which is the honest answer. Changing the
  record or acknowledgement layout later is incompatible and needs a
  bump; `dump-abi` accepts the section's first appearance as additive
  and classifies later changes inside it like any other section. No new
  kernel imports and no new wakeup types: the host learns the agent's
  answer by polling `kernel_clipboard_ack` on a timer, and a copy-out by
  polling `kernel_clipboard_guest_generation` while a copy gesture is
  pending. (Until host adapter 86, below.)

### ABI 47 honest program links and kernel-owned host stdin

ABI 47 declares, in `shared::abi::HOST_ENV_IMPORTS`, every import the host
supplies to a user program from the `env` module (besides the fork runtime's,
which `WPK_FORK_REQUIRED_*` already declare). The snapshot records it as
`host_env_imports`, the host receives it as `HOST_ENV_IMPORTS` in
`host/src/generated/abi.ts`, and `dump-abi` writes the link-time allowance
`libc/glue/kandelo-host-imports.txt`, which replaces `--allow-undefined` in
every executable link. Before ABI 47 an executable could leave any symbol
undefined and the host stubbed unknown imports with a throwing function, so
configure checks accepted functions Kandelo lacks and programs trapped when
they first called one. An ABI 47 host refuses to instantiate a program that
imports anything undeclared from `env` (`crates/wasm-artifact/src/host_imports.rs`), and
`scripts/check-program-env-imports.sh` surveys built programs for the same
rule. Both read the fork runtime's imports from the declarations too,
including `WPK_FORK_GLOBAL_IMPORTS`, the two immutable globals fork
instrumentation adds (the activation index and the table-generation fence).

ABI 47 also gives host-supplied stdin a kernel pipe
(`kernel_install_host_stdin_pipe`): fd 0 is an ordinary pipe read end shared
across `fork`, `dup`, and `exec`, instead of a host handle answered per pid.

The GL command stream gains `OP_BLEND_FUNC_SEPARATE`,
`OP_BLEND_EQUATION_SEPARATE` and the query `QOP_FINISH` (`crates/shared` `gl`
module, `libc/glue/gl_abi.h`, `host/src/webgl/ops.ts`), which back
`glBlendFuncSeparate`, `glBlendEquationSeparate`/`glBlendEquation` and
`glFinish`. Without them SDL2's GLES2 renderer, which looks up all of these at
startup, could not be created. A guest GLES library that emits them needs a
host that decodes them, so they ride this epoch rather than `OP_VERSION`.

Every artifact is rebuilt for ABI 47; the strict `__abi_version` equality
check rejects ABI 46 programs.

### ABI 48 opaque transport, kernel-owned marshalling, and kernel-owned readiness

ABI 48 takes the host out of the syscall data path. The guest marshals its
own pointer arguments, the kernel reads the arguments no static rule can
describe straight out of the caller's memory, and readiness, epoll interest
lists, and blocking-wait deadlines become kernel state. Every program must be
relinked against a rebuilt musl (the syscall glue changed), and every kernel
and host artifact is rebuilt with it; a binary or host built for ABI 47
cannot run against an ABI 48 kernel.

Structural changes (recorded in the snapshot):

- **Opaque channel records.** A new request flag,
  `REQUEST_FLAG_OPAQUE_RECORD` (bit 3 of `request_flags`), says the channel
  data buffer begins with a self-describing syscall record: record ABI v1 in
  `crates/shared/src/channel_record.rs` (magic, record ABI, syscall number,
  span count, the record's total byte length, the six scalar words, then span
  descriptors with direction and byte range). The host copies exactly
  `record_len` bytes into kernel scratch and back, and the kernel refuses a
  length outside `[64, 65480]` or a span ending past it; a record syscall
  never moves the rest of the 64 KiB data buffer. The guest glue emits one for every non-blocking syscall from
  the generated `bits/kandelo_syscall_marshal.h`; the kernel decodes it
  (`crates/runtime-core/src/channel_record_decode.rs`). Host-intercepted and
  host-retried blocking syscalls stay on the raw-argument path; the
  authoritative list is `crates/shared/src/host_raw_syscalls.rs`. The host
  hands a flagged request to the new export `kernel_handle_channel_record`
  (same channel layout as `kernel_handle_channel`, no retry token), and only
  that entry point decodes a record: `kernel_handle_channel` never inspects
  the data buffer for the record magic.
- **A fifth channel status, `TEARDOWN` = 4.** The host publishes it to unwind a
  guest thread parked in the channel wait without resuming an image that is
  being abandoned; the glue traps on observing it. A guest built for ABI 47
  would read it as an unknown status.
- **`SyscallArgSize::KernelDereferenced`.** A new argument size kind: the host
  copies nothing and the kernel reads and writes the caller's memory itself
  through `host_proc_read_bytes` / `host_proc_write_bytes`. It is declared
  for `writev`/`readv` (81/82), `sendmsg`/`recvmsg` (333/334),
  `preadv`/`pwritev`/`preadv2`/`pwritev2` (295–298), `msgsnd`/`msgrcv`/
  `msgctl` (339/338/340), `semctl` (343), `shmctl` (347), and
  `mq_timedsend`/`mq_timedreceive` (137/138). `epoll_ctl` (240) gains a
  descriptor for its nullable 16-byte input event.
- **The caller's pointer width is registered per process.** New export
  `kernel_set_process_pointer_width(pid, width)`; `Process` carries the width,
  a fork child inherits it, and the host registers it again for the image an
  exec installs. Channel argument slot 5 is no longer overwritten with the
  width on any path (three writers in the host, three in the guest glue), so
  slot 5 of `preadv2`/`pwritev2` is declared a `u32` scalar and carries the
  caller's `flags`. `PROCESS_POINTER_WIDTH_ARG_INDEX` leaves the generated
  TypeScript.
- **The fixed kernel-scratch message wires are retired.** `KernelIovecWire`,
  `KernelMsghdrWire`, `KernelCmsghdrWire`, and
  `kernel_message_wire.flattened_iovec_count` leave the snapshot, because
  nothing stages them any more.
- **Kernel exports: 333 → 199.** Removed: the five sizing exports the host no
  longer needs (`kernel_msqid_ds_bytes`, `kernel_semid_ds_bytes`,
  `kernel_shmid_ds_bytes`, `kernel_semctl_array_bytes`,
  `kernel_mq_descriptor_msgsize`); 24 exports nothing anywhere called
  (for example `kernel_get_fork_state`, `kernel_set_fork_exec`,
  `kernel_tgkill`, `kernel_is_signal_blocked`; the matching dead declarations
  in `libc/glue/syscall_imports.h` went too, and the matching arms of the
  legacy `libc/glue/syscall_glue.c`, which no build links, now return
  `ENOSYS`); and 116 dispatch-only handlers (`kernel_open`, `kernel_close`,
  `kernel_sendmsg`, `kernel_epoll_ctl`, …) that `kernel_handle_channel`
  reaches as plain Rust calls, so their export attribute published a symbol
  with no consumer.
  Added: `kernel_set_process_pointer_width`, `kernel_epoll_wake_indices`,
  `kernel_handle_channel_record` (also added to
  `HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS`), and
  the wait-deadline family `kernel_set_wait_queue_enabled`,
  `kernel_wait_deadline_open`, `kernel_wait_deadline_remaining_ns`,
  `kernel_wait_deadline_close`, `kernel_wait_retire_process`,
  `kernel_next_wait_deadline_ns`, `kernel_wait_queue_len`, and
  `kernel_wait_queue_stats`. `kernel_shmid_ds_bytes` leaves
  `HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS`.
- **Network-readiness facts.** `io_multiplexing.net_readiness` defines the
  fact word a host backend reports (bytes buffered, end of stream, send ready,
  send closed, hang-up, sticky error, unobservable).
- **Network-interface ioctls join the ioctl contract.** `SIOCGIFNAME`,
  `SIOCGIFCONF`, `SIOCGIFADDR`, `SIOCGIFHWADDR`, and `SIOCGIFINDEX` are served
  by the kernel.

Host imports (not in the structural snapshot, so listed here): the kernel
imports 82 host functions, down from 85. Removed: `host_nanosleep`,
`host_sigsuspend_wait`, `host_futex_wait`, `host_call_signal_handler` (none
had a live caller, and the first three would have blocked the one kernel
thread every process shares), and `host_net_poll`. Added: `host_net_readiness`
(returns the fact word above instead of `poll` `revents`) and
`host_network_local_address`. `host_proc_read_bytes` and
`host_proc_write_bytes` change signature: the guest address is now a 64-bit
value, so a wasm64 pointer above 4 GiB is not truncated. A host built for
ABI 47 cannot instantiate this kernel.

The kernel fork/exec state record moves from `FORK_VERSION` 16 to 17: it
carries the registered pointer width, and it no longer serializes per-process
epoll registrations (see below).

Semantic changes (not visible to the snapshot):

- **A malformed or contradictory channel request fails only its own
  syscall.** The request header and record are written by the guest, so they
  are untrusted input. Each of these completes the one request with `EINVAL`
  and dispatches nothing: an unknown request-flag bit (as before),
  `REQUEST_FLAG_OPAQUE_RECORD` on a host-raw syscall (the host previously
  stopped the whole kernel worker, taking every process with it), the flag
  with no record in the data buffer (previously the raw arguments ran as if
  the flag were clear), a record that does not decode, and a record whose
  syscall number differs from the header's (previously the record's syscall
  ran). A raw request whose data buffer happens to begin with a record header
  (a `write` of such bytes, or record bytes left in the reused kernel scratch
  by an earlier request) is no longer decoded as a record; previously such
  bytes redirected that request, and later scalar-only requests from any
  process, to the syscall the bytes named.
- **epoll instances belong to the open file description.** `dup`, `fork`, and
  a non-CLOEXEC `exec` reach the same instance, so a fork child's `epoll_ctl`
  is visible to the parent. Interests are keyed on (registered descriptor
  number, open file description). `epoll_ctl` with a null event is `EFAULT`
  for `EPOLL_CTL_ADD`/`EPOLL_CTL_MOD`. The host keeps no copy of any
  interest list.
- **The kernel decides socket readiness.** Backends report facts and
  `runtime_core::net_readiness::stream_revents` maps them to `revents` for
  every backend on both hosts.
- **Blocking-wait deadlines are kernel state on `CLOCK_MONOTONIC`.** A
  wall-clock step no longer moves a pending `poll`, `select`, `epoll_wait`,
  `sigtimedwait`, or futex timeout. The host refuses to boot a kernel without
  `kernel_set_wait_queue_enabled` rather than fall back to wall-clock
  arithmetic.
- **`usleep` and an `epoll_wait` on an empty interest list no longer sleep the
  kernel thread.**
- **`preadv2`/`pwritev2` honour `flags`:** `RWF_NOWAIT` is implemented and
  every other `RWF_*` bit is refused with `EOPNOTSUPP`.
- **`sendmsg`/`recvmsg` read the caller's `msghdr`, iovec table and CMSG
  chain in the kernel,** in the caller's data model; `msg_controllen` above
  64 KiB is `EINVAL`; `recvmsg` publishes `msg_namelen`, `msg_controllen`,
  and `msg_flags` only for a delivered message; a blocked `sendmsg` retry
  keeps the descriptors it already captured.
- **SysV IPC and POSIX message queues are kernel-marshalled.** A blocked
  `msgsnd` keeps the payload it copied at entry and never re-reads the
  caller's buffer; `semctl` `GETALL`/`SETALL` size the array from the set
  itself under the requested command's permission check, with no `IPC_STAT`
  probe.

### ABI 49 the kernel owns the root filesystem

ABI 49 moves the machine's filesystem into the kernel. `/` is an in-kernel
filesystem the kernel builds by parsing the VFS image itself
(`crates/runtime-core/src/rootfs.rs`, reading the image through
`kandelo_image_fs.rs`), and the scratch mounts (`/tmp`, `/var/tmp`,
`/var/log`, `/var/run`, `/home/maker`, `/root`, `/srv`, and `/dev/shm`) are
an in-kernel tmpfs (`tmpfs.rs`). The host stops being a filesystem: it serves
positioned reads of the image it holds, fetches the bytes of files the image
only names, and keeps a handle-only interface for host directories mounted
beneath `/`. The TypeScript filesystem (`MemoryFileSystem` and the vendored
SharedFS) is deleted. The guest syscall ABI and the libc glue are unchanged,
but `__abi_version` equality is exact, so every program, package archive and
VFS image is rebuilt for 49; a kernel or host built for ABI 48 cannot run
against the other.

That list records ABI 49's initial mount policy. The current distribution
keeps homes, `/root`, `/srv`, `/var/log` and `/var/tmp` on the rootfs and
mounts tmpfs at `/tmp`, `/run` and `/dev/shm`. See
[the filesystem layout](filesystem-layout.md) for the current policy.

Structural changes (recorded in the snapshot):

- **Kernel exports: 199 → 233.** Added, all optional for the host-adapter
  manifest (a host that boots without a `/` image calls none of the rootfs
  ones, and a process that holds no kernel-owned shared mapping none of the
  shared-mapping ones):
  - `kernel_rootfs_load_image(len_lo, len_hi)`: parse the boot image through
    `host_image_read` and install it as `/`. Refuses an image without the
    `KLZY` section (`EINVAL`) and an image whose metadata declares a
    different `kernelAbi` (`EPROTO`).
  - `kernel_set_rootfs_enabled`, `kernel_set_tmpfs_enabled`: hand `/` and
    the scratch prefixes to the in-kernel filesystems.
  - `kernel_set_rootfs_nosuid`: publish whether `/` was mounted `nosuid`.
  - `kernel_set_rootfs_now(sec_lo, sec_hi, nsec)`: the wall clock the base
    tree is stamped with.
  - `kernel_rootfs_set_foreign_prefixes(ptr, len)` and
    `kernel_rootfs_set_foreign_mount_roots(ptr, len)`: the host-mounted
    directories beneath `/` that the rootfs must not claim, and the
    directory handle that anchors each one.
  - `kernel_rootfs_read_file`, `kernel_rootfs_write_file`,
    `kernel_rootfs_prepare_directory`, `kernel_rootfs_stat_mode`, `kernel_rootfs_unlink_file`,
    `kernel_rootfs_mkdir_parents`: the host's own access to kernel-owned
    files (the main thread's `read_vfs_file`/`write_vfs_file`/
    `unlink_vfs_file`, the spawn preflight's program reads, and the browser's
    per-session TLS root certificate). A path under a scratch mount reaches
    tmpfs; any other path reaches the rootfs.
  - `kernel_rootfs_inspect_stat`, `kernel_rootfs_inspect_read_file`,
    `kernel_rootfs_inspect_directory`: live worker inspection through the
    native namespace walker, including mount-crossing symlinks and current
    owners. Directory records carry `WasmStat` and the link target; workers
    copy bounded chunks out of kernel scratch within one serialized entry.
  - `kernel_rootfs_lazy_resource_limits`: the validated image's URI cohort
    and declared transfer bounds. Node uses it to preserve one asynchronous
    resolver checkpoint on first use; both hosts stop oversized downloads
    before retaining them. Rust remains responsible for content validation.
  - `kernel_rootfs_export_container_read(off_lo, off_hi, buf, len)`: stream
    the finished image of the live `/`, which replaces the host rebuilding
    one (`export_rootfs_image`). Host adapter 75 removed it.
  - `kernel_rootfs_load_manifest` and `kernel_rootfs_export_tree`: an
    alternative loader for a pre-walked tree and a metadata dump of the live
    tree, kept as entry points for tests and tools.
  - `kernel_set_image_build_determinism(seed_lo, seed_hi, epoch_lo,
    epoch_hi)`: boot a kernel whose realtime clock counts up from a fixed
    epoch and whose entropy is a seeded stream, for image builders only
    (`crates/runtime-core/src/image_build_determinism.rs`). The host refuses
    to boot a determinism-requesting builder on a kernel without it.
  - The kernel's shared-mapping table (`SharedMappingTable` in
    `crates/runtime-core/src/memory.rs`), which keeps SysV attachments and
    `MAP_SHARED` mappings of kernel-owned files coherent and replaces the
    host's TypeScript SysV mirror (`shmMappings` / `shmSegmentVersions`).
    The host calls them at the points it already published its own
    shared mappings:
    - `kernel_shared_mapping_process_count(pid)`: how many such mappings a
      process holds; the host caches "any" per pid for its syscall-boundary
      early-out.
    - `kernel_shared_mapping_sync_process(pid, force)`: publish and refresh
      at a syscall boundary (`force` at fork, the exec preflight and
      teardown).
    - `kernel_shared_mapping_release_process(pid, publish, detach)` and
      `kernel_shared_mapping_inherit(parent, child, child_memory_len)`:
      teardown/exec, and fork as one transaction covering the SysV
      attachment records too.
    - `kernel_shared_mapping_file_track(pid, addr, fd, len, file_offset,
      writable, memory_len)`: after `mmap` of a kernel-owned file; the
      kernel populates the range. `kernel_shared_mapping_flush`,
      `_unmap`, `_remap`, `_prepare_write` and `_protect` follow `msync`,
      `munmap`, `mremap` and `mprotect`. Process addresses and lengths are
      `u64`, so a wasm64 process can map above 4 GiB.
    - `kernel_shared_mapping_sysv_track`, `_sysv_sync_segment`,
      `_sysv_publish_mapping`, `_sysv_drop_mapping`: `shmat` and `shmdt`.
- **New errno values** `EDOM` (33), `EPROTO` (71), and `ENOEXEC` (8) join
  `wasm_posix_shared::Errno`, and `host/src/generated/abi.ts` gains a
  generated `ERRNO` table and `KANDELO_REFERENCE_EPOCH_SECONDS`.

Host imports (not in the structural snapshot, so listed here): the kernel
imports 77 host functions, down from 82.

- Removed, the path-taking filesystem family: `host_open`, `host_stat`,
  `host_lstat`, `host_statfs`, `host_pathconf`, `host_mkdir`, `host_rmdir`,
  `host_unlink`, `host_rename`, `host_link`, `host_symlink`, `host_readlink`,
  `host_chmod`, `host_chown`, `host_lchown`, `host_access`, `host_opendir`,
  `host_closedir`.
- Added, the handle-only family, each naming exactly one path component
  relative to a directory handle the host issued: `host_openat`,
  `host_fstatat`, `host_mkdirat`, `host_unlinkat`, `host_renameat`,
  `host_linkat`, `host_symlinkat`, `host_readlinkat`, `host_fchmodat`,
  `host_fchownat`. A directory is an ordinary handle (`host_openat` with
  `O_DIRECTORY`), iterated by `host_readdir` and released by `host_close`.
  The whole family is reached only under a host mount whose root handle the
  host published; a host with none (the browser) never sees a call.
- Changed: `host_utimensat` takes `(dir, name_ptr, name_len, atime_sec,
  atime_nsec, mtime_sec, mtime_nsec, flags)`.
- Added, the byte pipe for the kernel-owned `/`: `host_image_read(buf, len,
  off_lo, off_hi)`, a positioned read of the boot image, and
  `host_fetch_deferred(uri_ptr, uri_len, buf, len, off_lo, off_hi, size_lo, size_hi)`, a
  positioned read of a resource the image names by URI but does not carry
  (a URL-backed lazy file or a lazy archive). The kernel relays the image's
  URI unread; the host fetches it and answers `EAGAIN` while the fetch is in
  flight. The size words carry the filesystem's declared resource size so
  the host can bound transport storage without a resident manifest.
  A host without a deferred provider returns `ENOSYS`. Rust verifies
  the resource contents.
- Added `host_discard_deferred(uri_ptr, uri_len)`: native length or digest
  rejection evicts the completed transport cache entry. The failed read
  returns `EIO`; a later explicit read may fetch fresh bytes. Transport
  failures keep their bounded retry policy and are not cleared by this hook.

VFS image binding (not in the structural snapshot):

- An image must carry the kernel lazy-linkage section `KLZY` (container flag
  bit 4, `VFS_IMAGE_FLAG_HAS_KERNEL_LAZY`; layout in `crates/program-abi/src/lib.rs`)
  so the kernel can learn every lazy file's real size and archive membership
  without parsing the host-side JSON sections. Images written before ABI 49
  have none and are refused; rebuild them.
- The image metadata's `kernelAbi` is checked by the kernel at load
  (`image_policy::check_declared_abi`). The TypeScript binary resolver no
  longer opens VFS images to make that check.
- Images are written by the Rust writer (`crates/runtime-core/src/kandelo_image_write.rs`,
  reached from TypeScript builders through `crates/kandelo-image-module`).
  The filesystem body's superblock magic is `KIFS`, and `statfs(2)` on the
  image reports that `f_type`.

Semantic changes (not visible to the snapshot):

- **`/` and the scratch mounts are kernel state on both hosts.** Their
  metadata, permissions and contents live in the kernel's linear memory;
  only unmodified image content stays in the host's copy of the image.
  `fsync` on their files and directories succeeds without host work.
  Creating, removing, linking or renaming an entry enforces parent write and
  search permission and the sticky bit there as on host mounts.
- **`_PC_PIPE_BUF` always has a value** (4096), including on the kernel's own
  filesystems and on captured stdio; the host pathconf table is gone and a
  host without `fpathconf(3)` defers to the kernel's.
- **`MAP_SHARED` mappings of a kernel-owned file** (anything under `/` or a
  scratch mount, including `/dev/shm`, and memfds) are kept coherent by the
  kernel: separate mappings, across `fork` and across independent opens,
  converge at syscall boundaries, read-only ones included; a publication is
  written into the file at once, so `read(2)` sees it; `write(2)`,
  `ftruncate(2)` and `O_TRUNC` show through existing mappings at the next
  boundary; writeback never grows a file past EOF; and the file stays alive
  for its mappings after its descriptors close or it is unlinked. A memfd
  `MAP_SHARED`, which ABI 48 populated once and never wrote back, is
  included. A writeback the file refuses is recorded at
  `/proc/kandelo/writeback_losses`, a new procfs file.
- **The SysV attachment mirror is kernel state.** Unchanged for a guest,
  including that a sole surviving attachment imports a departed peer's
  writes.
- **`/dev/shm` is tmpfs on both hosts**, not a host mount; the browser host no
  longer allocates a POSIX-shared-memory SharedArrayBuffer.
- **`mount(2)` is still `ENOSYS`.** The in-kernel filesystems are configured
  by the host at boot, not by the guest.

### ABI 50 guest networking through host-owned segments

ABI 50 lets a guest machine's ordinary POSIX sockets reach another machine
through a segment the host owns, such as the WebRTC remote segment. The remote
UDP segment exposed a kernel assumption that a routed IPv4 address must belong
to one hard-coded demo subnet; the host, which owns the interface, now
answers that question. `__abi_version` equality is exact, so every program,
package archive and VFS image is rebuilt for 50.

Structural changes (recorded in the snapshot):

- **`env.host_udp_source_address(a, b, c, d) -> i64`** is a new kernel import.
  Its four arguments are the destination octets; the result is a nonzero
  packed source IPv4 address in network byte order, or a negative errno. The
  host derives it from the kernel worker's actual `NetworkIO` interface, and a
  host without a routed UDP interface answers `ENETUNREACH`.
- **Remote TCP imports.** `env.host_net_connect_from(handle, addr_ptr,
  addr_len, port, source, source_port)` starts a connect from an explicit
  bound source; `env.host_net_local_endpoint(handle) -> i64` reports the
  actual local address and port of a connected stream (packed address in the
  high bits, port in the low 16), or a negative errno; and
  `env.host_net_shutdown(handle, how)` disables stream directions on the host
  connection. A host without one of these answers `EOPNOTSUPP`, which the
  kernel reports instead of pretending the operation happened.
- **Accepted-stream reset exports.** `kernel_tcp_connection_id(recv, send)`
  returns a non-reused token for an accepted stream's pipe pair, and
  `kernel_reset_tcp_connection(recv, send, token)` resets both halves only
  when that token still owns them, so a pipe index freed by a half-close
  cannot authorize a reset of a later connection. `kernel_inject_connection`
  gains a trailing routed local-address argument.

Semantic changes:

- **UDP bind ownership belongs to the host.** Binding a specific
  non-loopback address delegates the ownership check to HostIO, and a host
  without a network adapter refuses it with `EADDRNOTAVAIL` instead of
  accepting an address it cannot deliver to. The kernel no longer limits
  binds and routes to the `10.88.0.0/16` demo subnet.
- **Connected wildcard UDP sockets keep their selected source.**
  `getsockname` reports the source the host selected for the association,
  and an `AF_UNSPEC` disconnect clears it while keeping the bound port.
  Fork state format 18 carries that selected source to the child, so an
  inherited connected socket reports the same local address.
- **`FIONREAD` on a datagram socket reports the next queued packet's size**
  (zero for an empty packet or queue) instead of zero.
- **Host `EHOSTUNREACH` and `ENOBUFS` reach the guest as themselves.** Both
  are now kernel `Errno` values, so a host that reports an unreachable peer
  or exhausted buffers is no longer converted to `EIO`.
- **A failed host-backed connect stays reported.** Every later `poll`,
  `select` or `epoll` wait reports the socket ready (with `POLLERR` until
  `SO_ERROR` consumes the error), instead of only the wait that observed the
  failure. A caller whose first wait absorbed the failure used to wait for a
  connection that had already failed.
- **Host-backed TCP shutdown keeps the connection handle.** `shutdown`
  changes directions on the shared connection and the handle is released only
  at close, so a half-close no longer drops a connection that another
  descriptor still holds. An unsupported host shutdown fails without changing
  the kernel's shutdown flags.
- **Host connection handles are machine-wide.** They are allocated across
  processes instead of reusing a process-local socket slot, so two processes'
  first sockets no longer collide in a shared host backend.
- **Stream resets are sticky and shared.** A reset reported by the host is
  visible as `ECONNRESET` through every descriptor that shares the socket,
  raises `POLLERR`, and is reported once through `SO_ERROR`. Accepted
  connections report the routed local address from `getsockname`.

ABI 50 also carries the interface configuration that network sessions need,
added before anything shipped under the number:

- **`env.host_network_interface(buf) -> i32` replaces
  `env.host_network_local_address(buf) -> i32`.** It writes the assigned IPv4
  address followed by the netmask of its link (8 bytes, network byte order)
  and returns 1, or returns 0 when the interface has no address. A host must
  report the netmask whenever it reports an address; the kernel derives the
  interface flags and broadcast address from the pair, and treats a
  non-contiguous netmask as no configuration. A host built for an earlier
  ABI 50 tree provides the old import and cannot instantiate this kernel.
  Host imports are not in the structural snapshot, so this is listed by hand.
- **`SIOCGIFFLAGS`, `SIOCGIFNETMASK` and `SIOCGIFBRDADDR`** join the
  interface ioctls and the ioctl contract table, all with `struct ifreq`
  replies. Before, the kernel answered them `ENOTTY`. Loopback is
  `IFF_UP|IFF_LOOPBACK|IFF_RUNNING` with netmask 255.0.0.0 and no broadcast
  address. `eth0` is `IFF_UP|IFF_RUNNING|IFF_BROADCAST` only while the host
  has assigned it an address; outside any network its flags are zero and the
  address queries fail with `EADDRNOTAVAIL`, as `SIOCGIFADDR` already did.
  These interfaces are not POSIX; they report the kernel's real interface
  state to programs that enumerate it.
- **A subnet broadcast needs `SO_BROADCAST`.** Sending or connecting a UDP
  socket to `eth0`'s directed broadcast address fails with `EACCES` unless
  `SO_BROADCAST` is set, as the limited broadcast address already did. The
  check asks the host for the interface configuration only for a destination
  that would leave the machine.
- **The internet egress is a NAT link.** The Node socket backend and the
  browser fetch and TLS bridges report `eth0` as `10.0.2.15/24`, so the
  interface queries above describe the link TCP actually leaves on. Three
  answers change with it: `getsockname` on an internet stream reports
  `10.0.2.15` and its port instead of the host's real address (Node) or
  `EOPNOTSUPP` (browser); a UDP datagram for anywhere beyond the machine
  fails with `EHOSTUNREACH` instead of `ENETUNREACH`, because the route
  exists and its gateway cannot deliver UDP; and the browser bridges' DNS
  answers come from `198.18.0.0/15`, assigned in order, instead of hashes
  into `10.0.0.0/8` that could collide with each other or a session's
  subnet.
- **libc `getifaddrs` uses those ioctls.** musl builds the list from
  rtnetlink, which Kandelo does not provide, so `getifaddrs` failed. The
  overlay lists every interface with its IPv4 address, netmask and broadcast
  address, and a null `ifa_addr` for an interface without an address. It
  reports no `AF_PACKET` or IPv6 entries, because the kernel models neither
  on these interfaces.
### Host adapter 4 trusted initial program targets

Adapter 4 adds the required `kernel_spawn_exec_target_prepare_handle` export.
Its signature is `(parent_pid: u32, child_pid: u32, owned_handle: i64,
name_ptr: usize, name_len: u32) -> i32`. The positive result is a normal
prepared-target token, not a PID or permission to start a worker. The handle
is consumed on success and on refusal; a negative handle is not owned.

Rust accepts only a pending initial child with matching parent, generation
zero and no attached executable. Its anonymous program handle must name a
readonly regular file with execute permission and no set-ID bits or links.
The normal read/admit/compile/commit path still owns execution. Metadata,
byte drift, incomplete observation and stale ownership refuse commit without
replacing an existing executable.

The shared wrapper retains ownership through scratch and entry validation.
An excluded host-only handoff marker transfers that obligation immediately
before invocation, without granting its callback permission to enter Wasm.
Pre-handoff errors discard the unclaimed registration; post-handoff errors
must not attempt a second close. A busy result does not queue the operation.

Only kernel/host code sees this interface. The program surface, ABI 55 digest
and independently versioned persistent filesystem/journal formats do not
change. Previously compiled programs remain subject to the same supported
baseline and semantic conformance checks, not restamping or old runtimes.

Adapter 4 also adds `kernel_initial_exec_commit(pid: u32, target: u32) -> i32`
for ordinary top-level VFS-path launches. The target is prepared by the
existing process-target API after initial credentials and working directory
are installed. Only a process-owned first-generation target with no previous
executable, syscall channel or pending spawn may commit. It uses the ordinary
content/metadata revalidation, closes CLOEXEC descriptors and captures the
resulting secure-exec state. It cannot replace a registered running image or
consume a guest spawn target. The by-reference anonymous host-program path
is unchanged. This is another kernel-host-only change within this unmerged
adapter-4 batch, not a program ABI or disk-format change.

### Optional KIFS v3 boot entry

`kernel_rootfs_mount_kifs_v3` accepts the selected volume identity as eight
little-endian 32-bit words. The adapter installs one positioned volume through
the existing `env.host_overlay_*` imports before it calls the entry. The kernel
validates the format and identity before mounting it. An adapter requesting
this explicit boot mode refuses an older kernel that lacks the entry. Existing
adapters and program binaries keep their existing interfaces.

The optional `kernel_rootfs_mount_kifs_v3_journaled(initialize, id0 … id7)`
mounts a transaction-journal checkpoint. Slot 0 holds the frozen
KIFS v3 checkpoint. Slot 2 holds its redo file for the lifetime of the
mount. Mode 1 initializes an empty redo file. Mode 0 requires an
existing redo file bound to that exact checkpoint. The entry uses the
existing positioned imports and adds no guest ABI surface.

`kernel_rootfs_initialize_saved_kifs_journal(id0 … id7)` checks an
inactive checkpoint in slot 0 and initializes the redo file in slot 2.
It leaves the mounted filesystem in place. After publication, the
normal journal mount reopens the prepared files. For the codec's
verified-source reply, flag bit 0 describes the predecessor's checksum
and bit 1 indicates that the selected seal requires redo revision 2.

The optional scalar `kernel_rootfs_format_version()` reports the mounted
KIFS format version. It returns zero when the root has no mounted KIFS
image or volume. Hosts can omit the display when the export is absent.

The optional `kernel_rootfs_stage_saved_kifs_v3(slot, profile, id0 … id7)`
entry stages the effective legacy mount into a distinct positioned target
and trial-reads it before returning zero. Profile 0 preserves capacity and
profile 1 applies the development floor. Negative errno leaves publication
to the caller. The native activation codec uses operations 26–28 to encode
a KIFG lineage seal and verify the predecessor and successor. Operations
29–30 encode and authenticate a revision 2 KIFR retirement receipt. Its
eight-byte magic/revision header precedes a 32-byte random nonce, the
complete legacy journal SHA-256 and an optional legacy index SHA-256. For a
legacy conversion the KIFG nonce field holds 28 bytes of that nonce and the
CRC32C of the 72- or 104-byte record. Operation 30 returns the bound digests
only after verifying the active KOGA and KIFG. The stored KOGA control
encoding and guest ABI are unchanged.

Every KIFS v3 generation is CRC32C. Operation 26 refuses to seal a SHA-256
successor, operation 27 refuses a version 1 KIFG seal (a SHA-256 volume)
with `EOPNOTSUPP`, and receipt revision 1 is refused. The KIFS v3 mount
exports return 1 (CRC32C) on success; the 0 they returned for a SHA-256
volume is retired, and such a volume is refused with `EOPNOTSUPP`. SHA-256
KOGA records remain readable because legacy KOVL saved computers use them
until they convert.

The optional `kernel_rootfs_kifs_compaction_needed` query reads committed
counters. `kernel_rootfs_prepare_kifs_handoff` takes eight identity words,
fences shared mappings, stages and verifies the compact tree, then holds
source mutations. `kernel_rootfs_cancel_kifs_handoff` releases a prepared
source before publication. After durable publication the adapter points
the active I/O import at the verified target and calls
`kernel_rootfs_activate_kifs_handoff`. That entry retains the live VFS
pins and switches to the prepared tree without reading storage.

### ABI 55 persistent image storage and bounded admission

This section records the prototype's original combined-epoch changes. After
integrating the program/kernel-host split, the storage imports and host-facing
signatures below are covered by kernel-host adapter 3. Program ABI remains 55;
the regenerated program-surface digest is unchanged from current main. The
earlier prototype's whole-snapshot stamps still require rebuilding once onto
the program-only contract.

The kernel now requires three positioned storage import families:
`env.host_overlay_*`, `env.host_overlay_target_*`, and
`env.host_overlay_compaction_*`. Each provides `len`, `read`, `write`,
`flush`, and `truncate`, with signed-length and negative-errno conventions.
These fifteen required imports are new relative to main's ABI 54. They provide
simultaneous handles for the active journal, checkpoint, and compaction target.
An indexed journal needs
the first two handles for its active journal and checkpoint, so it cannot
copy live blocks to another journal without the third. The imports use the
same signed-length and negative-errno conventions across all three overlay
storage families. Adding required Wasm imports is incompatible with older
host adapters, so this is a new ABI epoch even though guest syscall numbers
and marshalling are unchanged. Programs, packages, and ABI-bound VFS images
must be rebuilt for ABI 55.

`kernel_push_argv(ptr, len)` now returns an `i32` status instead of `()` so
bounded argument admission can report allocation failure to the host. Hosts
must check the result rather than launching with a silently incomplete argument
list. Existing ABI 53 epoll, KMS cursor, network-readiness and heap-safepoint
contracts remain present alongside main's ABI-54 kernel wait and exec
contracts in the ABI 55 snapshot.

`kernel_rootfs_export_container_cancel() -> ()` releases an unfinished native
container-export plan. This additive control export is also batched into the
unreleased ABI 55 snapshot; it does not alter guest syscall marshalling.
New hosts require it before starting an export and return `ENOSYS` when an
older kernel lacks it, rather than retaining a failed export plan or inventing
an EOF read to discard one. Existing hosts can still use the new kernel.
Host adapter 75 removed it together with the streamed export.

Within ABI 55, `sync()` and `syncfs(fd)` no longer acknowledge a persistent
rootfs journal without flushing it. `syncfs` also validates its descriptor and
returns `ENOTSUP` for host-mounted filesystems, which do not expose a mount-wide
sync operation. The syscall numbers and marshalling are unchanged, but the
guest-visible behavior differs from main's ABI 54.
Both calls publish kernel-owned rootfs `MAP_SHARED` mappings before flushing
the journal, including stores held by a sole observer.

`fsync(fd)` and `fdatasync(fd)` likewise publish pending `MAP_SHARED` stores
for the named persistent rootfs file before flushing its journal; they do not
publish unrelated files' mappings. This semantic correction is also batched
into ABI 55.

### ABI 52 heap safepoints in the syscall wait

ABI 52 gives every process a new required host import so a process blocked
in a syscall does not deadlock JavaScriptCore's garbage collector. The
suspected cause (not a confirmed WebKit defect) is that JavaScriptCore keeps
a blocked worker's heap access, so a collection that began in a blocked
process's VM can finish only when that thread allocates from JavaScript; until
then it would pin the engine's shared GC helper threads, which stalled the
kernel and kept exited processes' memory from being released. The stall and
the effect of the safepoint are measured (see
[the browser boundary](browser-support.md#javascriptcore-garbage-collection-and-blocked-workers)).
`__abi_version` equality is exact, so every program, package archive and VFS
image is rebuilt for 52.

Structural changes (recorded in the snapshot):

- **`kernel.kernel_heap_safepoint() -> i64`** is a new process import, declared
  once as `shared::abi::HEAP_SAFEPOINT_PROCESS_IMPORT` and recorded under
  `program_artifact.heap_safepoint_import`. `libc/glue/channel_syscall.c` bounds
  its channel wait (first bound 100 ms) and calls the import after each
  timeout; the host allocates from JavaScript and returns the next bound in
  nanoseconds, or a negative value for an unbounded wait. The host answers
  100 ms on JavaScriptCore (WebKit, Bun) and -1 on V8 and SpiderMonkey. The
  glue declares the import outside `libc.a`, so the package import audit adds
  it to the SDK contract from the shared declaration, as it does for
  `kernel_fork`. A host built for ABI 51 rejects a new program at
  instantiation (`Unsupported kernel import kernel.kernel_heap_safepoint`).

Semantic changes: none visible to programs. A timed-out wait keeps waiting on
the same request, so syscall results, blocking behaviour, signals and errno
values are unchanged.

### ABI 53 extended attributes, Kandelo exchange and getgroups

ABI 53 makes the twelve extended-attribute syscalls (`getxattr`, `setxattr`,
`listxattr`, `removexattr`, and their `l` and `f` variants, numbers 350-361)
report what Kandelo actually supports. Until now the kernel answered them
without reading their arguments: the set calls returned success and stored
nothing, and the get and remove calls returned `ENODATA`, which claims the
filesystem supports attributes. `__abi_version` equality is exact, so every
program, package archive and VFS image is rebuilt for 53.

Structural changes (recorded in the snapshot):

- **Syscall numbers and marshalling.** `SYS_FGETXATTR` through `SYS_SETXATTR`
  join the extended syscall table with argument descriptors: paths as
  `PATH_MAX` C strings, names as C strings bounded by `XATTR_NAME_MAX` (255
  bytes plus the NUL, `ERANGE` when longer), and value and list buffers sized
  by their `size` argument and nullable when it is 0.
- **Channel scalar contract.** Every `size` argument is a `ProcessSize`, so a
  wasm64 caller's `size_t` crosses the channel at its full width. This is the
  change the compatibility classifier treats as breaking: on wasm64 the glue
  and the host must agree on how these slots are encoded.
- **Platform limits.** `XATTR_NAME_MAX_BYTES` (256) and `XATTR_SIZE_MAX_BYTES`
  (65536) join `platform_limits`; the host gets `XATTR_SIZE_MAX_BYTES` in
  `host/src/generated/abi.ts`.

- **Kandelo exchange.** Twenty required kernel exports,
  `kernel_exchange_*`: init, configure (quota and activation), offers
  (begin, add_entry, commit, cancel), notifications (take_pending,
  drain_notifications), outputs (read_output, release_output,
  output_end), streams (stream_push, stream_end, stream_start,
  stream_read), and activation (activate, agent_failed), plus
  set_listener and consumer_present. Every pointer is followed by its byte
  length and travels through a kernel scratch lease. One new host import,
  `host_exchange_source_read`, serves input bytes. The entry-record and
  notification layouts are documented in
  `crates/runtime-core/src/exchange/wire.rs`.

Semantic changes:

- **Kandelo exchange.** Every machine booted from a kernel rootfs image has
  the exchange filesystem at `/run/kandelo/exchange` (`f_type`
  `0x4B584348`), which stores `user.*` extended attributes. The virtual
  init (pid 1) ignores SIGCHLD, so its children (the exchange agent the
  kernel starts) are reaped as they exit.
- **Truthful results.** Following Linux for a filesystem without xattr
  support, get, set, and remove fail with `ENOTSUP`, and list succeeds with an
  empty list. Path errors (`ENOENT`, `ENOTDIR`, `ELOOP`, `ENAMETOOLONG`,
  `EACCES`) and descriptor errors (`EBADF`, including `O_PATH`) come first.
  `setxattr` checks its flags (`EINVAL`), name (`ERANGE`), and size (`E2BIG`
  above 64 KiB) before the path, as Linux does. Get and list buffers are
  clamped to 64 KiB.
- **`getgroups` with a large buffer.** A `gidsetsize` above `NGROUPS_MAX`
  (32) now succeeds, as POSIX and Linux require; only a nonzero size
  smaller than the group count is `EINVAL`. The host lends at most
  `NGROUPS_MAX` entries of the caller's buffer, since no list is longer.
  `setgroups` still refuses more than `NGROUPS_MAX` groups with `EINVAL`.


### ABI 54 the rust-first kernel batch

ABI 54 is one unreleased epoch for the whole rust-first kernel batch PR.
Each change the batch makes is recorded under its own heading here; the
number is a single entry so it can be renumbered if another PR takes 54
first. ABI 54 also reaches the scheduled promotion of
`kernel_publish_process_exit` (optional in ABI 53, required from 54; see
above); its implementation is unchanged.

#### The kernel decides what an exec or spawn runs

The kernel now takes the host out of deciding what an `exec` or `posix_spawn` runs.
Before it, the host copied each spawn request into kernel scratch (or a
tokenized reservation for a large one), re-parsed it for argv and envp, and
read and parsed the target itself in a side-effect-free "preflight" to find
the program and follow a `#!` line; on `exec` it decided from the bytes it had
read whether the target was a script and whether the program was runnable.
Each was a second reader of a format the kernel owns. Now the kernel reads the
spawn request from the caller's memory, decides the target from its own copy,
and the host moves bytes and starts the Worker. The guest syscall ABI and the
libc glue are unchanged, but `__abi_version` equality is exact, so every
program, package archive and VFS image is rebuilt for 54.

Structural changes (recorded in the snapshot):

- **Kernel exports.**
  - Changed: `kernel_spawn_process(parent_pid, caller_tid, path_addr: u64,
    path_len, blob_addr: u64, blob_len) -> i32` reads the path and blob from
    the caller's memory (`spawn::read_request`), enforces the startup
    vector limits (per-entry transport limit, `ARG_MAX` at the caller's
    pointer width), and refuses before any change a target a launch could
    not run (`exec_target::probe_spawn_target`: path from the caller's CWD,
    execute permission, a WebAssembly or `#!` header, one `#!` level whose
    interpreter passes the same checks). `EAGAIN` means a lazily fetched
    target is still arriving and nothing changed.
  - Removed: `kernel_spawn_reserved_process` and the spawn scratch
    reservation exports `kernel_spawn_scratch_begin`, `_pointer`,
    `_capacity`, `_retained_capacity` and `_cancel`. The hosts'
    `getSpawnScratchCapacity()` goes with them.
  - Added, both required by the host-adapter manifest:
    `kernel_exec_target_admit(owner_pid, token, expected_abi, out, out_len)`
    writes `[kind: u8]` then, for a script (1),
    `[has_arg: u8][interp_len: u32][arg_len: u32][interp][arg]`, or for a
    refusal (2), the reasons as text; kind 0 is a runnable program. Both
    answers come from the bytes the target committed to (the `#!` line, or
    the `crates/wasm-artifact` policy: a module, no legacy Asyncify, the
    expected `__abi_version`), so it fails `EINVAL` until the host has read
    the whole target and `ETXTBSY` if a re-read saw different bytes.
    `kernel_process_metadata_read(pid, kind, index, out, out_len)` copies one
    argv or environment entry, complete or `-ERANGE`, `-EINVAL` past the end.

Semantic changes (not visible to the snapshot):

- **An exec commit sets the process pointer width** from the committed bytes;
  the host no longer re-registers it after an exec.
- **A spawn target that is a WebAssembly file of the wrong ABI** now fails
  `ENOEXEC` after the child's file actions ran (the kernel's pre-check reads
  only the header), as on Linux, where `exec` after `vfork` fails the same
  way. Targets a `posix_spawnp` PATH walk would retry (`ENOENT`, `EACCES`)
  are still refused before any file action.
- **The fork-instrumentation contract** was still checked by the host's
  TypeScript, because
  `crates/wasm-artifact` did not yet carry the `wpk_fork` decoders. Since host
  adapter 82 the kernel checks it.
- **The Node host's `execPrograms`, `execProgramBytes` and `onResolveExec`
  options are gone.** They fed only the spawn preflight; no launch ever ran
  their bytes.

#### The kernel keeps each image's executable open (`Process::exe`)

An exec or `posix_spawn` commit keeps the target it resolved instead of
releasing it; a `fork` child inherits it (fork state v20), a
`posix_spawn` child gets the target its own commit resolved, and exit
releases it. `/proc/<pid>/exe` reads as the path the image was
executed through (Linux's ` (deleted)` when the in-kernel filesystem shows
no names left) rather than `argv[0]`, and is `ENOENT` for a process with
none attached. Opening `/proc/self/exe` gives a new open file description
of that object (read-only; `ETXTBSY` for write), `stat` follows it, and
`execve("/proc/self/exe")` re-runs it.

A host-launched process is attached by two new kernel exports, both
required by the host-adapter manifest:
`kernel_process_attach_exe_path(pid, path_ptr, path_len)` for a program in
the VFS, and `kernel_process_attach_exe_handle(pid, handle: i64, name_ptr,
name_len)` for a program the host supplied as bytes -- a host file handle
onto bytes the host already holds (`HostFileImports.addProgram`),
read through `host_pread` and never copied into kernel memory, which the
kernel owns from the call and closes when the last description of it goes.
The cost is Linux's: an executable replaced or unlinked while a process runs
it stays resident until the last process running it exits or execs.

#### The kernel owns the futex wait queue (`wait_park`)

`futex` waits are kernel state (`runtime_core::wait_park`) instead of a
host `Atomics.waitAsync` on the guest's word. A parked syscall answers
the host with errno `PARKED_ERRNO` (0x1_0000) and its park generation in
the return value; the guest still blocks on its own channel. When the
kernel decides how a park ends (a wake, a requeue, the deadline, a
signal aimed at that thread, `pthread_cancel`, thread exit, exec or
process exit) it queues a 24-byte `wait_completion_wire` record and
raises the new wake-event type `TYPE_WAIT_COMPLETE` (128, on the
existing one-byte wake-event wire). The host drains records with the new
required export `kernel_drain_wait_completions` and publishes each only
into the channel that still holds that generation; the new required
export `kernel_wait_next_timeout_ns` gives the next deadline as a
relative interval, so the host never computes in the kernel's clock
domain. `FUTEX_WAIT_BITSET` keeps ABI 52's absolute-deadline meaning,
now measured by the kernel (against the guest's logical clock in the
image-build determinism mode, where a wait that times out credits the
task's clock).

The kernel import `host_futex_wake` is removed. `kernel_thread_exit`
gains a third argument: nonzero when the thread really ran, in which
case the kernel performs `CLONE_CHILD_CLEARTID` itself (the zero store
and the futex wake) instead of the host.

#### Sleeps are kernel parks

`nanosleep`, `clock_nanosleep` and the `usleep` syscall park in the kernel
like a futex wait, so the host no longer holds a sleeping channel on its
own timer. Their timespec arguments change transport: `nanosleep(req, rem)`
and `clock_nanosleep(clock, flags, req, rem)` now pass both timespecs as
raw process addresses (channel scalar `ProcessAddress`) instead of a
staged `req` record, because the kernel reads `req` at park time and writes
`rem` when an interrupted sleep's completion is drained, long after any
per-call staging is gone. The generated musl marshal and channel-scalar
headers change with them, so guest libc and every program must be rebuilt.
A caught signal ends a sleep with `EINTR` even under `SA_RESTART`, as on
Linux, and writes the unslept time to `rem`. For wasm32 callers the futex
timeout and second-address slots are narrowed to 32 bits.

#### The kernel owns `wait4` and `waitid`, and announces child exits

`wait4` and `waitid` reach the kernel like any other syscall and park
there when no child is ready. Their status, `siginfo_t` and `rusage`
pointers become raw process addresses (channel scalar contract), so the
generated musl headers change again. The host-side wait is gone with its
contract: the `kernel_wait_child_poll` and `kernel_has_sa_nocldwait`
exports, the `KernelWaitResult` record, and the `host_waitpid` kernel
import are removed. The kernel generates SIGCHLD when it records a
child's exit, or reaps the child itself when the parent set
`SA_NOCLDWAIT` or ignores SIGCHLD; hosts no longer generate it.

Because a parked parent can now reap a zombie before the host's exit path
publishes that exit, `kernel_publish_process_exit` treats an absent pid as
already published: it returns the orphaned-group hang-up count instead of
`-ESRCH`, so that count is never held back until a later exit. Children of
synthetic init are still reaped only by publication.

#### Signal waits are kernel parks

`sigsuspend`, `pause` and `rt_sigtimedwait` park in the kernel. The
`rt_sigtimedwait` set, `siginfo_t` and timeout pointers become raw
process addresses (channel scalar contract), so its musl marshal
descriptors are gone and the generated headers change. Semantics change
too: a caught signal outside a `sigtimedwait` set now ends the wait with
`EINTR` (it used to keep waiting), and an ignored signal (`SIG_IGN`, or a
default action of ignore or continue) no longer ends any park, as on
Linux.

#### Blocking locks are kernel parks

A conflicting `F_SETLKW`, `F_SETLKW64`, `F_OFD_SETLKW` or blocking
`flock()` parks in the kernel and is re-executed there when advisory-lock
state changes; an `EAGAIN` from either call is now the caller's final
answer, never a host retry request. The kernel reads the caller's
`struct flock` itself and no longer accepts a host-staged copy (the special
scratch layout for it is gone). Guest libc is unchanged by this step.
Closing the last reference to an open file description now releases its
OFD and `flock` locks even while another open of the same tmpfs or rootfs
file remains.

#### Blocking pipe transfers are kernel parks

A blocking `read`, `write`, `recv`, `send`, `recvfrom` or `sendto` (with no
address) on a kernel pipe or pipe-backed socket that cannot proceed parks
in the kernel and re-runs on the caller's own buffer when the pipe's
readiness changes. To find that buffer the kernel reads the caller's
request from its channel, so hosts must register each address space's
main-thread channel with the new required export
`kernel_set_main_channel_addr(pid, addr)` before the image issues a
syscall. A pthread's channel is still placed by the host and not
registered, so a pthread's transfer stays on the host's retry path, as do
`MSG_DONTWAIT`, `O_NONBLOCK`, addressed datagrams, and endpoints whose
readiness the kernel cannot see.

The kernel can also publish a parked transfer's result itself. The new
host import `env.host_publish_wait_completion(pid, channel_addr, ret,
errno) -> i32` writes `ret` and `errno` into the task's channel, stores
COMPLETE and wakes the task; it returns a negated errno when it cannot
reach the process, and the kernel then queues the result as before. The
kernel publishes directly only for a successful transfer with no signal
targeting the task, a running process, and no `MAP_SHARED` mapping or
SysV attachment (`publish_directly`). A directly published
completion is still queued, with the new flag
`wait_completion_wire::FLAG_PUBLISHED` (4): the host retires its
bookkeeping for the request and must not publish it again. Adding a host
import is a breaking change for kernels (see "Imports classify in
reverse").

#### Dead image readers removed

The kernel export `kernel_rootfs_load_manifest` is removed with the RTFS
boot-manifest loader behind it: neither host called it (both load the base
tree with `kernel_rootfs_load_image`, the kernel parsing the image
itself). Separately, an image whose container carries the `KLZY` kernel
lazy-linkage section is now refused at load (`EINVAL`) instead of decoded:
nothing has written `KLZY` since the TypeScript image writer was deleted,
and every builder describes deferred files with an `SDEF` section in the
image body, so an image still carrying `KLZY` is a stale artifact to
rebuild.

`kernel_rootfs_persistence_recovery_is_pristine() -> u32` is also included
in this epoch. After an enable-persistence call returns `ENOMEM`, the host
reads it immediately within the same kernel entry: `1` means that attempt
did not publish namespace, allocation-statistic or FIFO changes. Only that
qualified refusal may trigger a one-time bounded journal conversion and
retry in the same kernel. Rust clears the marker before publication, on
reset and when refusing an already active mount. It is not a general
rollback guarantee or a durable recovery token; a post-publication resource
failure requires a fresh machine boot. Guest syscall marshalling and the
serialized journal/index formats are unchanged by this export.

Journal-state admission adds
`kernel_rootfs_set_journal_state_budget_bytes(u32) -> i32`,
`kernel_rootfs_journal_state_used_bytes() -> u32`, and
`kernel_rootfs_journal_state_memory_pressure() -> u32` in this epoch too.
Both hosts configure the smaller of 32 MiB and one eighth of the kernel
ceiling before loading the root image. The declared state allowance includes
a 256 KiB writeback reserve; limits that cannot contain that reserve are
rejected. Usage includes both ordinary and reserve-funded nodes. Rust owns
the pressure decision used by boot and live compaction, not the host's byte
transport. The journal/index formats and guest syscall marshalling remain
unchanged. Cache/scratch accounting and measured whole-process bounds are
separate acceptance requirements, not implied by these scalars.

Shared I/O admission adds `kernel_rootfs_set_io_budget_bytes(u32) -> i32`,
`kernel_rootfs_io_used_bytes() -> u32` and
`kernel_rootfs_io_limit_bytes() -> u32` under the same unreleased ABI 55.

The demand-verified base loader is another additive export in this epoch:
`kernel_rootfs_load_persistent_image(length_lo, length_hi, digest0, digest1,
digest2, digest3, digest4, digest5, digest6, digest7, data_pages, index_pages)`.
All arguments are 32-bit scalars; the digest words encode the expected
32-byte header identity in little-endian order. No host-staged pointer or
additional kernel host import is required. The image header records CRC32C
checking; a header naming the retired SHA-256 policy is refused with
`EOPNOTSUPP`. For this mounted mode, existing journal
enable exports take the physical envelope length and bind the journal to the
validated envelope identity without a whole-base hash pass. Their plain-VFSI
behavior is unchanged. Hosts explicitly requesting checked images must refuse
a kernel lacking this export rather than retrying through plain-image load.
Both host peers configure min(32 MiB, kernel ceiling/8) before image loading,
independently from namespace and journal-state quotas. This allowance includes
a fixed 2 MiB writeback-scratch slice; a limit that cannot contain that slice
is rejected, as is a reduction below currently owned ordinary credit. Usage
and limit include both slices. These scalars describe the covered Rust cache
and transaction/verification-buffer allocations, not all kernel memory, host
memory or process RSS. Remaining compaction/recovery/snapshot/FIFO/transport
admission and measured memory acceptance are still required. Guest syscall
marshalling and serialized storage formats are unchanged.


The graphics ABI 53-58 entries below record unreleased development
checkpoints on the compatibility branch. At that checkpoint main used
ABI 53; the earlier consolidated ABI 54 combined both contracts. Normal
artifacts must be rebuilt from that combined source and snapshot.

### Development ABI 53 graphics ownership and renderer acknowledgement

ABI 53 changes the meaning of existing DRM ioctls so an unmodified wlroots
compositor (cage) can drive `/dev/dri/card0`:

- **The first open of `card0` becomes the DRM master.** While no open file
  is master, `open("/dev/dri/card0")` makes the new open file the master,
  as Linux's `drm_master_open` does. Before ABI 53 a process had to call
  `DRM_IOCTL_SET_MASTER`. A second process that opens `card0` while the
  first still holds it now gets `EBUSY` from `SET_MASTER` and `EACCES`
  from the master-only ioctls (SETCRTC, PAGE_FLIP, cursor, property
  writes, `AUTH_MAGIC`).
- **RMFB of the scanout framebuffer disables the CRTC**, as on Linux. The
  new `DRM_IOCTL_MODE_CLOSEFB` releases a framebuffer but keeps the
  scanout one on screen until SETCRTC or PAGE_FLIP latches another.
- **fstat of a PRIME fd succeeds.** It reports mode `0600` with no file
  type bits, `st_size` equal to the buffer size, like Linux's anonymous
  inode. Before ABI 53 it failed with `EBADF`, so a host `MAP_SHARED`
  mapping of a PRIME fd failed.
- **Framebuffer ids are device-wide.** `ADDFB2` takes ids from one
  counter that starts after the fixed mode objects, so two open files
  never share an fb id. Before ABI 53 each open file counted from 1.
- **Framebuffers belong to the open file, not to each process holding
  it.** A `fork()` or `posix_spawn()` child shares its parent's
  framebuffers, and only the last close of the open file in any process
  removes them. Before, the child had a copy, and its close -- the
  `O_CLOEXEC` close at `exec` -- removed the parent's framebuffers and
  disabled the CRTC under a running compositor.
- **SETCRTC without a mode disables the CRTC**, as on Linux: the request's
  `fb_id` is ignored. More than one connector fails with `EINVAL`.
- **`DRM_IOCTL_GET_CAP` of an unknown capability fails with `EINVAL`**, as
  on Linux. Before ABI 53 it reported 0.
- **A null array pointer with a nonzero count fails with `EFAULT`** in the
  KMS queries that copy arrays out.
- **`/dev/dri/card0` and `/dev/dri/renderD128` report `st_rdev` 226:0 and
  226:128**, the Linux DRM numbers.
- **`socket(AF_NETLINK, SOCK_RAW or SOCK_DGRAM, NETLINK_KOBJECT_UEVENT)`
  succeeds.** Other netlink socket types fail with the new errno
  `ESOCKTNOSUPPORT` (94).
- **A read-only `sysfs` is mounted at `/sys`**, and `/proc/mounts` lists it.

The KMS ioctls the port added (plane and property queries, `SET_CLIENT_CAP`,
`GET_MAGIC`/`AUTH_MAGIC`, cursor, `CREATE_LEASE`, `CLOSEFB`) each have an
ioctl contract in `crates/shared/src/ioctl_contract.rs`.

The kernel fork/exec state record moves from `FORK_VERSION` 19 to 20: it
carries each card0 open file's `DRM_CLIENT_CAP_UNIVERSAL_PLANES` and magic
token and each AF_NETLINK socket's port id and groups, and no longer
serializes a card0 file's framebuffers or framebuffer id counter.

ABI-bound artifacts require rebuilding for ABI 53; the strict
`__abi_version` equality check rejects earlier programs. Validation of the
combined implementation is tracked in the graphics compatibility inventory.

The kernel's `host_gl_create_context` import now returns `i32`: zero
acknowledges a live native or forwarded renderer, and a negative errno
rejects creation without publishing a context in the kernel. This replaces
the old void result, under which renderer-less hosts and failed WebGL
allocations appeared to create a context successfully. The host rolls back
partial device ownership and permits a subsequent attempt. EGL reports
`EGL_NO_CONTEXT` with `EGL_BAD_ALLOC` when this allocation fails.

### Development ABI 54 independent graphics sessions

Every initialized GL open file description receives a nonzero kernel-owned
session identity. The `host_gl_bind`, `host_gl_unbind`,
`host_gl_create_context`, `host_gl_create_surface`,
`host_gl_destroy_surface`, `host_gl_submit`, `host_gl_present` and
`host_gl_query` imports append this `u32` identity to their parameters.
This replaces process-only routing, under which a second open overwrote
the first command buffer and either close could retire the other renderer.
Host registries, forwarding messages, queues and KMS canvas claims now
retain independent sessions within a process. Unsigned identities remain
unsigned when Wasm passes them to JavaScript as signed `i32` arguments.

`GlContextAttrs` stays 16 bytes: `client_version` at offset 0, two reserved
zero words at offset 4 and an output `context_id` at offset 12. Context
creation is now an `InOut` ioctl so the ordinary marshaller validates the
result destination before allocation. Input `context_id` must be zero;
successful acknowledged creation returns a fresh nonzero kernel identity.
Destroy/recreate never reuses it. EGL uses that returned identity for
foreign texture imports instead of assuming context 1.

A GL renderer and its command memory belong to their creating process.
Inherited or transferred file descriptions retain that ownership: GL
operations from another process fail with `EACCES`, that process's mapping
cleanup leaves the owner's renderer intact, and final open-description
cleanup names the original owner. GEM/PRIME sharing keeps its existing
open-description semantics. This does not implement EGL share groups or
claim complete graphics fork/exec validation.

All ABI-bound programs, SDK libraries, package archives and images require
the normal ABI 54 rebuild. There is still one backend context and surface
per session, and the EGL facade still exposes one context; multiple EGL
contexts, context-specific encoders and shared objects remain open work.

### Development ABI 55 thread-current authority and window retargeting

`GLIO_MAKE_CURRENT` now takes an input-only 12-byte `GlMakeCurrent`:
`context_id`, `draw_surface_id`, `read_surface_id` (three `u32` words).
All zero releases the caller's current bindings. A nonzero context with
zero surfaces binds surfaceless. The kernel uses the authoritative caller
TID, rejects another thread's live ownership, and publishes a replacement
only after host acknowledgement. Submit, query and foreign-texture access
require that current thread; thread exit releases it. Destroying a current
context or attached surface reports `EBUSY`.

The host import is now
`host_gl_make_current(pid, ctx, draw, read, session) -> i32`. Zero means
accepted; negative errno leaves the old binding intact. Release is an
idempotent metadata operation that succeeds without waiting for a renderer.
Forwarded binds use an independent bounded acknowledgement mailbox and
copied drawable scalars, preserving the guest-memory ownership contract.

`GLIO_UPDATE_SURFACE` (`0x4A`, input-only 32-byte `GlSurfaceAttrs`) replaces
an existing GPU window target without destroying the surface or its current
references. The kernel resolves its handle to a global BO identity before
calling `host_gl_update_surface(pid, surface, attrs, len, session) -> i32`.
Failure preserves the old target. Wayland-EGL only publishes its replacement
buffer after acceptance. This currently supports existing GPU window
targets on the same native renderer; the full surface model remains open.

Regenerated declarations, snapshot, resolver and graphics package floors
match ABI 55. All kernels, hosts, SDK archives, programs, packages and images
require the normal rebuild; prior artifacts must not be restamped. Focused
source checks do not constitute that deferred combined-artifact validation.

### Development ABI 56 display-generation authority

`GLIO_INIT` changes from an input-only four-byte operation version to a
16-byte input/output `GlInitInfo`: `op_version`, `role`, signed
`display_fd`, and `display_id`. Display role 1 requires fd -1 and ID 0;
the kernel returns a fresh generation identity. Object role 2 requires
a live display descriptor owned by the same process and its matching
generation. Duplicated descriptors retain the same authority; reusing
a descriptor number for a later generation does not revive old sessions.

Display roots cannot map command memory or create renderer objects.
Termination or final root close revokes new object creation and positive
make-current requests. Existing current object sessions retain submit,
query, release and destruction paths. Closing a root sends no renderer
unbind because the root never allocated a renderer.

The EGL library now opens separate display and object descriptions,
rolls both back on failed initialization, and revokes the root when
terminated. Subsequent C generation records permit reinitialization while
old current resources remain retained, using this existing wire contract.
Public multiple contexts within one generation and independent surfaces
remain incomplete. Normal guest-artifact validation is still pending.

The snapshot, ioctl marshalling, generated constants and standalone
resolver are regenerated for ABI 56; graphics operation version stays 5.
Prior ABI-bound artifacts require the normal rebuild. Full SDK, program,
package and image provisioning and combined integration validation remain
deferred; focused source checks do not establish artifact compatibility.

### Development ABI 57 acknowledged surface creation

`GLIO_CREATE_SURFACE` changes from 32-byte input attributes to a 36-byte
input/output `GlSurfaceCreateInfo`: the existing attributes followed by
`surface_id`. The ID must be zero on input and is fresh and nonzero on
success. Width and height return the backend-accepted dimensions. The
caller receives its original local target GEM handle; only a private
kernel copy carries the translated host BO ID. Failed creation preserves
caller bytes, current/context state and backing ownership.

`host_gl_create_surface(pid, surface, attrs_ptr, attrs_len, session)` now
returns an i32 status. Its mutable attributes span is the 36-byte private
kernel argument. Zero acknowledges accepted native storage and dimensions;
negative errno rejects it. Candidate destruction is identity checked and
ordered before backing release, covering lost acknowledgement cleanup.
Surface IDs are no longer scoped magic values of 1. The C client consumes
the returned identity when binding. `GLIO_UPDATE_SURFACE` retains its
32-byte input wire; command operation version remains 5.

The main-thread fallback uses copied creation scalars and the same fixed
independent query mailbox, with eight reply bytes for dimensions. It never
receives guest memory. Native allocation remains private until accepted
completion; cancellation frees it. Forwarded swap reuses that mailbox for
an acknowledged owner selection, visible-target blit and flush. Generated constants, ioctl marshalling,
snapshot and standalone resolver move together to ABI 57. Old product
artifacts must be rebuilt through the normal graph. Focused source/native
checks do not prove the deferred combined guest artifact closure or full
public cross-session surface routing; see the compatibility ledger.



The subsequent cross-session binding work retains ABI 57 and the existing
12-byte make-current wire. Live same-process/same-generation surface IDs
may now come from other object sessions. Kernel-private surface records
retain BO storage for current selectors after owner retirement; existing
valid own-surface and surfaceless requests retain their protocol behavior.
The host resolves those identities on the same renderer. No host import,
message layout or serialized fork field changes in that additive step.


### Development ABI 58 shared context construction

`GlContextAttrs` remains 16 bytes, with client version at offset 0,
`share_context_id` at 4, reserved u32 at 8 and returned context ID at 12.
A zero share identity requests an independent object group. A nonzero
identity must name a live context of the same process/display generation.
The kernel rejects invalid authority before host entry and publishes the
new context only after native or forwarded group creation acknowledges it.
The source may remain current on another thread. Its later destruction
does not revoke a surviving peer's object group.

The host import signature and command operation version 5 are unchanged.
Native construction joins shared object maps on one renderer. Main-thread
fallback receives only a reviewed source session ID in the existing fixed
creation mailbox; cancellation retires the unpublished member. Context
bindings, errors, framebuffer/vertex-array containers and default textures
remain local. Snapshot field metadata, generated constants and the
standalone resolver move to ABI 58 together. Normal SDK/program/package/
image artifacts must be rebuilt; focused source checks are not evidence
for that deferred closure. The public C shared-object layer remains open.


### Additive graphics operation table 6 within ABI 58

The private client-array upload commands add `OP_BEGIN_CLIENT_ARRAY`
(0x0105) and `OP_END_CLIENT_ARRAY` (0x0106), both with empty payloads. They
retain and restore the actual context-local ARRAY binding, including an
unnamed buffer kept alive after another context deletes its public name.
Existing operation tags/payloads, imports, ioctls and query layouts retain
their meanings. The kernel forwards command bytes without decoding them.

`shared::gl::OP_VERSION` therefore advances independently from 5 to 6;
`ABI_VERSION` stays 58. GLIO_INIT accepts compatible tables 1 through 6
and rejects zero/future tables with ENOSYS. Rust, C and TypeScript table
constants change together. The source/snapshot check confirms the ABI
snapshot and generated outputs remain unchanged. This additive command
policy does not cover incompatible payload or syscall semantic changes.


### Additive graphics operation table 7 within ABI 58

`QOP_GET_UNIFORM_VALUES` (0x001F) adds a 12-byte input containing program,
signed location and a 0/1 integer-result selector. Its fixed 76-byte output
contains status, value count, sixteen value words with zero padding and
the checked completion marker at offset 72. The renderer supplies count
and values in one read; C validates the envelope before publishing output.
Existing query tags/layouts, syscalls and imports retain their meanings.

`OP_VERSION` advances from 6 to 7 under the independent command-table
policy. Global ABI stays 58, with unchanged snapshot/generated outputs.
INIT accepts compatible tables 1 through 7; the focused kernel regression
includes 1/5/6/7 and rejects zero/future tables. This addition removes the
C uniform-width cache; it does not promise compatibility for an older host
that cannot decode the new tag.


### Additive graphics operation table 8 within ABI 58

`QOP_GET_ACTIVE_UNIFORM_INFO` (0x0020) adds the checked active-attribute
chunk layout for uniform reflection: program/index/offset/capacity input,
then status, total length, size, type, capacity bytes and completion.
`QOP_LOOKUP_UNIFORM` (0x0021) adds bounded inline or token-checked name
transfers: action/program/token/length-or-offset plus optional bytes.
Its checked 16-byte reply contains status, token, signed location and
completion magic. INLINE/BEGIN/CHUNK/COMMIT/ABORT are 0/1/2/3/4; each
message fits the existing independent 64 KiB query transport.

Existing tags/layouts/imports/syscalls retain their contracts. Repeated
legacy location lookups now return a stable opaque index, correcting the
GLES semantics without changing its wire. New queries independently
advance `OP_VERSION` to 8; ABI stays 58 and snapshot/generated outputs are
unchanged. INIT accepts compatible 1..8, with explicit 1/5/6/7/8 coverage
and zero/future rejection. This does not establish shader-name translation
beyond WebGL's limits or full uniform conformance.


### Development ABI 59 combined main and graphics interfaces

This section records the earlier unpublished ABI 59 integration checkpoint.
The consolidated ABI 54 below supersedes its numeric label; its graphics
contracts remain part of the combined source.

At that checkpoint, ABI 59 combined main's ABI 53 xattr marshalling,
scalar contracts and
exchange imports/exports with the graphics session, thread-current,
display-generation, independent-surface and shared-context contracts
developed through ABI 58. Operation table 16 remains independently
versioned. Generated declarations and the full snapshot must describe
both sets of interfaces. Rebuild normal SDK/kernel/program/package/image
artifacts through the existing build graph; prior artifacts cannot be
restamped or reused across the changed ABI.

Kernel-only export inspection is sufficient to regenerate the snapshot,
not to establish runtime or compositor compatibility. The compatibility
ledger records exact integration evidence and unrun normal build gates.


### ABI 54 consolidated main and graphics interfaces

Current main `5cd771bff8` uses ABI 53. The user requested one version above
main for this unpublished effort, so the combined implementation now uses
ABI 54. It includes main's current process/orphan lifecycle behavior and
all graphics interfaces developed under the earlier provisional numbers
52-59. Those numbers remain historical evidence only. No old artifact is
made compatible by renumbering or restamping it.

This earlier ABI 54 consolidation is superseded by ABI 55 below. Regenerate the full snapshot,
C/TypeScript declarations and standalone resolver from the combined source.
Normal SDK/kernel/program/package/image artifacts must be rebuilt together
before the complete consumer/conformance phase. The independent GL
operation table is independently versioned; its current version is 17.

Operation table 17 adds retained native-fence create/status/release queries
and a flush acknowledgement. Fence requests carry a client-known nonzero
u32 token and return four u32 words (status, echoed token, signaled bit,
reply magic). Status/release authorize retained object sessions without a
current context; creation retains live-display/current-thread checks. No
marshalled structure or kernel-import signature changes. The combined
effort now uses ABI 55 after integration of main ABI 54.


### Development ABI 55 graphics compatibility combined with main

ABI 55 combines the graphics interfaces above with main ABI 54, including
the kernel-owned wait and executable-admission changes in PR #1581. At this earlier checkpoint, 55 was the single epoch for the unpublished
graphics effort. ABI 56 below supersedes that numeric label.
The independent GL operation table remains 17. Fork-state version 21
combines graphics inheritance with main's executable OFD inheritance;
both preceding branches independently used fork-state version 20.

Regenerate the complete snapshot, C/TypeScript declarations and standalone
resolver, then rebuild normal SDK, kernel, program, package and image
artifacts. Previous ABI 54 test results remain historical evidence and
do not validate this combined implementation.
### ABI 55 programs bind only to the program surface

The persistence integration retains program ABI 55 and advances the separate
kernel-host adapter to 3 for the required positioned-storage imports and
changed host-facing admission contracts. Programs are not admitted using the
old whole-snapshot digest; this requires one rebuild onto main's program-only
digest, not an archive of the earlier runtime.

Every built program carries a 32-byte `kandelo.abi.contract` digest, and
the host refuses to run a program whose digest differs from the running
kernel's (see [Which changes force a program
rebuild](#which-changes-force-a-program-rebuild)). Until ABI 54 that
digest hashed the whole snapshot. A change that only the kernel and the
host can see, such as a new optional kernel export the host may call,
therefore changed every program's digest and forced every program,
package archive, test fixture and VFS image to be rebuilt, although none
of them could observe the change.

From ABI 55 the digest hashes `ABI_VERSION` plus only the snapshot
sections a running program depends on. `xtask dump-abi` assigns each
section a surface where the section is produced and records the
assignment in the snapshot's new `abi_surfaces` key; the digest refuses a
snapshot in which any section lacks exactly one surface.

Structural changes (recorded in the snapshot):

- **New top-level key `abi_surfaces`** with two lists, `program` and
  `kernel_host`, naming every section.
- **Digest framing.** The digest's domain string is now
  `kandelo-program-abi-contract-v2`; it covers the program sections only.

- **The kernel-host version is its own epoch.** `HOST_ADAPTER_VERSION`
  becomes 2. The host now requires the kernel's manifest to name exactly its
  own version (it used to accept any kernel requiring at most its own), and
  incompatible kernel-host-only changes bump it instead of `ABI_VERSION`
  (see [Changes that require a version bump](#changes-that-require-a-version-bump)).

Changing what the stamp covers changes every program's digest once, so
every program, package archive, test fixture and VFS image is rebuilt for
55. After that, kernel-host-only changes, compatible or not, leave them
valid.


### ABI 56 graphics compatibility combined with program-surface main

The maintainer approved merging main's host-adapter ABI 4 on 2026-11-07.
It combines main's incompatible initial-process launch interface with all
unpublished graphics contracts below. Program ABI 56, GL table 17 and
fork-state version 21 remain unchanged. The original host-3 allocation
explained below is historical; rebuild kernel and host together for 4.
The same decision raises the supported program baseline to 56 because no
ABI-55 deployment exists. Preserve frozen v55 fixtures unchanged and build
fresh v56 fixtures through the normal SDK path. Old program-55 executables
must fail admission, rather than receive a compatibility shim or new stamp.
See [persistent-program compatibility](persistent-program-compatibility.md).

Main `cb0a8226c965` uses program ABI 55 and kernel-host version 2. The
combined graphics effort uses program ABI 56, one above current main,
and preserves the new program-only contract digest and exact kernel-host
version check. Keep 56 across increments of this unpublished effort.
Kernel-host version 3 covers the incompatible graphics import signatures,
session routing, acknowledged resources and exact DRM file/grant identity.
The same unpublished host3 contract also includes the required read-only
`host_proc_compare_bytes(pid: i32, addr: i64, snapshot: i32, len: i32) -> i32`
import used by file-mapping publication. The snapshot pointer names an
initialized Rust slice lent only for that synchronous comparison. Results
are exactly0 for equal,1 for different,2 for unavailable native comparison,
or negative errno. A result of2 triggers the normal separately validated
owned-copy read; it never means equality. All native authority remains
inside the synchronous host call. Both hosts must implement it. Earlier development
host3 kernels and hosts are not interchangeable with this regenerated
contract; rebuild them together. This completes the already-reserved
successor to main's host2 rather than allocating another development ABI.
The GL operation table stays 17 and fork-state record version stays 21.

The required kernel-host export `kernel_get_process_exec_generation`
copies the current image's unsigned 64-bit generation into an exact
eight-byte host scratch lease, in little-endian order. Its arguments are
`(pid: u32, output: *mut u8, capacity: u32)` and its result is eight on
success or negative errno without output mutation. Pending spawn children
may register before publication; absent and reaped limbo identities
return ESRCH. Keep status separate from the generation's full 64 bits.
The getter supports binding a host registration to its actual Rust image;
it does not grant deferred cleanup authority or enable public retained
query scheduling. This addition completes the same unpublished host3
contract and requires matching regenerated kernel/host artifacts.

The same unpublished host3 contract makes the five DRI/GL cleanup imports
return `i32`: `host_gbm_bo_unbind`, `host_gbm_bo_destroy`,
`host_gl_unbind`, `host_kms_rmfb` and `host_kms_drop_master`. They were
void, so a host that failed to release a buffer, framebuffer, grant or GL
session was indistinguishable from one that succeeded. The only value a
host may return is `wasm_posix_shared::dri_cleanup_status::COMPLETE`
(`0`). A host that cannot finish reports a fatal host fault by throwing
out of the import, which stops the kernel instance; the kernel traps on
any other returned value. An earlier revision of this unpublished contract
also defined `1` (host retained) and recorded negative refusals and lost
unbind writebacks in `/proc/kandelo/writeback_losses`; both are removed,
since a release the host cannot finish is a host-internal fault, not a
recoverable loss. The `dri_cleanup_status` kernel-host snapshot section
and the generated `DRI_CLEANUP_COMPLETE` TypeScript constant carry the
contract. Earlier host3 kernels and hosts are not interchangeable with this
contract; rebuild them together.

The same unpublished host3 contract adds the kernel export
`kernel_report_host_mapping_writeback_error(pid, map_addr, dev, ino,
told_fd)`. The host calls it when it cannot write a mapping's dirty bytes
back to a host-mounted file, so the kernel records the loss and reports it
as `EIO` once to every open description of the file (identified by its
`host_fstat` device and inode), as it does for kernel-owned files.

The same unpublished host3 contract adds the required import
`host_proc_quiescent_epoch(pid: i32) -> i64`. It returns the mutation
epoch of the process's memory while the process is provably quiescent
(every thread channel at `CH_PENDING`, no vfork child sharing the
memory) and -1 otherwise; the host changes the epoch before any guest
code of the process can run again and at every host write into its
memory, including each `host_proc_write_bytes`. The kernel uses it to
prove a shared-mapping comparison redundant (`CleanStamp` in
`crates/runtime-core/src/memory.rs`). A required import is an
incompatible kernel-host change, so a host3 kernel or host from before
it is not interchangeable with one after it; rebuild them together. The
program digest is unchanged, so programs, packages and images stay
valid. `scripts/check-abi-version.sh` classifies the change as
incompatible against a base from inside this unpublished family (for
example `ABI_CHECK_BASE_REF=07e8e10aec`) and as consistent against main,
whose kernel-host version is 2; the decision to keep it within host 3
follows the treatment of `host_proc_compare_bytes` above.

The same contract changes what `kernel_shared_mapping_sync_process`'s
`force` argument means (`sync_force` in `crates/runtime-core/src/memory.rs`,
`KERNEL_SHARED_MAPPING_SYNC_*` in `host/src/kernel/driver.ts`): `0` is a
syscall completion, at which the kernel pulls every other mapper of the
process's kernel-owned files and refreshes the process; the new `3` is a
syscall entry, at which it does no kernel-file work and only synchronizes
SysV attachments; `1` stays a forced publication (fork, exec preflight,
exit, teardown); and `2`, which claimed a completion unchanged since its
entry, is retired and read as `0`. The signature is unchanged, so the
snapshot does not record it, but a host and kernel from either side of the
change are not interchangeable: an older kernel reads `3` as a forced sync
(correct, slower), while an older host would never pass `3` and would
leave a newer kernel pulling at both boundaries. Rebuild them together.

The same contract drops the four optional kernel exports
`kernel_gl_query_capture`, `kernel_gl_query_session`,
`kernel_gl_query_advance` and `kernel_gl_query_release`, and the reserved
`host_gl_query` operation `0x7ffffffe` they drove. Only a test hook ever
called them: production `GLIO_QUERY` runs synchronously within the ioctl.
A guest query with that operation number now reaches the renderer as an
unknown operation.

Regenerate the snapshot, C/TypeScript declarations and standalone resolver
from the merged source. All normal SDK, kernel, program, package and image
artifacts require rebuilding for the combined program surface. Historical
ABI 55 graphics results do not validate the newly combined implementation.

### Additive glGetError drain within ABI 56 and operation table 17

`QOP_GET_ERROR` gains an 8-byte input form: the existing ES2 client-flag
mask followed by `shared::gl::error_drain::REQUEST` (`0x4744524e`). Its
reply is exactly 44 bytes: count, retained, eight error slots and
`QUERY_REPLY_MAGIC`. The renderer captures native flags, merges the mask,
then moves up to eight recorded flags, oldest first, into the reply and
removes them from the context; `retained` is 1 when flags remain. Unused
slots are zero. The empty and 4-byte inputs keep their exact pop-one
meaning and 4-byte reply, so existing binaries are unaffected. The kernel
forwards query bytes without decoding them, so no ioctl, marshalled
structure, snapshot section or program digest changes; Rust, C
(`gl_abi.h`) and TypeScript (`ops.ts`) mirror the constants.

The operation table stays 17 under the unpublished program 56 / host 3 /
GL 17 / fork 21 family: like the multisampled surface configs below, this
is a new accepted form of an existing value. A libGLESv2 built with it
needs a renderer that decodes it; an older renderer rejects the 8-byte
input with `EINVAL`, which libGLESv2 reports as `GL_INVALID_OPERATION`
rather than misreading a reply. Packages linking libGLESv2 must be rebuilt
to use the form; `libc/glue` is a global package input, so the normal
build re-keys them.

The guest semantics that depend on it (answering later `glGetError` calls
locally until the next device request) are described in
`docs/architecture.md` with the host error-flag contract.

### Ordered guest error observations within ABI 56 and GL table 17

`OP_ERROR_OBSERVED` (`0x001f`) adds an 8-byte payload containing two
little-endian u32 masks: the pending command-predicted flags and the single
flag bit already returned locally. Both use bits 0,1,2,5,6 for the five ES2
flags; the consumed mask is zero or one bit of the pending mask. Malformed
records reject the complete batch before effects. The host consumes only
that flag in the selected context, at this position in the stream. It
neither clears other flags nor interrupts private upload transactions.
The audit compares the pending mask with its independent host validator
before consumption; a mismatch is fatal in fatal mode. Production consumes
the locally reported flag without trusting the expected mask to change
command acceptance or any other context's state.

Existing operations and layouts remain unchanged. The kernel forwards
opaque command bytes, so no syscall, marshalled structure, snapshot section
or program digest changes. Rust, C and TypeScript mirror the new constant.
Keep program 56 / unpublished host 3 / GL 17 / fork 21. Old binaries retain
their existing error drains. New libGLESv2 consumers need the updated host:
an older host rejects the new record with `EINVAL`, rather than silently
misreading it. Rebuild the libraries, linked consumers and host together
through the normal build graph. Both SDK layout checks and the current
kernel/snapshot check pass without changing the reserved family.

### Ordered transport-error observations within ABI 56 and GL table 17

`OP_TRANSPORT_ERROR_OBSERVED` (`0x0020`) has an empty payload. It denotes
an `INVALID_OPERATION` already returned by a failed guest transport call.
The host consumes only that coalesced flag at this record's exact position,
leaving other flags, other contexts and errors from later commands intact.
It performs no native operation or upload interruption. Unlike the ordinary
`OP_ERROR_OBSERVED`, this record claims no exact knowledge of other flags.
The existing exact-mask audit remains unchanged. Nonempty payloads reject the
whole command batch before effects.

The C failure path reserves its header in advance alongside the existing
error trailer, without allocation or another submission. Consecutive failed
observations with no intervening record coalesce; this bounded scan runs only
on failure. This does not recover arbitrary error flags lost with an unknown
error-drain reply; retained drain-reply custody remains unfinished work.

The new optional Program section `gl_transport_error_observation` records
this command without changing any previous snapshot entry. Its addition
changes the program-contract digest. Keep versions56/3/17/21, and rebuild
matching SDKs, linked programs, kernel and images normally. Old programs keep
their existing path; an old host rejects the new record rather than silently
accepting it. Future changes to this established section are exact-match
compatibility checks, including its error value, empty payload and effect.

### Additive multisampled surface configs within ABI 56

Two existing values gain new accepted forms; no layout, operation number
or snapshot record changes. `GlSurfaceAttrs.config_id` on
`GLIO_CREATE_SURFACE` is a storage config word: the low byte stays `1`
(RGBA8 with DEPTH24_STENCIL8) and bits 8..16 carry a sample count, zero
for single-sampled storage or 2..31 (`shared::gl::surface_config`). The
kernel rejects every other word with `EINVAL`; the host rejects a count
its renderer cannot allocate exactly with `EINVAL`. `GLIO_UPDATE_SURFACE`
still requires `1`: it names single-sampled BO storage, and a
multisampled surface keeps its multisampled storage across a retarget.
`QOP_SURFACE_CAPABILITIES` accepts a 20-byte reply in addition to the
16-byte one: width, height, pixels, the supported sample-count mask (bit
n = n samples) and the completion magic. Existing binaries keep sending
config `1` and the 16-byte query unchanged. A libEGL built after this
addition sends the 20-byte query from `eglInitialize`, so it needs a
kernel and host with this change, as the additive-epoch rule below
describes.

### Additive robust-access context flag within ABI 56

`GlContextAttrs` word 2 (offset 8), previously a reserved zero, is now
`flags`. Bit 0 is `shared::gl::CONTEXT_FLAG_ROBUST_ACCESS`: EGL created
the context with `EGL_CONTEXT_OPENGL_ROBUST_ACCESS(_EXT)` = `EGL_TRUE`,
and the host keeps every draw's vertex fetches in range for it (robust
buffer access, `host/src/webgl/robust-access.ts`). The kernel and host
reject any other bit with `EINVAL`. The layout is unchanged; the
snapshot records only the field's new name. Existing binaries send zero
and are unaffected. A libEGL built after this addition sends the flag for
robust contexts only, so those need a kernel and host with this change.

Within the same family, the host reports a lost WebGL renderer (a
graphics reset) as `ENODEV` on `GLIO_SUBMIT`, `GLIO_QUERY`,
`GLIO_PRESENT`, `GLIO_MAKE_CURRENT` and shared `GLIO_CREATE_CONTEXT`,
where present and make-current previously answered `EIO`. Earlier
libEGL builds already map `ENODEV` to `EGL_CONTEXT_LOST`.

### Additive vblank-time export within ABI 56

`kernel_vblank_elapsed(elapsed_us: u32) -> u32` is an additive kernel
export (the kernel-host surface; programs are unaffected). It counts one
vblank that happened `elapsed_us` microseconds before the call: the
kernel stamps it with its own `CLOCK_MONOTONIC` minus that age, never
earlier than the previous vblank's time. The browser host passes the age
of the display frame (`requestAnimationFrame`) that the vblank landed on,
so flip events, `WAIT_VBLANK` replies and out-fences carry the frame's
time rather than the moment the kernel worker got to run; timer vblanks
pass 0. `kernel_vblank()` remains and is now `kernel_vblank_elapsed(0)`.
WHY an age rather than an absolute time: the host's frame clock and the
kernel's `CLOCK_MONOTONIC` source need not share an origin, only a rate.
A host that finds no `kernel_vblank_elapsed` export calls `kernel_vblank`,
which stamps the call time as before. `HOST_ADAPTER_VERSION` is unchanged:
no export the host requires and no import the kernel requires changed.

### Host adapter 28: Kernel-owned image operation ordering

Shared-memory image mutations use Rust-issued, exact-task operation tokens through the group storage action protocol. The kernel serializes mapping, fork and pthread-control reservations per execution image; cancellation can remove a queued operation without admitting its successor ahead of earlier live work. A pause must carry the ready operation token whenever that image has queued work. Outstanding operations prevent reclamation. The host retains only completion wake subscriptions for this queue. New actions and the strengthened pause contract require host adapter 28; program ABI 56 and its frozen baseline remain unchanged.

### Host adapter 46: Portable disk image export

Live portable image export adds `host_resolve_export_lazy_url`. The host
resolves addresses with the source image's transport configuration and
returns a bounded URL for the Rust image writer. The guest program ABI stays
at 56.

## The snapshot

`abi/snapshot.json` is generated by `cargo xtask dump-abi` from the
authoritative Rust sources and the freshly-built kernel `.wasm`. It
captures:

- `abi_version` — the integer [`ABI_VERSION`](../crates/program-abi/src/lib.rs).
- `abi_surfaces` — which surface each other section belongs to:
  `program` (bound into every program's `kandelo.abi.contract` digest),
  `kernel_host` (checked only between the kernel and the host) or
  `frozen_baseline_record` (checked and frozen, but outside the digest;
  see [Frozen baseline records](#frozen-baseline-records)). See
  [Which changes force a program
  rebuild](#which-changes-force-a-program-rebuild).
- `platform_limits` — the advertised `ARG_MAX`, `PATH_MAX`, and `IOV_MAX`
  values plus defensive process-startup argv/environment count caps generated
  into the TypeScript host and public musl headers.
- `process_metadata_contract` — generated argv/environment kind selectors
  consumed by the replace-both token-bound host/kernel transaction.
- `process_snapshot_wire` — the packed process-table count prefix, 36-byte
  header, and every field offset shared by the Rust producer and TypeScript
  parser.
- `spawn_contract` — the complete non-forking spawn wire contract: syscall
  number, header and action layouts, opcodes, transported attribute bits,
  defensive count caps, public-limit aliases, and derived whole-blob ceiling.
  Any change to either this section or `platform_limits` is classified as
  breaking unless the ABI epoch changes.
- `channel_header` — field offsets and sizes in the channel header,
  read from `shared::channel::*` constants, including the generated
  request-flags word and known-bit mask.
- `channel_scalar_contract` — syscall arguments and results that must preserve
  signed or unsigned 64-bit values rather than taking the default 32-bit
  scalar path.
- `channel_signal_area` — signal-delivery slot offsets in the trailing
  bytes of the channel data buffer.
- `channel_buffers` — data buffer offset/size and minimum channel size.
- `channel_status_codes` — numeric values of `ChannelStatus` variants.
- `marshalled_structs` — per-struct layout (`size`, then `fields[]`
  with `name`, `offset`, `span`). `span` is bytes until the next field
  (or end of struct), so it includes alignment padding and catches any
  layout shift.
- `process_native_layouts` — the generated wasm32/wasm64 musl layouts used
  when the host reads native process records, including `iovec`, `msghdr`,
  `cmsghdr`, `siginfo_t`, `sigevent`, `group_req`, and
  `group_source_req`, plus the shared socket constants needed to interpret
  `SCM_RIGHTS`.
- `syscalls` — every syscall number named by the shared ABI metadata:
  the core `Syscall::from_u32` table plus `abi::extended_syscalls`
  entries for host-visible kernel/control syscalls that are not yet in
  the core enum.
- `syscall_arg_descriptors` — host marshalling descriptors for pointer
  arguments, including direction, size source, size multipliers/additions,
  fixed byte lengths, pointer nullability/requiredness, and any
  return-value-based copy-back adjustment. Generation tests require every
  pointer descriptor to select exactly one of nullable or required, compare
  the complete reviewed nullable set, and keep option-sensitive `prctl` out of
  this generic table.
- `pathconf_names` — the shared numeric `_PC_*` vocabulary consumed by the
  kernel, generated host bindings, and libc wrappers.
- `host_adapter` — Rust-owned boot manifest metadata consumed by host
  adapters: manifest layout, host adapter protocol version, required
  worker feature bits, and required/optional kernel exports.
  Export requirements are compared by name. Reordering the lists preserves
  compatibility.
- `process_memory_layout` — Rust-owned process memory layout metadata:
  Wasm page size, default process memory settings, main control pages,
  pthread slot page offsets, and the process-wasm thread-slot declaration
  contract.
- `custom_sections` — names of wasm custom sections that participate in
  the ABI: `kandelo.fork.linked_frames` for the linked-continuation layout, and
  `kandelo.fork.capabilities` for fork role and activation-safety claims.
- `process_expected_globals` — globals every user process instance is
  expected to expose for the host to thread through fork/exec.
- `program_artifact` — requirements checked on instrumented user programs
  before they can be published: the linked-frame descriptor schema, its
  wasm32/wasm64 header sizes, the three transactional frame imports, and
  the seven `kandelo_fork_*` control exports with pointer-width-aware signatures,
  plus the capability-section version, known bits, and required safety bit.
  The descriptor width, function signatures, capability claims, and the
  module's single memory address width are validated as one contract.
  WHY this is snapshot-owned: a program can otherwise pass kernel ABI checks
  yet fail only when its first `fork()` reaches a newer host.
- `kernel_exports` — every non-toolchain export in the built kernel
  `.wasm`: function signatures (`(params) -> (results)`), global
  types/mutability, memory + table entries. Toolchain-internal
  symbols (`__wasm_call_ctors`, `__data_end`, `__llvm_*`, etc.) are
  filtered out by `shared::abi::export_is_tracked`. For immutable
  globals whose name matches `ABI_VALUE_CAPTURE_PREFIXES` (today
  `__abi_*`), the initial value is captured as well — so a change to
  an ABI-flag constant moves the snapshot directly.
- `kernel_imports` — every entry of the built kernel's import section:
  each `env.host_*` function with its rendered signature, and the shared
  `env.memory` with its type and maximum size. This is the contract every host
  (Node.js, browser, the native test host) must satisfy before the
  kernel can be instantiated. It is read from the artifact, not from the
  `extern` block in `crates/kernel/src/wasm_api.rs`: an import nothing
  calls is dead-code-eliminated, and a host is not required to supply an
  import the module does not have. See [Imports classify in
  reverse](#imports-classify-in-reverse).
- `export_deny` — the filter lists themselves (`deny_prefixes`,
  `deny_exact`, `value_capture_prefixes`). Making the filter part of
  the snapshot means adding or removing a pattern is itself an
  ABI-relevant change, tracked by the normal diff.

Fields are sorted alphabetically at every level, and the generator
writes the same bytes for the same input — the snapshot is a pure
function of the checked-in source.

The same generator also owns the cross-language consumers of these snapshotted
constants. Advertised `ARG_MAX`, `PATH_MAX`, and `IOV_MAX`, plus the
process-startup argv/environment count caps, live in
`crates/shared/src/lib.rs::platform_limits`; `cargo xtask bindings` writes
their TypeScript consumer and the public musl
`bits/kandelo_limits.h`. The non-forking spawn wire contract lives separately
in `crates/shared/src/lib.rs::spawn_contract`; the generator writes its C
consumer to
`libc/musl-overlay/src/process/wasm32posix/spawn_contract.h`. The private spawn
header aliases the public generated limits—including the startup count
caps—and adds the four-byte string-offset
width; all field offsets in the 40-byte header and 28-byte action record; the
five action opcodes; musl's complete transported attribute byte; the
spawn-only action count cap; and the derived 8,417,320-byte whole-blob
ceiling. Rust, TypeScript, and C therefore consume the same numeric wire
contract. Transporting all eight attribute bits is distinct from implementing
them: the kernel currently acts on `RESETIDS`, `SETPGROUP`, `SETSIGDEF`,
`SETSIGMASK`, and `SETSID`, while `SETSCHEDPARAM`, `SETSCHEDULER`, and
`USEVFORK` remain uninterpreted. The shared startup counts and spawn-only
action/complete wire caps are defensive representation limits, not new POSIX
promises.

Channel scalar widths are likewise Rust-owned. The generator writes
`host/src/generated/abi.ts` and
`libc/musl-overlay/include/bits/kandelo_channel_scalars.h` from
`crates/shared/src/channel_scalar.rs`; the ABI snapshot records the same
contract. Neither file is committed: builds generate both whenever their Rust
source changes (`host/scripts/ensure-bindings.mjs`). `xtask dump-abi --check`
fails if the committed snapshot disagrees with Rust about a signed/unsigned
64-bit argument or result.

Native process layouts and fixed kernel wires follow the same ownership rule.
`crates/shared/src/process_layout.rs` owns the wasm32/wasm64 native
`iovec`/`msghdr`/`cmsghdr`, `pollfd`, and `fd_set` values; the generator writes
TypeScript plus `bits/kandelo_process_layouts.h`, and the dual-width C layout
test checks the installed musl sysroots. The fixed `KernelIovecWire`,
`KernelMsghdrWire`, and `KernelCmsghdrWire` structures remain snapshotted
`repr(C)` ABI records. The same generated/snapshotted contract carries the
one-record flattened kernel-iovec count and socket-message constants consumed
by the host, including `MSG_TRUNC`; Rust refuses a different flattened count
until its parser is changed in lockstep. Generating identical native constants
is bookkeeping and does not itself require a bump; changing an existing fixed
wire or observable accepted layout is evaluated under the normal
incompatible-change rules.

## Required changes for the next program ABI

Nothing is scheduled now.

To schedule a verified change for a specific program ABI, record its
current epoch, required behavior, and acceptance tests here. Add a check to
`check_scheduled_program_abi_changes` in `scripts/check-abi-version.sh` that
fails above that epoch while the old contract remains. Keep the check when
the transition lands so skipping a version cannot bypass it.

## Developer workflow

On a change:

```bash
# 1. Make your change to kernel / shared / glue as needed.
# 2. Regenerate the snapshot. This rebuilds the kernel wasm first so
#    a stale binary can't defeat the check.
scripts/dev-shell.sh bash scripts/check-abi-version.sh update
# 3. Inspect the diff. If it's empty, the change didn't touch the ABI.
#    If it is only an additive-compatible change, commit the snapshot
#    without bumping ABI_VERSION. If it changes existing ABI surface,
#    bump ABI_VERSION in crates/program-abi/src/lib.rs in the same commit.
# 4. Verify.
scripts/dev-shell.sh bash scripts/check-abi-version.sh
```

In CI:

```bash
scripts/dev-shell.sh bash scripts/check-abi-version.sh
```

Fails if the committed snapshot drifts from the source. If the snapshot
changed versus `origin/main` without a matching `ABI_VERSION` bump, CI
classifies the diff and accepts only the additive cases listed above.

### Imports classify in reverse

`kernel_imports` is the one section where adding an entry is **breaking**
and removing one is **compatible**. That is the direction of the
dependency, not a special case. An export is something the kernel
*offers*: a host may use it or not, so a new one harms nobody and a
deleted one breaks whoever used it. An import is a requirement the kernel
*places on the host*: a host built against the old contract has no
implementation for a newly added one, so instantiation fails outright,
while a host still offering an import the kernel no longer asks for is
unaffected, because WebAssembly resolves imports by name. Changing an
import's signature is breaking, and so is changing whether the imported
memory is shared, its address width or its maximum size.

The memory's starting size is not recorded. It follows the size of the
kernel's static data, so a new compiler or a new kernel table moves it,
and each host reads it from the kernel module when it creates the memory.
A host whose own ceiling is below that size refuses to start the kernel.
Snapshots recorded it until host adapter 113, which is why some earlier
versions exist only because it moved.

So **adding an `env.host_*` import fails the ABI check** unless the
kernel-host version (`HOST_ADAPTER_VERSION`) is bumped in the same change;
since ABI 55 it no longer needs `ABI_VERSION`, because no program sees it. That is deliberate: growing
the host surface is what the Rust-first migration is trying not to do, and
it should cost a conversation rather than depend on a reviewer noticing a
new line. Before this section existed, widening `host_proc_read_bytes` /
`host_proc_write_bytes` from a 32-bit to a 64-bit address produced no
snapshot diff at all. The section's first appearance is a pure addition
and does not itself change the ABI.

## What the check does **not** catch

- **wasm64 import signatures.** `kernel_imports` is recorded from the
  wasm32 kernel, the only one `scripts/check-abi-version.sh` builds.
  Imports declared with a pointer-width type (`usize`, `isize`, or a raw
  pointer) render as `i32` there and would render as `i64` on a wasm64
  kernel, so a drift only a wasm64 kernel would show is invisible.
- **Imports the kernel declares but never calls.** They are not in the
  artifact, so adding a *declaration* is invisible until something calls
  it.
- **Semantic changes with the same signature.** Reinterpreting a
  syscall argument, changing blocking behavior, or changing an errno
  value will not show up in the snapshot. Reviewers must catch these.
- **Things not in the generator's coverage list.** Whatever
  `xtask dump-abi` doesn't inspect isn't tracked. Treat the coverage
  list as itself ABI-critical: adding or removing an entry from
  `tools/xtask/src/dump_abi.rs` is an ABI-relevant change. (The export
  filter lists in `shared::abi::EXPORT_DENY_*` are themselves in the
  snapshot, so at least those are self-tracking.)
- **Host-side assumptions not reflected in Rust-owned ABI metadata.**
  Process memory layout constants should live in `wasm-posix-shared`,
  flow through generated TypeScript, and appear in
  `process_memory_layout`. Host-only constants outside that path are not
  protected by the ABI check.

## ABI bumps and package rebuilds

Host-adapter 18 adds grouped exec reservation metadata. The 40-byte preparation
record contains the exact future main receipt and the SDK virtual minimum and
maximum. `kernel_group_memory_exec_prepare` creates it for an exact current
caller and retained target; `kernel_group_memory_exec_layout` prepares the
future MM with the existing 96-byte fresh-layout record. The receipt action
export validates, cancels the unconstructed task, or finishes image custody
once host scratch/reference cleanup is ready. The host returns final
root/payload pages in that same serialized entry. All records use bounded kernel scratch. The
existing Start action now refuses a successor while older same-PID task
receipts remain, including stopping and quarantined Workers. The image serial
survives task cancellation to prevent stale cleanup of a later reservation.
Program ABI 56 and its digest remain unchanged. These interfaces do not enable
public grouped launch or supply host execution/retirement proof.

The grouped exec preflight selects artifact policy from the kernel's current
image membership and checks the existing grouped declaration and binding
signatures. The SDK validates its output with the same reader. This adds no
Wasm export or wire field. Its parser raises the kernel's imported memory
minimum from 21 to 22 pages (64 KiB per page), so host-adapter 17 records this
incompatible kernel-host import change. The memory ceiling is unchanged.
Program ABI 56 and its contract digest remain unchanged. Preflight does not
authorize replacement allocation or commit.

Host-adapter 16 adds scalar-only grouped thread-control reuse and release.
Exact replica queue inspection copies only none/waiting/returning/busy inside
the disposable kernel realm. It adds no Wasm export, wire field or stop/reuse
authority; the host-adapter and program versions remain unchanged.
`kernel_group_memory_thread_control_reuse(pid, callerTid, newTid) -> i64`
returns a Rust-selected guest virtual address or a negative errno.
`kernel_group_memory_thread_control_release(group, pid, tid, serialLo,
serialHi, generationLo, generationHi) -> i32` retains exact ownership after
ThreadInfo removal and refuses release while Rust task or Worker custody lives.
Mapped controls stay host-reserved for bounded reuse; the host independently
joins exact Worker, reference, channel and queue/native-observer fences before
returning replica scratch. Fork inherits protected reserved bytes without the
parent's reusable-slot authority. Before Start, failed thread launch retains
the full receipt through exact channel/native/queue cleanup and releases the
mapped control row to this same cache; it does not unreserve arbitrary guest
addresses. Start precedes publication and rules out unconstructed rollback
once accepted. Published launch failures instead require the exact observed
Worker's private never-started seal or an actual stop proof. Their control and
scratch retirement joins full receipt, reference and channel cleanup before
publishing creator failure. Constructor uncertainty fails the instance and
retains storage, rather than returning an errno that would permit stack reuse.
These host-internal custody paths add no export or wire change. Grouped exit
publication also joins exact image stop/fences before host onExit; opaque image
crash recording verifies the current source and Rust generation. Bounded word
inspection and scalar blocked-wait observations remain in the disposable
kernel realm. The program ABI and digest stay at 56.

Host-adapter 13 adds optional `kernel_group_memory_fork(group, pid, tid,
serialLo, serialHi, generationLo, generationHi, observedPages) -> i32`.
The host must first acknowledge an image-wide execution barrier and read the
logical root extent. Rust validates the exact running receipt, refuses pending
mapping plans and unsupported shared/device inheritance, observes actual
virtual growth, and only then allocates the child and copies its MM metadata.
It returns the kernel-assigned child PID or the original negative errno; the
child's group admission remains prepared until normal publication. The
ordinary `kernel_fork_process` export refuses grouped images, so it cannot
silently omit growth synchronization. All eight parameters are scalar `i32`
words, with unsigned low/high receipt fields. This does not implement the
unfinished host fork dispatcher or Worker launch. Program ABI 56 and its
contract digest are unchanged.

Host-adapter 12 adds private-file population to the internal grouped mapping
transaction. Mapping record version 3 keeps the 64-byte request and expands
the description to 112 bytes: `populationAddress` and `populationLength` at
offsets 96 and 104 name only fresh unpublished pages. The new
`kernel_group_memory_change_read` takes PID/TID, token low/high words,
relative offset low/high words, a scratch output pointer and capacity. Its
nonnegative result is a byte count; a negative result is the original errno.
Rust requires sequential reads through its retained exact source, and refuses
commit until the whole interval or EOF has been observed. Remap growth reads
from the retained file at the inherited byte offset. Cancellation releases
that source without restoring old metadata over a replacement image.
This kernel-host change leaves program ABI 56, the fork wire and the program
digest unchanged. It does not claim file-truncation/SIGBUS or shared-object
acceptance. The standalone resolver must be rebuilt with the new host records.

Host-adapter 11 adds an explicit `ProcessMemoryAccess` argument to
`host_proc_validate_range(pid, address, length, access)`: guest read is 1,
guest write is 2, and any other direction is `EINVAL`. The host checks the
entire current virtual range and page rights without a payload copy. Rust
uses write preflight before destructive scalar/vector reads and entropy,
including resumed operations, and read preflight for scalar write sources.
All grouped scalar I/O uses the existing guest-address transport, regardless
of size. This kernel-host change leaves program ABI 56 and its digest intact;
it does not establish complete grouped I/O or execution acceptance.
The same access import serves generic grouped output plans, frozen retries,
recvmsg nested output preparation and DRI/GL probes. Moving receive/publication
ownership into runtime-core adds no new program record, host import or export.

Host-adapter 10 introduced the internal grouped mapping preparation transport:
`kernel_group_memory_change_prepare`, `validate`, `commit` and `cancel`.
The first two use fixed scratch records, and the latter two consume exact
unsigned 64-bit tokens through separate low/high words and status returns.
The kernel-host memory-group contract records their sizes, fields and effect
kinds. Mapping record version 2 includes the observed paused virtual extent;
the request is 64 bytes. `kernel_group_memory_layout_install` takes a fixed
96-byte receipt/layout record, atomically installs fresh image/heap/control
metadata or validates inherited state, and registers the main channel.
`kernel_group_memory_break` returns a memory32 committed break or negative
errno as i64 without a metadata allocation. These are kernel-host records;
the existing program fork wire is unchanged, with grouped state inherited
from the live Rust parent. Program ABI 56 and its digest stay unchanged. This interface does not
advertise complete grouped mapping, execution or retirement support.

Every program exports the function `__abi_version`, which returns the ABI
version it was built for. The kernel refuses a program whose version is not
its own.

### Which changes force a program rebuild

The numeric program ABI and fork artifact declarations live in
`crates/program-abi`. `crates/shared` re-exports them, while the fork
instrumenter depends on the smaller crate directly. Moving declarations does
not change their values, the snapshot, or the program digest; changing
kernel-host-only metadata in shared no longer invalidates instrumenter inputs.

A built program carries two facts the host checks before running it: the
ABI version that its export `__abi_version` returns, which
must equal the kernel's, and the `kandelo.abi.contract` digest, which must
equal the digest stamped on the running kernel. The local build engine
also keys every program and library on that digest, so the digest decides
when cached package builds are reused.

The SDK driver (`crates/kandelo-cc`) stamps the digest on every executable and
every shared library it links, after its other post-link edits, on the build
machine and inside Kandelo alike. It reads the digest from `libc/glue/kandelo-abi-contract.txt`,
which `xtask dump-abi` generates from the snapshot and
`scripts/check-abi-version.sh` checks. The file sits beside the glue every
executable links, and the SDK inside Kandelo ships that directory. A link whose
output already carries another digest fails. Package admission, `scripts/build-programs.sh` and the
conformance runners stamp the same digest again, which leaves a
driver-stamped program unchanged.

The digest covers `ABI_VERSION` and the snapshot sections listed under
`abi_surfaces.program`: what a running program was compiled and linked
against. That is syscall numbers (including host-intercepted ones) and
argument marshalling, the channel header, buffers, status codes, request
flags, scalar contract and signal area, process memory layout and native
layouts, marshalled `repr(C)` structs, VFS, ioctl, wait, spawn, pathconf
and device constants, platform limits, the ABI custom sections and
process-expected globals, the `env` imports programs link against, and
the fork-instrumentation artifact contract (`kandelo_fork_*` exports,
save-buffer and frame formats).

The `gl_inline_client_draw` program section also binds the owned client-array
draw record emitted by libGLESv2: opcode, header and attribute layouts,
component types, size limits and original vertex-index interpretation.
Programs emit these bytes even though the host decodes them, so this is a
program contract. Adding the section changes the program digest and rebuilds
programs, libraries and images through the normal build graph. The unpublished
combined graphics effort keeps its reserved program 56 / host 3 / GL table 17 /
fork 21 numbers across increments at the user's request; that does not permit
artifacts with an older contract digest to run against a newer candidate.

The optional `gl_program_uniform_guest_signature` program section adds journal
action9 without changing action8's request, reply, reserved words or authority.
The new action preserves the48-byte reply and reports both native setter and
guest reflection types, so external2D and ordinary2D samplers are distinguishable.
Its Program classification changes the contract digest and requires coherent
SDK, kernel, program and image rebuilds even though the reserved56/3/17/21
version family is unchanged. Existing action8 bytes do not gain a new meaning.

The sections under `abi_surfaces.kernel_host` are not in it: kernel
exports, kernel imports (`env.host_*`), host-adapter metadata, the
export filter policy, and the wire formats only the kernel and host
exchange (wakeup events, wait completions, the process-table snapshot,
process-metadata kinds, the PCM transport). Generated TypeScript constants
are host code and are not in the snapshot's program surface either. The
kernel and host are built from the same tree and check each other through
the host-adapter manifest and Wasm instantiation, so no program needs to
know about them.

So:

- **Forces a program rebuild:** any `ABI_VERSION` bump, and any change to a
  program-surface section, including a compatible addition such as a new
  syscall number (the digest is compared for equality).
- **Does not:** adding or changing a kernel export, a kernel host import,
  host-adapter metadata, the export filter, or a kernel-host wire format.
  An incompatible one bumps the kernel-host version (`HOST_ADAPTER_VERSION`)
  instead of `ABI_VERSION`; the kernel and host are rebuilt together and
  every program stays valid.

A section that a program can observe at all is on the program surface,
even if parts of it are kernel-host only (for example `wait_contract`
and `marshalled_structs`): binding too much costs a rebuild, binding too
little lets a stale program run. `bash scripts/check-abi-version.sh`
reports whether a change moved the program digest, and
`cargo run -p xtask -- abi-program-digest [snapshot.json]` prints it.

VFS images are not stamped with the digest themselves; the programs inside
them are. Loading an image checks each program's ABI number, and the host
checks each program's digest when it is exec'd. A stale program in an image
therefore fails loudly at exec with a digest mismatch, naming the program,
which is the moment it matters; checking the digest at image load as well
would only move the same failure earlier, so images keep checking the
number alone.

`ABI_VERSION` is one of the inputs to every package's cache key. When the
ABI is bumped, every package's cache key changes, so the next resolve
misses the local cache and rebuilds the package from source under the new
key. There is no remote binary release to cut or index to publish: the
local content-addressed cache and the source-build path handle the
transition automatically. Artifacts built under the old ABI remain in the
cache under their old keys and stay valid for old kernel revisions.

### Additive changes within an ABI epoch

Pure additions do not bump `ABI_VERSION`. Existing binaries still carry
the same ABI number, and the host-side `verifyProgramAbi` check remains
strict equality (`actual !== expected`). This is intentional: we keep a
single breaking-compatibility epoch rather than accepting arbitrary
older binaries against newer kernels.

The package cache key is keyed by the program digest, so additive
kernel-host growth (a new kernel export) does not force every package to
rebuild; an addition on the program surface (a new syscall number) does.
Packages built after an additive change may depend on the new syscall or
export; those packages should be resolved with the matching current
kernel, even though the ABI epoch did not change.

An additive export is compatible only while existing required capabilities and
existing semantics remain unchanged. ABI 43's scratch work is deliberately not
such an addition: it expands the required host-adapter export set, removes the
older large-spawn reservation/fallback contract, and changes the synchronization
semantics of reusable storage. By contrast, identical generated spawn/native
layout constants and an internal TypeScript pointer-plus-capacity value would
not by themselves require an ABI version bump.

### Graphics reset scope within the unpublished ABI 56 family

`QOP_CONTEXT_RESET_SCOPE` adds unused GL17 query tag `0x37`. Existing query
inputs, replies and opcodes remain unchanged. It has no input and a checked
12-byte reply `[status=0, scope, QUERY_REPLY_MAGIC]`: scope zero is healthy,
one is a logical context reset, and two is physical renderer loss. It may
read the caller's retained object session before MakeCurrent or after reset;
it requires its own live context and grants no other state-query authority.
It does not replay state, consume native error flags or wait on buffer fences.

LibEGL asks only after a loss reply. A known physical loss invalidates its
share group; D-49/D-50 logical resets invalidate only the guilty context.
An unavailable scope is diagnosed and retained locally, never inferred to
have destroyed healthy peers. Versions remain program56 / host3 / GL17 /
fork21. The additive snapshot section changes the program contract digest,
so the next coherent build must rebuild programs and images normally; an
older frozen preview does not contain this fix merely because versions match.

### Host adapter 56

The host reports a transport-observed reset with
`kernel_report_tcp_peer_reset(recv, send, token, receive_drained)`. The report
closes the send direction immediately while the bridge drains bytes already
delivered by the transport. An empty receive pipe returns end of file after
the final report and any pending socket error. The reset remains associated
with the token and leaves established connections in the accept queue. Host
cancellation still retires pending synthetic connections through
`kernel_reset_tcp_connection`.

### Host adapter 57

Host adapter 57 adds the kernel import `host_lstat_components(dir,
names_ptr, names_len, stats_ptr, stats_len, outcome_ptr) -> i32`. It does
`host_fstatat(..., AT_SYMLINK_NOFOLLOW)` of each `/`-joined plain name in
the directory the name before it named, stopping after a name that is not a
directory, so it follows no symlink. It writes as many stat records as fit
in `stats_len` bytes and a 16-byte outcome: a new handle for the directory
holding the last name looked up (or -1 when that is `dir`), the errno that
stopped it (or 0), and 4 reserved bytes. It returns the number of records
written or `-errno`; `-ENOSYS` makes the kernel look names up one call at a
time. The kernel's path walk uses it for the names it is about to look up
on a host mount (`crates/runtime-core/src/hostdir.rs`). Rebuild the kernel
and host together. Programs keep ABI 56.

### Host adapter 60

The kernel records every syscall a process makes, on the channel path and on
the in-thread kernel's direct path (`crates/runtime-core/src/syscall_trace.rs`):
raw in each process's history, decoded when the history is read, and decoded
at the call while a trace subscriber is active. The host passes each channel
call's arguments, as the program wrote them, to the required export
`kernel_trace_syscall(pid, tid, nr, a0_lo, a0_hi, …, a5_lo, a5_hi)`; each
`i64` travels as its low and high 32 bits. The required exports
`kernel_syscall_trace_set(enabled)` and
`kernel_syscall_trace_drain(out, len) -> count` run the live trace, in the
`syscall_trace_wire` record format, and `kernel_syscall_history(pid, out,
len) -> len` and `kernel_syscall_history_forget(pid)` hold each process's
last 30 calls until the host retires its registration. Rebuild the kernel
and host together. Programs keep ABI 56.

### Host adapter 61

The kernel carries the wasm32 syscall submit module (`crates/syscall-submit`)
and exports its location through the required exports
`kernel_syscall_submit_module32_ptr` and `kernel_syscall_submit_module32_len`.
The host compiles it once, instantiates it on each program's memory and links
one of its exports to the program's `kandelo.syscall-submit.v1` import:
channel or in-thread kernel, with or without bounded waits. Extension imports
sit outside the program ABI digest, so programs keep ABI 56, and programs
built before the extension keep their own channel transport. Rebuild the
kernel and host together.

### Host adapter 62

The host no longer chooses the signal for a process that ended without the
kernel seeing it exit. It reports what it observed to the required export
`kernel_mark_process_failed(pid, cause, trap) -> i32`, where `cause` is a
`shared::abi::HostProcessFailure` (a refused Worker start, a Worker that failed
before its program ran or was lost, a classified engine trap, vfork
containment, a post-commit exec failure, a protocol failure or machine
teardown) and `trap` is zero or a `WasmIndirectCallTrap`. The kernel decides
the signal (`runtime_core::host_process_failure::signal`: `SIGKILL` for a
refused start and teardown) and records the reason in the kernel log. The
export `kernel_mark_process_signaled(pid, signum, trap)` is removed. The
generated `HOST_PROCESS_FAILURES` binding carries each cause's wire value and
signal, which the host reads only to report the status the kernel records.
Rebuild the kernel and host together. Programs keep ABI 56.

### Host adapter 63

The grouped completion commands `capture`, `captureDispatch` and
`captureExecute` answer `acknowledged`, with no token and no call, for a
request that outlived its image: its process exited or exec retired the image,
no call is open, and the image's storage has stopped. `terminal` already
answered such a request this way; both now share one rule
(`ProcessTable::group_request_outlived_image`). Before, capture refused it with
`ESRCH` and the host stopped the kernel. A Worker parks on a request it has
just published, and a parked Worker counts as quiescent, so a group stop can
finish before the host dispatches that request. The host leaves the channel to
the image's retirement. A refusal for any other request is unchanged. Rebuild
the kernel and host together. Programs keep ABI 56.

### Host adapter 64

The host offers `kandelo.syscall-submit.v2` beside version 1, with the
same submit-module export. A version 2 program ends each caught handler
with a `rt_sigreturn` whose first argument says how it ended; the kernel
then restores the pre-handler mask and decides `SA_RESTART`
([program extensions](program-extensions.md#syscall-submit-version-2)).
The kernel records each delivery's mask and restart eligibility, and the
host reports a delivery whose interrupted operation suppresses the restart
through the required export `kernel_signal_suppress_restart(pid, tid)`.
A zero first argument keeps version 1's `rt_sigreturn`. Programs keep ABI
56; libc and Go programs built with this SDK import version 2 and need this
host. Rebuild the kernel and host together.

### Host adapter 66

The kernel also carries the memory64 syscall submit module, through the
required exports `kernel_syscall_submit_module64_ptr` and
`kernel_syscall_submit_module64_len`. The host instantiates it on each
memory64 program's memory, as it does the memory32 module for memory32
programs, in place of its JavaScript submit path. libc's memory64 glue now
imports `kandelo.syscall-submit.v2` like the memory32 glue: the kernel
restores a handler's mask and decides `SA_RESTART` for both widths, and libc
no longer carries its own restart list. Programs keep ABI 56; memory64
programs built with this SDK need this host. Rebuild the kernel and host
together.

### Host adapter 67

The kernel carries the wasm32 fork resume generator (`crates/fork-resume`,
built by `crates/kernel/build/private_module.rs`) and exports its location
through the required exports `kernel_fork_resume_module32_ptr` and
`kernel_fork_resume_module32_len`. The host compiles it once and gives it to
one generator Worker per kernel, which every process Worker reaches through
a channel (`host/src/program/fork-resume-service.ts`). After a fork, a Worker running
a program built with `wasm-fork-instrument --resume on-demand`, the default, asks it for
the code that resumes each saved stack
([on-demand resume](fork-instrumentation.md#on-demand-resume)).
The module interface is `WPK_FORK_RESUME_MODULE_*` in
`crates/program-abi/src/lib.rs`; generator interface 4 takes the stack's
programs as a list, so two instances of one program on a stack stay
distinct, and version 5 also generates the call sites of guest-local
continuations (`WPK_FORK_RESUME_MODULE_EXPORT_GENERATE_SITES`). Version 7
unloads programs (`WPK_FORK_RESUME_MODULE_EXPORT_UNLOAD`). The kernel embeds the generator, so a host built for another
interface fails its first on-demand resume at the generator's version check.
The capability bit stays outside `WPK_FORK_CAP_KNOWN_MASK` and the program
digest, so programs keep ABI 56. Rebuild the kernel and host together.

### The `kandelo.fork-resume.v1` extension

An on-demand program declares the
[program extension](program-extensions.md#fork-resume-version-1)
`kandelo.fork-resume.v1` by importing its frame storage from it instead of
`env`. It imports none of the replay frame imports
(`env.__wpk_fork_frame_reserve/commit/next/peek` and the fork-tables resume
peek) and no longer exports the fork-tables resume table. Package
installation and the hosts accept the on-demand capability bit only beside
that declaration, and a host without the extension refuses such a program
before instantiation. Every program-surface section, the program digest and
`HOST_ADAPTER_VERSION` are unchanged, so replay programs, including every
program built before on-demand resume became the default, run as before. Programs built with `--resume on-demand` before the extension
carry the bit without the declaration and are refused; reinstrument them.

### The `kandelo.continuation-resume.v1` extension

A program that suspends guest-local continuations but cannot fork declares
the [program extension](program-extensions.md#continuation-resume-version-1)
`kandelo.continuation-resume.v1` when it resumes them on demand. It carries
no fork surface, so the fork capability bit does not apply to it. A host
without the extension refuses it before instantiation. The generator now
indexes a program without a capabilities section when its map names
continuations; its interface, the program digest, the base snapshot and
`HOST_ADAPTER_VERSION` are unchanged. Programs instrumented earlier carry
their replay code and run as before.

### Host adapter 68

The `kernel_rootfs_mkdir_parents` export is removed. The browser host writes
its per-session TLS root only into an image's existing `/etc/ssl/certs`, so
it no longer creates directories in the kernel-owned root.
`kernel_exchange_commit` returns `-ENXIO` when the exchange is not mounted.
Programs keep ABI 56 and its digest. Rebuild the kernel and host together.

### Host adapter 69

The kernel runs `memory.atomic.notify` on the PCM transport's `state` word each
time it changes that word. The transport's layout and field meanings are
unchanged. Hosts wait on the word instead of polling the transport while no
audio plays, so a kernel without
the notify would leave the device silent. Programs keep ABI 56. Rebuild the
kernel and host together.

### The `kandelo.continuation-resume.v2` extension and host adapter 70

A program that suspends guest-local continuations now declares the
[program extension](program-extensions.md#continuation-resume-version-2)
`kandelo.continuation-resume.v2`, whether or not it can fork. Its resume map
sets a new flag, `WPK_FORK_RESUME_MAP_FLAG_FRAME_CONTINUATIONS`, and names what
resuming one saved function at a time needs. The map's version and every other
entry are unchanged, so programs that only fork are byte for byte what they
were. Programs built for `kandelo.continuation-resume.v1`, or that import
`__kandelo_continuation_sites_v1` from `kandelo.fork-resume.v1`, keep their
flag and the resume code it asks for, and run as before. A host without the
extension refuses a new program before instantiation.

The generator in the kernel reads both flags. Generated code for a new
program also imports a tag that marks the host's own exceptions
(`WPK_FORK_RESUME_GENERATED_HOST_TAG_IMPORT`), so its interface is version 6
and `HOST_ADAPTER_VERSION` advances from 69 to 70. Programs keep ABI 56.
Rebuild the kernel and host together.

### Host adapter 71

The kernel keeps anonymous `MAP_SHARED` regions coherent, as it already did
SysV segments and its own files. After `mmap` of one, the host registers it
through the new export `kernel_shared_mapping_anonymous_track(pid, addr, len,
writable, memory_len)`, and unmaps it and fails the call if that refuses. The
existing `kernel_shared_mapping_*` exports then cover it, and
`kernel_shared_mapping_sync_process` reconciles it at a syscall's entry as
well as its completion. The host no longer holds a copy of its bytes. Programs
keep ABI 56. Rebuild the kernel and host together.

### Host adapter 72

The kernel carries the retirement checks rewriter (`crates/retirement-checks`,
built by `crates/kernel/build/private_module.rs`) and exports its location
through the required exports `kernel_retirement_checks_module32_ptr` and
`kernel_retirement_checks_module32_len`. The host keeps
a **retirement word** in the eight bytes after each thread's channel
(`wasm_posix_shared::retirement`), in the channel's last page, which nothing
used. It stores the channel's address there when it prepares the channel. When
it retires a thread that runs guest code, it stores the reason in the four
bytes after the word and then clears the word. A JavaScriptCore host runs the
programs it loads through the rewriter, whose checks read the word
([Ending Workers on JavaScriptCore](in-thread-kernel.md#ending-workers-on-javascriptcore)).
Programs neither read nor write the word and are not built differently, so
they keep ABI 56 and need no rebuild. Rebuild the kernel and host together.

### Continuations through side modules and host adapter 73

A guest-local continuation can suspend while functions of `dlopen`ed side
modules are on its stack. Two new
[program extensions](program-extensions.md#continuation-resume-version-3)
declare what that needs. `kandelo.continuation-resume.v3` replaces version 2
in programs instrumented now: a request for resume functions names the module
instance they belong to. `kandelo.continuation-library.v1` is what every
wasm32 side module that resumes on demand imports from the program. A side
module's resume map sets a new flag,
`WPK_FORK_RESUME_MAP_FLAG_LIBRARY_CONTINUATIONS`. The map's version is
unchanged, and main programs without continuations are byte for byte what they
were.

Programs and side modules built earlier run as before, in any combination, and
a continuation that suspends in a side module when either was built earlier
ends the process with an error naming the module. A host without the
extensions refuses a new program or side module before instantiation. The
generator in the kernel reads the new flag, so `HOST_ADAPTER_VERSION` advances
from 72 to 73. Programs keep ABI 56. Rebuild the kernel and host together.

### Ending in-thread sleeps at teardown and host adapter 74

A host that ends a process must also end the sleep of each thread that is
asleep in an in-thread call. `kernel_direct_teardown_task(pid, tid)` does that
and returns whether the thread slept
([Exits and the doorbell](in-thread-kernel.md#exits-and-the-doorbell)). It
replaces `kernel_direct_wake_process`, which no host called.
`HOST_ADAPTER_VERSION` advances from 73 to 74. Programs keep ABI 56. Rebuild the
kernel and host together.

### Host adapter 75

`kernel_rootfs_export_image(slot, portable) -> i32` writes the live `/` as a
KIFS v3 volume through the positioned-storage imports and returns zero or a
negative errno. Until host adapter 77, zero meant that the kernel had opened
the volume again and checked every block of it. `slot` names the storage: 0 is
the active one, 1 the target and 2 the compaction one, and the host passes one
that the mounted computer does not use. `portable` is 1 for an image that
starts on another deployment. The kernel then asks
`host_resolve_export_lazy_url` for an address of each file that is not present
and does not wait for programs to stop.

It replaces `kernel_rootfs_export_container_read`,
`kernel_rootfs_export_container_cancel`, `kernel_rootfs_export_portable_read`
and `kernel_rootfs_compact_kifs_v3`. A volume's parts are written out of order,
so it needs storage and cannot be a stream.

`kernel_rootfs_install_image(id0 … id7) -> i32` makes a new computer's disk of
the loaded image, which must be a KIFS v3 volume (`EOPNOTSUPP` otherwise). The
active storage receives a copy with the given identity and the
compaction storage its empty redo journal. Both must be empty. The host mounts
the pair afterwards with `kernel_rootfs_mount_kifs_v3_journaled`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 76

`kernel_rootfs_install_image` keeps its signature and accepts more. The loaded
image may be in the older format, which it converts into empty active storage.
The active storage may also already hold the bytes of the loaded KIFS v3 image,
which it then checks and makes the disk without copying them (`EEXIST` for an
older image, which cannot become a disk in place).

`kernel_rootfs_prepare_directory(path, path_len, mode, uid, gid) -> i32` gives
a directory of `/` an owner and a mode, and makes it and the directories above
it if they are missing. It returns zero or a negative errno: `ENOTDIR` for an
entry of another kind, `EROFS` for a scratch path.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 77

Two exports keep their signatures and promise less, because each block of a
file is checked when it is read.

When `kernel_rootfs_export_image` returns zero, the volume is written and
flushed and both of its superblocks were read back. The kernel checked each
file block when it copied it, and does not read the copy again. A tree that was
not in a KIFS v3 volume before is still compared with the new volume when
`portable` is 0.

When `kernel_rootfs_install_image` returns zero, the tree of a KIFS v3 image is
checked and its file blocks are not. A damaged block gives `EIO` to the program
that reads it. An older image is still compared with the disk made from it.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 78

`kernel_overlay_activation_codec` operation 32 says whether no install of a
saved computer's disk ever finished. Its input is 4 bytes of flags, 4 zero
bytes and one activation record (zeros when there is none). Flag 1 says that
the record is there, 2 that an install's files are, beyond an image in the
first volume, and 4 that a journal in the format before KIFS is. The result is
1 when the host may remove the disk and install it again, and 0 otherwise.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 79

The kernel decides how a program ends. The host reports what it saw through
`kernel_program_report` and performs the effects it answers with. Both are
lists of 32-byte records, whose kinds and fields are in
`shared::program_control` and, for JavaScript, in the generated
`PROGRAM_CONTROL`. When the answer fills the host's buffer, an empty report
returns the rest.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 80

The kernel reads and checks what `execve` and `execveat` ask for:

- `kernel_exec_request_begin(pid, caller_tid, dirfd, path, argv, envp, flags)`
  takes addresses in the caller's memory and returns a token, or the errno the
  caller gets.
- `kernel_exec_request_read(pid, token, kind, index, out, out_len)` copies one
  entry of the checked request. The kinds are those of
  `kernel_process_metadata_read` and two more: the pathname as given, and the
  program's full name. Those two come in pieces of up to 64 KiB.
- `kernel_exec_request_end(pid, token)` releases it.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 81

The kernel finds the program an exec request asks for, reads it, follows a
script to its interpreter and judges the result. The host waits when bytes are
still arriving, compiles, and commits.

- `kernel_exec_request_resolve(pid, token, expected_abi)` returns the retained
  target, `-EAGAIN` while bytes are arriving, or the errno the caller gets.
- `kernel_exec_request_first(pid, path, path_len)` makes the request for the
  first program of a process the host created, with the arguments that process
  has. `kernel_exec_request_of_spawn(parent_pid, child_pid)` returns the one
  that `kernel_spawn_process` now makes for its child.
- `kernel_exec_request_resolve_image(pid, token, path, path_len)` retains and
  reads a possible memory-group build of the program.
- `kernel_exec_request_end(pid, token)` also gives up the request's files. A
  committed or cancelled target ends its request itself.
- A commit gives the program the request's `argv` and environment, so the host
  does not set them again.
- `kernel_exec_request_read` has a kind for the reason of a refusal instead of
  the pathname.
- `kernel_exec_target_read(pid, target, offset, out, out_len)` takes one 64-bit
  offset and copies bytes the kernel already holds.

`kernel_exec_target_prepare`, `kernel_spawn_exec_target_prepare`,
`kernel_exec_target_admit` and `kernel_process_metadata_read` are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 82

`kernel_exec_request_resolve` also judges the fork-instrumentation contract, so
the host does not check a program itself before it launches it.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 83

The kernel hands out the memory of each thread. The host passes a program's
thread limit and TLS size to `kernel_configure_thread_slots`, gets a slot
with each new thread and returns it with `kernel_give_back_thread_slot`.
`kernel_reserve_host_region` is gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 84

The kernel reads and checks what `clone` asks for. `kernel_thread_create`
takes the request out of the caller's channel, makes the thread with its slot
and tells the host how to start it. `kernel_thread_launch_failed` undoes a
thread that could not be started. `kernel_take_vfork_slot` hands out the slot
of a `vfork` child. `kernel_clone` and `kernel_take_thread_slot` are gone, and
`SYS_CLONE` through `kernel_handle_channel` fails with `ENOSYS`, as `fork`
does.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 85

The kernel decides where everything goes in a process's memory. The host asks
with `kernel_exec_target_layout`, or with `kernel_host_program_layout` for a
program it holds as bytes, and makes a memory of the size it is told. A commit
installs the layout, and a `fork` child inherits it. These are gone, because
the kernel no longer needs to be told: `kernel_configure_thread_slots`,
`kernel_psync_admit_image`, `kernel_set_brk_base`, `kernel_set_brk_limit`,
`kernel_set_mmap_base` and `kernel_set_process_pointer_width`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 86

The kernel decides when a program gets memory. `kernel_program_report` takes
new facts about memories (`MEMORY_LIMITS` to `MEMORY_COLLECTED`) and answers
with `MAKE_MEMORY` or `REFUSE_MEMORY`. A host has to report its limits before
it starts the first program, and to ask before it makes a memory.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 87

The kernel grows a process's memory before it hands out addresses there, clears
what was used before, and moves the bytes of an `mremap`. Three imports do
that: `host_proc_grow_memory` returns the size from before, and
`host_proc_clear_memory` and `host_proc_copy_memory` return 0 or a negated
errno. A host does nothing more after `mmap`, `brk` or `mremap`. Programs in a
memory group are not affected.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 88

The kernel finishes three more calls itself:

- `mmap` of a file reads the file into a private mapping. The host only fills
  a `MAP_SHARED` mapping of a file whose bytes it has.
- `shmat` is an ordinary system call whose result is an address. These exports,
  with which a host attached a segment in steps, are gone:
  `kernel_ipc_shmat`, `_for_process` and `_for_task`;
  `kernel_ipc_shm_record_mapping_for_process` and `_for_task`;
  `kernel_ipc_shm_lookup_mapping_for_task`; `kernel_ipc_shmdt_addr`, its
  `_for_process` and `_for_task`; `kernel_ipc_shmdt_for_process` and
  `_for_task`; `kernel_ipc_shm_read_chunk` and `_write_chunk`; and
  `kernel_shared_mapping_sysv_track`, `_sync_segment`, `_publish_mapping` and
  `_drop_mapping`.
- `kernel_thread_create` and `kernel_take_vfork_slot` return a slot whose
  memory exists and is clear. The host used to grow and clear it.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 89

The kernel runs `posix_spawn`. `kernel_launch_spawn(pid, caller_tid, path,
path_len, blob, blob_len, pid_out)` reads the request and returns the wait of
the caller, as a call that parks does, or a negated errno. The kernel then
makes the child, finds its program, commits it, writes the pid and ends the
wait. What only a host can do comes as effects of `kernel_program_report`
(`AWAIT_CONTENT`, `CHILD`, `TRY_IMAGE`, `PREPARE`, `START` and `DROP`), which it
answers with `CONTENT`, `IMAGE_TRIED`, `PREPARED` and `STARTED`. A host makes a
report, which may be empty, after each call that can begin a launch.

The exchange agent starts in the same way: `kernel_exchange_activate` returns 1
when it began a launch, not the pid. These are gone: `kernel_spawn_process`,
`kernel_exec_request_of_spawn`, `kernel_spawn_exec_commit`,
`kernel_publish_spawn_child`, `kernel_exchange_agent_failed`, and
`kernel_spawn_exec_target_prepare_handle`, which nothing used.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 90

The kernel runs `execve`, `execveat` and the first program of a process as it
runs `posix_spawn`. `kernel_launch_exec(pid, caller_tid, dirfd, path, argv, envp,
flags)` returns the wait of the caller, which ends with its program if the exec
succeeds. `kernel_launch_first(pid, path, path_len)` launches a file for a
process that the host made, and returns the exec request. The host makes a
program report after either.

`START` says in `c` whether the program takes the place of another one. `DROP`
says in `a` what became of the process (`ended`, `removed` or `stays`) and in
`b` the errno. After a first program that did not start, the host can read the
reason from the request and removes the process.

`kernel_exec_request_caller(pid, request)` returns the thread that execs. These
are gone, because the kernel does all of it: `kernel_exec_request_begin`,
`_first`, `_resolve` and `_end`; `kernel_exec_target_backend`;
`kernel_exec_commit` and `kernel_initial_exec_commit`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 91

The kernel runs `fork` and `vfork` in the same way.
`kernel_launch_fork(pid, caller_tid, mode, prefix_bytes, scratch_bytes)` returns
the wait of the caller, which ends with the child's pid. The last two arguments
are what a `vfork` child needs in its parent's memory, as the parent measured it.

After `CHILD` comes the new effect `FORK` with the mode in `a`.
`kernel_fork_launch(program, out, len)` writes the details
(`fork_launch_contract`): where the caller saved its stack, the start routine and
argument of the thread that forked, if it was not the main one, and the slot a
`vfork` child works in. The host answers with `PREPARED` once the child's Worker
stands where its parent forked. `START` lets it go on. After a `vfork`, the host
reports the new fact `RETURNED` when the child has execed or ended, or `a` 0 if
nobody can tell whether it still uses the memory. The effect `CONTAIN` then ends
both processes.

These are gone: `kernel_fork_process`, `kernel_fork_launch_errno`,
`kernel_clear_fork_child`, `kernel_take_vfork_slot` and
`kernel_reserve_host_region_at`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 92

The kernel keeps the threads of a stopped process waiting. The host asks
`kernel_hold_if_stopped(pid, tid)` before it serves a request, and before it
gives a thread the answer to one. 0 lets the thread go on. Otherwise the result
is the generation of a wait, which `kernel_drain_wait_completions` ends with the
new flag `FLAG_CONTINUED` (8) when the process goes on. The host then serves the
request, or gives the answer it kept. Until then,
`kernel_drain_wait_completions` keeps back what the process waited for.

While a process is stopped, `kernel_settle_wakeup_events` adds `SETTLED_STOPPED`
to its count, so a host can ask only then. Hosts no longer track which processes
are stopped.

The kernel sends the parent SIGCHLD for a stop and a continue, with the child
and `CLD_STOPPED` or `CLD_CONTINUED` in its `siginfo_t`. `kernel_has_sa_nocldstop`
is gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 93

The kernel reports every process that ends. `kernel_drain_wait_completions`
returns a record with the new flag `FLAG_ENDED` (16). `pid` is the process,
`value` its exit status or 128 and the signal that ended it, and `tid` the
parent it had. The record comes before the completions of others that the exit
decided. Hosts no longer look for ended processes after a signal, nor remember
which they have seen.

Taking the record publishes the exit. A host calls `kernel_publish_process_exit`
only for programs in memory groups. `kernel_get_process_exit_published` and
`kernel_direct_take_exited` are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### The `kandelo.resume-map.v1` extension and host adapter 94

A program or side module that resumes on demand now carries a smaller resume
map, version 7, and says so by importing the
[program extension](program-extensions.md#resume-map-version-1)
`kandelo.resume-map.v1`. The map no longer records where the code that
restores each frame's operands starts, which the generator finds by the rule
the instrumenter follows and checks
([on-demand resume](fork-instrumentation.md#on-demand-resume)); it writes
function indices as gaps and saved locals as runs.

The generator in the kernel reads versions 6 and 7, so programs built earlier
run as before, also beside side modules built later and the reverse. A host
without the extension refuses a new program before instantiation.
`HOST_ADAPTER_VERSION` advances from 93 to 94. Every program-surface section
and the program digest are unchanged, so programs keep ABI 56. Rebuild the
kernel and host together.

### Host adapter 95

A program that needs more memory than the machine has left waits while other
programs are ending, and is refused only when none is. So a host may ask for
memory at any time and never waits for earlier programs itself. It answers
`RELEASE_MEMORY` with the new fact `MEMORY_RELEASED`: until then the kernel
takes the program for one that still has its memory.

`END_WORKER` no longer says whether the Worker's fence came. Hosts used it
only to choose how long to wait after they ended a Worker, and a wait proves
nothing that the kernel could use.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 96

Rust 1.102 lays out the kernel's static data in slightly less space, so the
kernel's imported memory starts at 36 pages instead of 37. Hosts read that
minimum from the kernel module, so none needs a code change.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 97

The kernel tells the host how a request to a device ended. It queues a record
(`device_notice_wire`) that the host takes with `kernel_take_device_notices`
when a wake record names the reserved index `deviceNotice`. The clipboard is
the first user: `kernel_clipboard_offer` now takes a timeout, and
`kernel_clipboard_await_guest_text` asks for the desktop's next selection.
`kernel_clipboard_ack` and `kernel_clipboard_guest_generation`, which the host
polled, are gone. The clipboard exports are required.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 98

The kernel takes keyboard events as the host saw them. `kernel_input_report`
reads `host_input_wire` records: a key's position and value, modifier flags, the
end of a paste, or the loss of the keyboard. `KDSKBMODE` now has its effect. It
used to succeed without one, while hosts wrote `K_MEDIUMRAW` bytes to the
terminal of any program that drew on `/dev/fb0`. A program that reads key codes
from its terminal has to ask for them.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 99

The kernel takes pointer and wheel events as the host saw them, through the
same `kernel_input_report`: where the pointer is on a screen of a given size or
how far it moved, with a snapshot of its buttons. It makes the events of
`/dev/input/event1` and the packets of `/dev/input/mice` from them. A record can
also carry an evdev event of another machine. `kernel_input_event`,
`kernel_inject_mouse_event` and `kernel_set_input_canvas_dims` are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 100

The kernel plays the sound device itself where the host does not:
`kernel_pcm_claim_transport` takes `PCM_TRANSPORT_SILENT` in place of the retired
pull mode, and the device's next period counts in `kernel_wait_next_timeout_ns`. Each
change of the device's state is a device notice of kind `audioState`.
`kernel_pcm_clock_update`, `kernel_drain_audio`, `kernel_audio_sample_rate`,
`kernel_audio_channels` and `kernel_audio_pending` are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 101

The kernel runs the GPU device's worker. Two kinds of device notice carry its
orders and its state (`gpuWorker`, `gpuState`), and the host answers with
`kernel_kgpu_worker_event`. `kernel_kgpu_attach` says at init what the host can
run. `kernel_kgpu_restart`, `kernel_kgpu_state` and `kernel_kgpu_backing` are new.
`kernel_kgpu_drain` and `kernel_kgpu_complete` take the worker's generation first.
The restart delay, both watchdogs, and the vblanks of a device that is down count
in `kernel_wait_next_timeout_ns`. Gone are `kernel_kgpu_reset`,
`kernel_kgpu_watchdog`, `kernel_kgpu_set_renderer`, `kernel_kgpu_executor_ready`,
`kernel_kgpu_set_display`, `kernel_memory_group_serves_gpu`, `kernel_vblank`,
`kernel_vblank_elapsed` and `kernel_kms_take_vblank_wake`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 102

`kernel_kgpu_readback` tells the host where the bytes of a GPU worker's readback go.
The kernel holds a completion back until the readbacks before it have come in, so a
host passes completions on as they come. `kernel_kgpu_complete` with no records
applies those that waited.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 103

The kernel owns the position of every host file. `host_seek` and
`host_append_position` are gone. `host_append(handle, pointer, length)` writes
at the end of the file as the host's own `O_APPEND` does and returns how much
it wrote. `host_openat` gets `O_CREAT` only together with `O_EXCL`, and never
`O_TRUNC`; `O_APPEND` tells the host to expect appends, and `host_pwrite`
still writes where it is told.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 104

The kernel keeps the mode, owner and times guests give host files.
`host_fchown` and `host_fchownat` are gone. `host_fchmod` and `host_fchmodat`
return 0 when the file's native change time is now that of the change and 1
when it is not. `host_utimensat` always gets two explicit times.
`kernel_set_mount_root_attributes(handle, mode, uid, gid)` sets what guests see
on a mounted directory itself.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 105

The kernel refuses `rename` and `link` between two mounts with `EXDEV` before
it asks the host. `kernel_get_cwd`, `kernel_get_fd_path` and
`kernel_get_dirfd_path` are gone: no host resolves a guest path.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 106

`kernel_rootfs_check_image(length_low, length_high, digest_words...)` returns 1
for an image of that length and SHA-256 digest and 0 for a damaged one. A host
with a digest calls it before `kernel_rootfs_load_image`.
`kernel_rootfs_storage_digest(slot, pointer, length)` writes the digest of what
a storage slot holds, such as an exported image. `host_image_read` may return
fewer bytes than asked for; the kernel caches what it reads.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 107

`kernel_rootfs_set_foreign_mount_roots` is called once, before the image is
loaded, and also says what the kernel must not serve itself, so
`kernel_rootfs_set_foreign_prefixes` is gone. It returns `-EINVAL` for a mount
point that is not a canonical absolute path, is given twice, or that a scratch
mount would hide.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 108

The kernel decides how often to fetch a deferred file and how long to wait.
`host_resolve_resource` is one try and returns how many milliseconds of local
work may come first; `kernel_resolve_data` with no bytes says that work is
done. `kernel_resolve_end(request, status, retry_after_ms)` ends the try;
`0xffffffff` means the source asked for no pause. `host_kernel_alarm(ms)` asks
for a `kernel_background_step` at that time, and bit 4 of `host_kernel_wake`
says nothing is left to wait for. `host_resolution_failed(pointer, length,
errno)` replaces `host_resolution_rejected`; errno 0 means the bytes failed
their check. `kernel_resolve_restart` is gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 109

The kernel decides which files are a saved computer's KIFS disk and in what
order they change. `kernel_disk_open(flags, base words...)` opens or makes a
disk and `kernel_disk_compact()` compacts it; both end with
`host_disk_done(operation, how, detail)`. `kernel_disk_maintain()` writes
changes back and compacts a disk that has grown enough. `kernel_disk_stop()`
returns 1 while an operation is under way. The kernel names files through
`host_disk_open`, `_remove` and `_list`, and has the image loaded with
`host_disk_load_image`; the host answers with `kernel_disk_reply(request,
answer)`, after one `kernel_disk_name` for each listed file. `host_disk_len`,
`_read`, `_write`, `_flush`, `_truncate`, `_close` and `_flush_names` act at once
on the handles those answers gave. `shared::disk_contract` has the flags and
outcomes. This replaces `kernel_rootfs_install_image`,
`kernel_rootfs_mount_kifs_v3_journaled`, `kernel_rootfs_kifs_compaction_needed`
and the KIFS handoff exports.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 110

The kernel also opens, converts and compacts the older journal of a saved
computer through `kernel_disk_open` and `kernel_disk_compact`, with four new
flags (`OPEN_FIXED` and `OPEN_UPGRADE*`). The exports that enabled, converted,
checkpointed and compacted a journal or staged a KIFS copy of it are gone, and so
are the fifteen `host_overlay_*` imports. `kernel_rootfs_export_image` and
`kernel_rootfs_storage_digest` take the handle of an open file, not a storage
slot.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 111

The positioned image module checks that a saved computer started from an image
with `sm_saved_computer_check(digest words...)`, and reads its files through the
same `host_disk_*` imports, `sm_disk_name` and `sm_disk_reply`. `sm_image_policy`
replaces `sm_overlay_activation_codec` and keeps only its digest and
image-binding operations. `kernel_overlay_activation_codec` is gone with the
packed records it read.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 112

Images and disks from before KIFS v3 are no longer read. An image in one of
those formats gives `EOPNOTSUPP`, and `kernel_disk_open` of such a computer ends
with `DONE_OLDER_FORMAT` and changes none of its files. The flags for the older
journal are gone, so `OPEN_HAS_BASE` is now 8 and `OPEN_NOSUID` 16.
`kernel_rootfs_load_persistent_image` and the three
`kernel_rootfs_*journal_state*` exports are gone.

In the image module, `sm_saved_computer_check` is gone with its imports, and
`sm_image_policy` keeps only its digest operations.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 113

`kernel_rootfs_mount_kifs_v3`, which mounted a bare volume file, is gone. A
host loads an image or opens a saved computer.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 114

`host_net_close(handle, reset)` gained `reset`: when it is not 0, the host drops
the connection's queued bytes and resets it. For a connection the host accepted,
the new export `kernel_tcp_connection_owner_reset(send, token)` answers 1 when
the machine's end closed it with a reset, and the host resets the outside peer.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 115

Programs in memory groups start and end like all others. The host makes one
report (`kernel_program_report`) for either, and gets the same effects. What
differs is the memory. An ordinary program has its own. A program in a group
has a *place* in the group's memory, which the kernel gives out and takes back:

- `kernel_group_place_reserve(pid, target, group, maximum_pages, threads, out,
  out_len)` takes a place, when the host prepares the program.
- `kernel_group_place_open(pid, out, out_len)` lets a Worker have
  it, just before the host makes that Worker.
- `kernel_group_place_stop(pid, generation)` tells the program to leave it.
- `kernel_group_place_release(pid, generation, surely)` gives it back. `surely` says
  whether the program's threads are known to have ended. If not, the group never
  uses those pages again.

`-EINTR` from any of them means that the group is busy or that an ended program
is about to leave it, and to ask again. `kernel_memory_group_launch_create`
answers so, too, while the group it has to replace is ending.

The fact `WORKER_GONE` has `a = 1` if the engine joined the Worker's thread. That
counts as stopped. The fact `STARTED` and the launch states for joining a group
are gone.

The kernel publishes the exits of these programs itself, as it does for others,
so a parent hears of one before the Workers have stopped.

These exports are gone. The first group is replaced by the above, and the second
had no user: `kernel_publish_process_exit`, `kernel_group_root_control`,
`kernel_group_exec_control`, `kernel_group_memory_exec_prepare`, `_layout` and
`_action`, `kernel_memory_group_prepare_process`, `kernel_memory_group_retire_image`,
`kernel_memory_group_storage_ensure` and `_prepare`,
`kernel_memory_group_task_action`, `kernel_exec_request_caller`; and
`kernel_group_memory_change_prepare` and `_validate`, `kernel_group_memory_fork`,
`kernel_group_memory_thread_control_prepare`, `_release` and `_reuse`,
`kernel_group_owned_mapping_prepare` and `_validate`,
`kernel_memory_group_storage_fork` and `_mapping`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 116

A child that a program in a memory group forks starts like any other. The `FORK`
operation of `kernel_group_operation` only makes the child and copies the pages.
When it completes without an errno, its value is the generation of the caller's
wait, as `kernel_launch_fork` returns it, and the host makes a program report.
The effects are `CHILD`, `FORK` and then `START` or `DROP`. For `FORK` the host
does not copy a memory: the child's place exists, and
`kernel_group_place_open` lets its Worker have it.

The commands and effects with which the operation launched the child
(`FORK_*`), and `kernel_group_memory_layout_install`, are gone. A child that a
thread forks uses the process's main channel, as in an ordinary program.

The word `REPLICA_FORK_REPLAY` in a thread's control record, with which the
kernel held such a child back, has no use any more. It stays in the layout that
programs of ABI 56 were built for.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 117

A thread that a program in a memory group makes starts and ends like any other.
The `CLONE` operation of `kernel_group_operation` makes the thread and its slot.
When it completes with the flag `THREAD_LAUNCH`, its payload is the record that
`kernel_thread_create` writes for other programs, and its storage record says
what the thread's Worker needs of the group's memory. The host then starts the
Worker as it does for any thread.

`kernel_thread_launch_failed(pid, tid)` no longer takes the slot back. The host
gives every slot back with `kernel_give_back_thread_slot(pid, slot, surely)`,
where `surely` is 0 if it ended a Worker there without a sign that it had
stopped. Two answers are new: `-EINTR` asks for the same call again, and
`-EOWNERDEAD` says that the program cannot go on without the thread, so the
host ends it.

The commands, effects and flags with which the operation started a thread's
Worker (`THREAD_*`), `kernel_group_retirement_control`, and the messages that
prepared a Worker before it got its memory are gone. The first message of a
thread's Worker has `grouped`, as that of a program's Worker does.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 118

A Worker that attaches an in-thread kernel first calls
`kernel_direct_reserve_stack(small)`, which traps if the engine's stack has too
little room left for the kernel. `small` is 1 on JavaScriptCore, where the
kernel then asks for 32 KiB, and 0 elsewhere, where it asks for 64 KiB. Each
in-thread system call makes the same check.

### Host adapter 125

The kernel keeps every shared mapping, those of files in host directories
included, inside calls that the host makes anyway:

- `mmap`, `munmap`, `mremap`, `mprotect` and `msync` are finished when
  `kernel_handle_channel` returns. A full journal (`EAGAIN` and
  `kernel_rootfs_take_compaction_request`) is handled as for any other call.
- `kernel_settle_wakeup_events(completing)` takes the process that a call was
  just answered for, once all that the call wrote is in its memory, or 0. The
  flag `SETTLED_NOT_SHARED` in its result says that the call fails with `EIO`.
- `kernel_process_detached(pid)` replaces `kernel_syscall_history_forget`. The
  host calls it while the memory of the process is still there.
- `kernel_shared_mapping_inherit(parent, child)` no longer takes the length of
  the child's memory.
- The grouped completion command `captureDispatch` is gone, and
  `captureExecute` has its number, 14. Hosts used the first when they had work
  of their own to do for shared mappings before a call.

These exports are gone: `kernel_shared_mapping_process_count`,
`_sync_process`, `_release_process`, `_file_track`, `_anonymous_track`,
`_flush`, `_unmap`, `_remap`, `_prepare_write` and `_protect`,
`kernel_fd_supports_mmap_writeback` and
`kernel_report_host_mapping_writeback_error`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 126

The kernel empties a full redo journal inside the write that needs the room, so
no file system call asks the host to wait. `kernel_rootfs_take_compaction_request`
is gone. `kernel_disk_maintain` still begins the compaction that gives back the
space of old blocks.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 127

A program's Worker runs its side of `fork` in its own instance of the kernel:
the `kernel_fork_core_*` exports, whose operations and steps are in
`wasm_posix_shared::fork_core`. So far that is the list of changed table pages
and the copying of tables to a program's other threads. The kernel imports
`host_proc_map` and `host_proc_unmap`, which map memory in the calling program;
the kernel Worker answers them with `-ENOSYS`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 128

The fork itself runs there too: the program's saved frames and their order, the
records of its globals and tables, and the steps of saving, resuming and giving
up (`kernel_fork_core_reserve_frame`, `_commit_frame`, `_read_frames`,
`_next_frame`, `_replay_frame`, `_prefix_bytes`, `_exhausted`, `_records`; more
operations of `_begin`, which takes two more numbers). What a program keeps in
its memory during a fork has the same format as before.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 129

A call that transfers data waits in the kernel, whatever it transfers to and
whichever thread makes it. `kernel_handle_guest_call(scratch, capacity, pid)`
replaces `kernel_handle_guest_io`. It serves the calls that
`wasm_posix_shared::host_abi::GUEST_CALLS` lists, takes their argument words as
the program wrote them, and has no retry token: a call that has to wait is
answered with `PARKED_ERRNO` and later through `kernel_drain_wait_completions`,
and `EAGAIN` is always the program's answer.

`kernel_direct_set_host_interest` returns 1 when the entry that ends changed
something that a call in the kernel waits for. The host then drains the wake
events soon, in an entry of their own. `kernel_get_fd_send_pipe_idx` is gone.

`kernel_exchange_source_answered` tells the kernel that the host has bytes of
an offered file for which a read had to wait, or knows that there are none.

A host must implement `host_publish_wait_completion`, and may decline each
publication with a negated errno.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 130

`GUEST_CALLS` now also lists `accept`, `accept4`, `connect`, `sendfile`,
`copy_file_range`, `splice`, `mq_timedsend`, `mq_timedreceive`, `msgsnd`,
`msgrcv` and `semop`, so these wait in the kernel, too.

Gone, because only the host's own waits needed them:
`kernel_is_fd_nonblock`, `kernel_get_socket_timeout_ms` and
`kernel_mq_drain_notification` with `MQUEUE_NOTIFICATION_BYTES`. A signal of
`mq_notify` reaches a poll that the host holds through the untargeted wake
record.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 131

`GUEST_CALLS` now also lists `poll`, `ppoll`, `select` and `pselect6`, so these
wait in the kernel, too.

Gone, because only the host's own timeouts needed them:
`kernel_set_wait_queue_enabled`, `kernel_wait_deadline_open`,
`kernel_wait_deadline_remaining_ns`, `kernel_wait_deadline_close`,
`kernel_wait_retire_process`, `kernel_next_wait_deadline_ns`,
`kernel_wait_queue_len`, `kernel_wait_queue_stats` and
`kernel_take_pty_readiness_changed`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 132

The kernel keeps the timers of processes. Gone, because only a host's own
timers needed them: the imports `host_set_alarm` and `host_set_posix_timer`,
and the exports `kernel_posix_timer_fire` and
`kernel_take_process_timer_cleanup`. `kernel_wait_next_timeout_ns` counts these
timers, too, and `kernel_drain_wait_completions` sends their signals.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 133

A host passes every call to `kernel_handle_guest_call` as the program made it,
except those that it takes part in itself: programs, threads and the memory of a
group. The kernel reads the arguments from the program, and any call that has to
wait does so in the kernel. It also finishes a mapping of an owned resource
before it answers.

`kernel_handle_channel` takes no retry token. Gone, because no host makes a call
again or copies large arguments: `kernel_blocking_retry_token`,
`kernel_blocking_retry_release`, `kernel_transfer_scratch_begin`,
`kernel_transfer_scratch_pointer`, `kernel_transfer_scratch_capacity`,
`kernel_transfer_scratch_cancel`, `kernel_transfer_io_execute`,
`kernel_transfer_channel_execute`, and the list `GUEST_CALLS`. Also gone, because
the host has no wait of its own to end by a signal: `kernel_pick_signal_target_tid`
and `kernel_thread_has_deliverable`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 134

A long read of random bytes is a call that waits like any other: it is parked
after a mebibyte and goes on when the host collects completions, for which
`kernel_wait_next_timeout_ns` answers 0. Gone: `kernel_entropy_read_step`,
`kernel_entropy_read_cancel` and `ENTROPY_READ_PENDING`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 135

`kernel_serve_call(scratch, capacity, pid, tid, options)` serves one request of a
program in one entry: it binds the task, notes the call in the trace, runs it
with its arguments from the program or from a record, prepares the delivery
record of a caught signal, and settles what the call changed for others. Its
options and answers are in `wasm_posix_shared::abi::serve_call`.

It replaces `kernel_handle_guest_call`, `kernel_handle_channel_record`,
`kernel_handle_channel_record_complete` and `kernel_wait_park_followup`.
`kernel_handle_channel` stays for a call that a host makes itself, as when it
cancels a wait. With `SETTLE`, the program's shared memory is exchanged with
others in the same entry, and a call that this fails for is answered `EIO`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 136

The kernel keeps the CPU time of each thread itself. A thread's clock starts
with its first system call, whether the kernel Worker or the thread's own Worker
runs it, and stands while the thread waits. Gone: the import
`host_task_cpu_time`. New: the import `host_monotonic_ns() -> f64`, which the
kernel uses for its own deadlines and clocks. It costs a host much less than
`host_clock_gettime`, which writes its answer to kernel memory.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 137

The kernel carries a third module for its hosts, the network gateway
(`crates/kandelo-net`), at `kernel_net_gateway_module32_ptr` and `_len`. It
speaks HTTP with a guest program and asks its host to make the web requests. A
browser machine's kernel Worker instantiates it on a private memory; its
interface is `wasm_posix_shared::net_gateway`. Hosts that open real connections
do not need it.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 138

The network gateway also ends the TLS of connections to port 443. It imports
`gn_random` for its keys, and `gn_certificate` hands out the certificate that
the host installs in the machine's trust store.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 139

The kernel sends the host's HTTP requests to servers in the machine:
`kernel_host_request_start(port, description, body)` answers with a number,
`kernel_host_request_write` takes the request, `kernel_host_request_read` hands
out the response, and `kernel_host_request_close` ends it. A device notice of
kind `KIND_HOST_REQUEST` says when to go on. The layouts are in
`wasm_posix_shared::host_request_wire`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 140

The kernel has the machine's network session. The host starts and ends it with
`kernel_session_host`, `_join`, `_attach` and `_leave`, and looks at it with
`kernel_session_snapshot`, which answers in JSON. `kernel_session_publish_names`
says whether programs can look up the members' names. A device notice of kind
`KIND_SESSION` follows when the session begins or ends.

The host only carries frames. The kernel sends one with
`host_link_send(link, kind, ptr, len)`, which answers 0 if the link is full, and
gives up a link with `host_link_close(link, reason, len)`. The host reports
`kernel_link_frame`, `kernel_link_writable` and `kernel_link_closed`.

`host_net_listen` has one more argument: 0 if the port belongs to the session
and must not be opened on the computer. `kernel_host_request_start` starts with
the address of the machine that the server is on, or 0 for this one.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 141

A host answers `host_disk_load_image` by calling
`kernel_disk_check_image(len_lo, len_hi)`, no longer `kernel_rootfs_load_image`.
The kernel checks the image as strictly as before and does not load its tree:
the new computer's disk is made of the image next, and has it.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 142

`kernel_disk_maintain` also asks whether a saved computer's disk has room to
grow. The kernel calls `host_disk_room(request, handle, bytes)`, and the host
answers with `kernel_disk_reply`: 0 when that open file could become `bytes`
longer, or `-ENOSPC`. The file must be as long as before when the answer comes.
`host_disk_storage(left)` says that the answer to "is there enough?" changed;
`shared::disk_contract::STORAGE_*` has its values.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 143

The kernel moves the data of TCP connections between its pipes and the host.
The host calls `kernel_net_changed(number)` when a connection has data, room, an
end or an error that it did not have, or is there. 0 instead of a number says
that a name lookup has an answer. `kernel_net_accept(port, local address, client
address, client port)` takes on a client and returns the connection's number.
Addresses are in network order in one word.

`host_net_recv` and `host_net_send` lost their flags, and `host_net_send` may
take less than it is given, or nothing with `EAGAIN`. Both are called only when
the kernel has room or data.

Gone, because a connection's pipes say whether it is ready:
`host_net_readiness`, `host_net_readiness_generation` and the readiness facts,
`kernel_report_tcp_peer_reset`, `kernel_reset_tcp_connection`,
`kernel_tcp_connection_id`, `kernel_tcp_connection_owner_reset` and
`kernel_pipe_has_readers`. The gateway module lost `gn_readiness` and the
`peek` of `gn_receive`. The snapshot keeps the facts, which the digest of
program ABI 56 covers.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 144

The kernel tells the host which TCP ports programs listen on.
`host_net_port(port, listening, open, pid)` replaces `host_net_listen`: whether
any program listens on the port, whether it is to be open on the computer, and
one program that listens. The kernel calls it once for each change, whatever
caused it: `listen`, `close`, `exec`, `fork`, an exit, or a network session that
began or ended. The host keeps no record of processes or descriptors.

`kernel_fd_is_open` and `kernel_find_listener_fd_by_accept_wake` are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 145

The embedder reaches a server in the machine through `kernel_net_accept`, like a
client that reaches a port of the computer. `kernel_inject_connection`,
`kernel_pick_tcp_listener_target`, `kernel_pipe_read`, `kernel_pipe_close_read`
and `kernel_pipe_is_write_open` are gone. The remaining `kernel_pipe_` exports
feed a program's standard input.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 146

`host_is_thread_worker` is gone. The kernel asked it whether an exit came from a
thread's own Worker, and every host had long answered no.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 150

A page's or embedder's requests to read files are records that the kernel reads
(`machine_request_wire`). `kernel_machine_request` takes one on and gives the
beginning of its answer, and `kernel_machine_answer` the rest. A request that waits for a
file raises a `KIND_MACHINE_REQUEST` notice when it can go on.

`kernel_rootfs_read_file`, `kernel_rootfs_stat_mode`,
`kernel_rootfs_inspect_stat`, `kernel_rootfs_inspect_read_file` and
`kernel_rootfs_inspect_directory` are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 155

The kernel carries the module that makes the calls of WASI Preview 1 programs
(`crates/wasi`), at `kernel_wasi_module32_ptr` and `_len`. A host instantiates
it on the memory of a program that imports `wasi_snapshot_preview1`, with the
imports that `wasm_posix_shared::wasi` names, calls its `kandelo_wasi_start`,
and gives the program its other exports. The JavaScript hosts did this
translation themselves before; a host without one could not run such programs.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 156

A program in a memory group changes its memory like any other: `mmap`, `munmap`,
`mprotect`, `mremap`, `brk` and the `ioctl` that maps an owned resource are
ordinary calls of `kernel_serve_call`, which wait in the kernel while the
program's threads come to stand still. `kernel_group_operation` serves only
`FORK` and `CLONE` now, and `kernel_group_memory_break` is gone.

`host_group_memory_wait(resource, address, expected, ms, token)` is new. If the
word at `address` holds `expected`, the host answers 1, waits until the word is
notified, but at most `ms` milliseconds, and calls
`kernel_group_memory_woken(resource, token)`, never before the import returns.
Otherwise it answers 0. The host then collects finished waits as after its kernel
timer. The kernel cannot learn it in another way: the program's own code writes
the word, and has no access to the kernel's memory. A host without memory groups
answers `-EOPNOTSUPP`.

The value of a finished wait can be an address from 2 GiB on, which is a negative
number that is no errno (below -4095).

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 157

`fork` and `clone` of a program in a memory group wait in the kernel too, and
`kernel_group_operation` is gone, with the record that a host passed along for
each step.

- `kernel_launch_fork` serves every `fork`. In a memory group the child is made
  later. Then the kernel reports a wait completion with `FLAG_LAUNCH`, which ends
  no wait: the host makes a program report, as after `kernel_launch_fork`.
- `kernel_thread_create` answers `CREATE_WAITS` when the caller has to wait, and
  writes the generation of the wait. The wait ends with `FLAG_CONTINUED`, and the
  host makes the request again, or with an error. For a program in a memory group
  the record is longer (`GROUP_LAUNCH_BYTES`): what the thread's Worker needs to
  find its memory follows.

A host that ends a program has nothing to wait for before
`kernel_group_place_release`, which ends what the program had asked for.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 158

`kernel_machine_request` has a new kind, `KIND_RETRY_DOWNLOADS`: the kernel may ask
again for every download that failed. A read of a file asks again by itself, unless
its value 3 is 1. A program does the same by opening the file or starting it.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 159

Requests to write a file, to prepare a directory, to remove a file and to watch
a directory are records too (`machine_request_wire`). `kernel_machine_request`
takes a long record in pieces and returns 0 until it has all of it.
`kernel_machine_request_end` ends a request, which a watch needs.

`kernel_rootfs_write_file`, `kernel_rootfs_unlink_file`,
`kernel_rootfs_prepare_directory`, `kernel_rootfs_rename_file`,
`kernel_watch_fs_changes`, `kernel_drain_fs_changes` and
`kernel_fs_changes_pending` are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 160

The kernel carries the reader of Wasm files (`crates/wasm-artifact`), at
`kernel_wasm_reader_module32_ptr` and `_len`. The JavaScript hosts ask it once
for each program what it imports, with which types, and whether it may run, and
give the answer to every Worker that runs the program. Its interface is
`wasm_posix_shared::wasm_reader`.

`kernel_set_program_contract(first, second, third, fourth)` tells the kernel the
32 bytes of its own `kandelo.abi.contract` stamp, before the first program.
`exec` and `posix_spawn` now fail with `ENOEXEC` for a program that was built
with another contract, or that imports from `env` what no host provides, and the
kernel tells the person as for another ABI version. Before, such a program
replaced the caller and then ended at once.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 161

The reader of Wasm files that the kernel carries answers about shared libraries,
too (`wr_library`): all that the JavaScript dynamic linker asks of a library, and
the record that libc reads of it before it maps it.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 162

An in-thread kernel opens, reads, writes, `fstat`s and closes files in host
directories through its own Worker's `host_openat`, `host_pread`,
`host_pwrite`, `host_fstat` and `host_close`. It does so for file handles in
two ranges that every Worker of the machine knows
(`direct_entry::HOST_FILES_OF_PROGRAMS` to `HOST_FILES_END`): files that a
program's Worker opened, and files that the kernel Worker opened, which only
the kernel Worker closes. An import that answers `ENOSYS` leaves the call to
the kernel Worker, so a host that serves none of this works as before. See
[Host directories](in-thread-kernel.md#host-directories).

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 163

An in-thread kernel also creates and truncates files in host directories
through its own Worker's `host_openat` and `host_ftruncate`, and changes names
and attributes there through `host_mkdirat`, `host_unlinkat`, `host_renameat`,
`host_linkat`, `host_symlinkat`, `host_fchmodat`, `host_fchmod` and
`host_utimensat`. `host_openat` there now gets the flags and mode of a new
file, which a host for adapter 162 ignores. As before, an import that answers
`ENOSYS`, before it did anything, leaves the call to the kernel Worker.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 164

The third argument of `host_net_port` says from where a port of the computer is
to be reached: 0 from nowhere, 1 from the computer itself, 2 from its networks,
too. It said only whether the port is to be open. A server on a machine's
loopback address gets 1.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 165

`kernel_launch_fork`, `kernel_launch_spawn` and `kernel_launch_exec` take the
caller's arguments as the caller passed them. The kernel cuts each address and
length to the caller's pointer width itself, and refuses one that does not fit:
`EFAULT` for an address, `EINVAL` for a length. A wasm32 program may pass a value
from 2 GiB on with its sign extended, so a host that only copies the channel's
words was wrong for those before.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 166

Requests to list processes, read a process's maps and fork count, send a signal,
and for the kernel's memory size and the trace and counts of system calls are
records too (`machine_request_wire`). The process record also has the size of
the program's WebAssembly memory, which the host used to add.

At the end of a kernel entry, `kernel_direct_set_host_interest` also returns 1
after a signal of the computer's owner, so the host settles soon.

`kernel_enum_procs`, `kernel_read_proc_maps`, `kernel_get_fork_count`,
`kernel_get_memory_pages`, `kernel_generate_host_signal`,
`kernel_syscall_trace_set`, `kernel_syscall_trace_drain` and
`kernel_direct_syscall_counts` are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 167

Standard input for a program (`KIND_GIVE_INPUT`), what is typed on a terminal
(`KIND_TYPE`) and its size (`KIND_RESIZE_TERMINAL`) are records too
(`machine_request_wire`). The kernel keeps the write end of a program's input
pipe, and the order of the requests that write to it.

`kernel_machine_request` can now return `-EAGAIN` with a part of a record
outstanding: a pipe is full. After the `KIND_MACHINE_REQUEST` notice the host
calls `kernel_machine_answer`. If that returns 0, the kernel takes the next part
of the record.

`kernel_install_host_stdin_pipe` returns 0 instead of the number of the pipe.

`kernel_pipe_write`, `kernel_pipe_close_write`, `kernel_pipe_is_read_open`,
`kernel_pty_master_write` and `kernel_pty_set_winsize` are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 168

The references that a program holds when it forks (functions, exceptions,
objects) are kept by Rust, in the program's memory. The host adds, defines and
loads them with 19 new functions of the fork core, from
`kernel_fork_core_open_references` and `kernel_fork_core_add_reference` to
`kernel_fork_core_make_reference`. To make them again, in the child and in the
parent, Rust gives the host one step at a time. The host no longer encodes them.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 169

The answers of the reader of Wasm files changed (`wasm_posix_shared::wasm_reader`,
version 4). A program's facts say which rules hold for the libraries that it loads,
and a library's facts say why each kind of program refuses it. The rules are in
`crates/wasm-artifact/src/loading.rs`; the JavaScript dynamic linker had them before.
The facts of a program also have its fork boundaries.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 170

Events at the keyboard and the pointer (`KIND_REPORT_INPUT`), the size of the
display (`KIND_REPORT_DISPLAY`), and text for and from the clipboard
(`KIND_OFFER_TEXT`, `KIND_NEXT_SELECTION`) are records too
(`machine_request_wire`). A request for the clipboard waits for the desktop's
agent, with the same notice as every other request that waits.

A new device notice, `KIND_DISPLAY_SIZE`, tells the host at which size it draws
a CRTC. The notices for an offer (1) and for a selection (2) are gone, and their
numbers are not used again.

`kernel_input_report`, `kernel_kms_report_display`, `kernel_clipboard_stage`,
`kernel_clipboard_offer`, `kernel_clipboard_await_guest_text` and
`kernel_clipboard_guest_read` are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 171

`kernel_exec_linked_libraries` lists the shared libraries that a prepared exec
target was linked against, and theirs: the path and the kernel's file version of
each. The kernel looks where the program's C library will. The host only
compiles the files, where it searched for them itself before.

The program reader (`wr_*`, version 5) no longer reports a program's libraries
and run path.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 172

The kernel asks the host for the memory and load of the machine under Kandelo
when a program reads them: `host_machine_usage(figures)` writes five `f64`:
total and free bytes of memory, and the load averages over 1, 5 and 15 minutes.
It answers `-ENOSYS` if the host cannot say. `kernel_set_machine_usage`, which
the host had to call before each `sysinfo`, is gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 173

The buffer of `klogctl()` (request 600) is an address that the kernel writes
itself. It was staged like a system call's, and a buffer for the whole ring did
not fit there.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 174

The kernel serves `SYS_THREAD_CANCEL` like any other call. A host passes
`serve_call::CANCEL_WAKES` to `kernel_serve_call` for a request that has both
cancellation flags. The kernel ends the wait of such a call when another thread
cancels its thread, and remembers a cancel that comes while no such wait is
there. `kernel_direct_cancel_task` is gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 175

`kernel_worker_left(pid, tid, cause, clone_waits)` says what it means that a
thread's Worker is done with its program: nothing, because the thread or its
process had ended (`EXPECTED`), that the `clone` that made the thread fails
(`DID_NOT_START`), or that the program failed (`FAILED`). `cause` is 0 for a
thread that returned, or the `HostProcessFailure` that stopped it. A host asks
only about the program that a process runs now.

The reason beside a channel's retirement word is gone; a channel's region is
four bytes shorter.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 176

What the machine's owner asks of the exchange are records too
(`machine_request_wire`): to offer files (`KIND_OFFER_FILES`) and take an offer
back, to read, end and release what programs publish, to feed an offered stream,
to say whether somebody takes outputs, and to learn who takes files.
`KIND_WATCH_EXCHANGE` tells what happens, for as long as the owner wants.

A request to feed a stream or to read one waits in the kernel, as one with
standard input does. The kernel starts the exchange's agent itself, when it
settles, and waits on its own timer after a failure. It reports the launch with
`FLAG_LAUNCH` and process 0.

`kernel_exchange_begin`, `_add_entry`, `_commit`, `_cancel`, `_read_output`,
`_release_output`, `_output_end`, `_stream_push`, `_stream_end`,
`_stream_start`, `_stream_read`, `_set_listener`, `_consumer_present`,
`_activate`, `_take_pending` and `_drain_notifications` are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 177

The reader of Wasm files also reads a program's function names and debug map
(`wr_debug`), and makes the packet of `kandelo.stack.v1` and `.v2` from an engine's
text of the stack (`wr_text`, `wr_stack`; `wasm_posix_shared::wasm_reader`,
version 6). An instance for the whole computer does this in the generator Worker.
The packets are as before.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 178

`kernel_start(record_len, record_ptr, capacity)` starts a computer. The host tells it all
that it knows before the first program in one record (`computer_start_wire`):
processors, how much memory the kernel can have, the image and its digest,
whether a saved computer follows, the seed and time of an image build, the
limits of the exchange and of memory groups, whether there is a GPU, who plays
the sound, and the contract that the kernel was built with. The kernel checks
each field and chooses the order. If it refuses, it returns a negative
errno and writes over the record why, in words.

These are gone: `kernel_set_program_contract`,
`kernel_set_image_build_determinism`, `kernel_set_cpu_count`,
`kernel_rootfs_set_io_budget_bytes`, `kernel_rootfs_set_metadata_budget_bytes`,
`kernel_set_rootfs_now`, `kernel_set_tmpfs_enabled`,
`kernel_rootfs_load_image`, `kernel_set_rootfs_enabled`,
`kernel_set_rootfs_nosuid`, `kernel_exchange_init`,
`kernel_exchange_configure`, `kernel_exchange_configure_activation`,
`kernel_memory_group_configure_machine`, `kernel_kgpu_attach` and
`kernel_pcm_claim_transport`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 179

`kernel_program_take_memory(pid, channel, place, parent, out, out_len)` gives a
process the memory of the program it runs next, before anything of that runs.
It answers `RUNS`, with the program's generation and whether it has more rights
than its caller (`AT_SECURE`), or `ENDED` with the exit status of a process that
ended meanwhile (`program_start_contract`). A forked child also gets what its
parent shares. After that call a host need not ask again whether the process
lives: what ends it ends a program that is there.

`kernel_set_main_channel_addr`, `kernel_process_secure_exec` and
`kernel_shared_mapping_inherit` are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 180

The kernel keeps the list of the shared libraries that a process has loaded, and
the changes of its function table (`wasm_posix_shared::libraries`). Workers read and
change it with request 608, `extension_requests::LIBRARIES`, with the first 32 KiB of
their channel's data area as the buffer. Before, the host kept the list as records
in the program's memory. `DLOPEN_HEAD_OFFSET_*`, the word that pointed at them, is
gone, and its place in the control record is free.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 181

A host tells the kernel that a channel holds a request
(`kernel_channel_request(room, length, pid, tid, channel, generation)`), and no
longer reads or answers it. The kernel reads the request through
`host_proc_read_bytes`, serves it, writes the results, a caught signal and the
answer into the channel, and wakes the thread with
`host_publish_wait_completion`. That call must wake everyone who waits for the
channel's status: a host may listen to a thread that it tells to leave.

The answer to `kernel_channel_request` says what is left for the host
(`abi::channel_request`). `WAITS`: the kernel answers later, by itself; the
status stays `Pending` until then. The host does not listen to the channel
meanwhile. A record says that the answer is there.
`CLONE`: the host starts the thread and calls `kernel_channel_answer`.
`kernel_channel_retire(pid, tid, channel, generation, reason)` lets a thread
leave its program.
`kernel_drain_wait_completions` has given the answers of ordinary programs when
it returns. After a record for a thread the host looks for its next request, or
for one that came while the process was stopped. The calls of memory groups it
still answers itself.

Two new flags of the start record, `LOG_CALLS_32` and `LOG_CALLS_64`, turn on a log
of calls, printed with `host_debug_log`.

A host may still serve requests itself with `kernel_serve_call`, as the Wasmtime
host does.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 182

`kernel_start` checks the image and mounts it where it is. Before, it copied the
names of all files into kernel memory. The kernel then reads names
as well as contents through `host_image_read` while the computer runs, so the
host keeps the image until the end, as it did for the contents.
`kernel_rootfs_export_tree` is gone: no host called it.

On a computer that is not saved, `write`, `writev`, `pwrite`, `copy_file_range`,
`mkdir`, `rmdir`, `unlink`, their `at` forms and an `open` that makes a file may
run in the program's Worker.
`statfs` of its `/` answers with the type and size of a KIFS volume, as on a
saved computer.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 183

`KIND_RUN_PROGRAM` in `machine_request_wire` starts a program for the machine's
owner, a file or bytes that the host has. It says all of what the program gets
(`run_program`), and the kernel checks that before it makes the process. A
handle of program bytes is `run_program::FIRST_IMAGE_HANDLE` or higher.

`kernel_pty_master_read` takes the process that the terminal was started with,
and no longer the terminal's number.

These are gone: `kernel_launch_first`, `kernel_create_process_with_stdio`,
`kernel_pty_create`, `kernel_set_cwd`, `kernel_set_process_credentials`,
`kernel_set_max_addr`, `kernel_memory_group_launch_create`,
`kernel_memory_group_launch_join` and `kernel_memory_group_launch_target`.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 184

`kernel_start` also opens the disk of a saved computer, or makes one of the
image. The record has three more flags: `NEW_DISK`, `DISK_ONLY` and
`DISK_MUST_EXIST`. The call returns 1 then. The host answers `host_disk_open`,
`_remove` and `_list` as before until `host_disk_done(operation, how, detail,
reason_ptr, reason_len)`, whose reason is text for a person.
`DONE_IMAGE_REFUSED` (9) means that no disk can be made of the image.

`kernel_disk_open`, `kernel_disk_check_image`, `kernel_rootfs_check_image` and
`host_disk_load_image` are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 185

A record of `kernel_rootfs_set_foreign_mount_roots` has four more bytes after
the handle: 0, or `ST_RDONLY` for a mount that programs cannot change.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 186

`kernel_disk_maintain` is gone. The kernel decides when it writes a saved
computer's changes back and looks after the size of the disk. The time is part
of `kernel_wait_next_timeout_ns`, and `kernel_drain_wait_completions` does the
work. A failed write is reported once with `host_disk_note`, not every 2 seconds.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 187

The addresses from which an image's files are still to be fetched are the
answer to a machine request, `KIND_LIST_DOWNLOADS`.
`kernel_rootfs_lazy_resource_limits` is gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 188

A program's arguments and environment come only with its launch. A host could
also set them while it registered a program's memory, which no host did any
more. `kernel_process_metadata_begin`, `kernel_process_metadata_stage`,
`kernel_process_metadata_commit` and `kernel_process_metadata_cancel` are gone.

`exec`, `posix_spawn` and a first program now fail with `E2BIG` when the strings
fit in `ARG_MAX` with the pointers of the caller but not with those of the new
program.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 189

`kernel_channel_request` serves programs of memory groups, too.
`kernel_group_completion` with its request and reply frames is gone, and so is
`kernel_image_request`. The kernel goes on by itself with an answer that has to
wait: it waits for room in the group's notification queue with
`host_group_memory_wait`, as it does for the group's memory calls, and looks
again when `kernel_group_memory_woken` or its timer says so. A host does not
listen to such a channel while its request waits. A record of
`kernel_drain_wait_completions` says that the thread has its answer.

A host tells the kernel of each channel before its thread runs
(`kernel_channel_attach`), and when it closes the channel
(`kernel_channel_retire` with `CHANNEL_CLOSED`). `kernel_channel_retire` returns
whether the thread was told to leave.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 190

The answer to `KIND_LIST_DIRECTORY` has a last `u32` for each entry: whether the
computer made or changed it since it was made of its image. The request's first
two values can say when that was, for a computer that was made of an image
that a person has.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 191

`kernel_settle(completing)` replaces `kernel_settle_wakeup_events` and
`kernel_drain_wakeup_events`. It settles every wait in the kernel and returns
what is left for the host (`wasm_posix_shared::settled`): `COMPLETIONS`, to
collect wait completions and arm the kernel's timer anew, `NOTICES`, to take
device notices, and `NOT_SHARED`, as before. The host does that and calls it
again, until it returns 0. The records about what became ready are gone, because
nobody waits for that in a host any more.

`kernel_direct_owes_settle` replaces `kernel_direct_set_host_interest`, without
an argument. `kernel_epoll_wake_indices`, `kernel_epoll_watched_fd`,
`kernel_get_fd_accept_wake_idx`, `kernel_get_fd_pipe_idx` and
`kernel_get_socket_recv_pipe`, which no host called, are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 192

`kernel_channel_retire` looks itself at what a thread does, and decides how it
leaves: it answers a request that waits, ends a sleep in an in-thread call, has
an idle channel closed, or clears the word that a computing thread looks at. It
returns `TOLD` if the thread waited, and `LISTEN` if the host should look for one
more request of it (`abi::channel_request`). After `HOST_STOPS`, and once the
machine shuts down, the kernel refuses every request of the program but `exit` and
`exit_group`. A program of a memory group ends with that reason.

The new import `host_close_channel(pid, channel)` turns the status `Idle` of a
channel into `Teardown` in one atomic step, and wakes who waits for it. A host
that ends no running program can do nothing there. `kernel_direct_teardown_task`
is gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 193

The host that runs the kernel gives its own requests numbers from
`machine_request_wire::FIRST_HOST_REQUEST` on. `KIND_RUN_PROGRAM` under a lower
number is `EPERM`: a page asks the host to run a program, and the host sees it
through.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 194

`kernel_channel_retire` also returns `LISTEN` for `IMAGE_REPLACED`, unless the
thread asked to exit. A host therefore keeps serving the channels of a program
that `exec` replaced until its threads are gone, and passes the generation of
that program with each request.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 195

`kernel_serve_call` and `kernel_hold_if_stopped` are gone. A host brings each
request to the kernel with `kernel_channel_request` and must implement
`host_publish_wait_completion`, with which the kernel answers.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 196

`kernel_channel_request` makes the thread that a `clone` asks for. With `CLONE` it
leaves the thread's launch record at the start of the room that the host lent
(`thread_slot_contract::LAUNCH_RECORD_BYTES`, or `GROUP_LAUNCH_BYTES` for a program
of a memory group), and the caller waits. The host starts the thread and calls
`kernel_clone_done(pid, caller, tid, started)`. The kernel then answers the
caller, if it still waits for that thread, and with `started` 0 takes the thread
back. The host still gives the slot back with `kernel_give_back_thread_slot`.

`kernel_thread_create`, `kernel_thread_launch_failed`, `kernel_channel_answer`,
`kernel_channel_attach`, `kernel_validate_task` and
`kernel_memory_group_task_receipt` are gone. The kernel notes the channels of
programs in memory groups itself.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 197

- `kernel_worker_left(pid, tid, cause)` has no argument any more for whether the
  `clone` that made the thread still waits: the kernel knows.
- The effect `REAP` of a program report is gone. The kernel reaps a process that
  the machine's owner started when its last program is gone.
- `kernel_reap_job(pids, bytes)` reaps the processes of a job, all of them or none.
- `kernel_thread_exit`, `kernel_get_process_exit_signal`,
  `kernel_get_process_state`, `kernel_get_parent_pid` and
  `kernel_reap_exited_child` are gone. `kernel_get_process_exit_status` answers -1
  for a process that runs or is stopped, and `-ESRCH` for one that is gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 198

The device notice `KIND_TERMINAL` says that the terminal that a process was
started with has output, or that no program can write there any more. A host reads
with `kernel_pty_master_read` until that answers 0, or `-ENOENT` for a terminal
that is gone. It does not have to look after each call.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 199

`kernel_set_interrupt_timer(pid, timed_out, interrupt, seconds)` starts the timer
that a program asks for with the import `__wasm_posix_vm_interrupt_after`, or stops
it if `seconds` is not over 0. When the time is up, the kernel sets the bytes at the
two addresses to 1. A host kept this timer itself before.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 200

`kernel_memory_groups_stop()` lets no program into a memory group any more and
ends those in one. It takes the place of `kernel_memory_group_stop_next`, which a
host called for each member of each group.

`kernel_memory_group_protocol_version`, `kernel_memory_group_capabilities` and
`kernel_memory_group_storage_resource` are gone. A host checks the adapter version,
and `kernel_group_place_reserve` names the group's memory.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 201

The start record has no `EXCHANGE_BYTES`, and what follows it moved by one field.
The kernel limits the files of the exchange to 256 MiB, or to a quarter of its
own memory if that is less, as both hosts asked before.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 202

The record with which a machine's owner runs a program has no
`MAPPINGS_END_OFFSET`, and what follows it moved by eight bytes. Only
`NodeKernelHost` could set it (`maxAddr`). The kernel lays out a program's
memory and its threads itself.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 203

The kernel knows the link that leads out of the machine: `10.0.2.15/24`, behind a
gateway. A host says in the start record whether there is one (`WAY_OUT` in
`computer_start_wire`) and whether it takes datagrams (`WAY_OUT_TAKES_UDP`).
Without the second, the kernel calls none of `host_udp_bind`, `host_udp_unbind`
and `host_udp_send`.

- `host_network_interface` and `host_udp_source_address` are gone.
- `host_udp_bind(handle, port)` takes no address and cannot refuse one.
- `host_net_local_endpoint` may answer 0 for the address, which stands for the
  machine's own, and 0 for the port, which the kernel then chooses.
- `kernel_inject_datagram` takes 0.0.0.0 for the machine's own address.
- `host_getaddrinfo` is asked only for names that can exist, not for addresses.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 204

The first argument of `host_udp_bind(outside, port)` and
`host_udp_unbind(outside)` is a number that the kernel gives to a bound socket,
and no longer the socket's place in its process. The kernel calls
`host_udp_unbind` when no process has the socket any more, and not when the one
that bound it closes it or ends. A host keeps nothing by process.

`kernel_inject_datagram(outside, from, from_port, data, length)` names the socket
by the same number. `from` is the sender's IPv4 address in network order. It
answers `EBADF` if the socket is gone, and `ECONNREFUSED` if it is connected to
another sender.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 205

The kernel says when what an embedder shows of the display changed, with a
`KIND_DISPLAY_STATUS` device notice. The host then reads the commit count, the
last frame interval, the new `kernel_kms_owner_pid` and the scanout state again.
It keeps no DRM master of its own: `host_kms_set_master`, `host_kms_drop_master`
and `dri_cleanup_status` are gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 206

A machine request, `KIND_SOUND_END`, waits until all sound has been played. A
host that plays the sound calls `kernel_pcm_reconcile` itself after it moved the
consumer's position; nothing watches `wake_seq` of the kernel's control block
for it anymore.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 207

`kernel_program_take_memory` answers `REAPED` for a process that ended and that
its parent has already waited for, so its status is unknown. The host gives the
memory back, as after `ENDED`. Only a number that no process has had is still
`ESRCH`. A process can end this way in the middle of an exec, while the host
waits for the threads of the old program to leave.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 208

The request that starts a program (`KIND_RUN_PROGRAM`) carries its supplementary
groups, between the memory group and the working directory. A host that gives a
program none sends an empty list. The kernel refuses more than 32, and it
refuses 4294967295 as a user or group ID, because the calls that change
credentials take that number as "leave it".

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 209

After `execve` the kernel decides whether the new program still starts. When it
has committed the program it says `REPLACE`: the host reports the old program as
`ENDED` with `REPLACED` and keeps what it prepared. `START` follows when every
Worker of the old program is gone, or `DROP` if the process ended before.
`START` used to come with the commit, and the host waited by itself for the
effect `STOPPED`, which is gone.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 210

The owner of a computer can close a program's terminal (`KIND_CLOSE_TERMINAL` of
`machine_request_wire`). The kernel then tells the leader of the terminal's
session with SIGHUP. The page used to end the shell with
`kernel_mark_process_failed`, so the shell's jobs heard nothing.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 211

A port belongs to its socket, not to a process. The kernel gives a datagram port
that the host carries one number for the whole machine, keeps it while any process
has the socket, and calls `host_udp_unbind` with it after the last one closed it.
A host no longer combines that number with a process or clears up after one.

`kernel_inject_datagram` has no process argument. The kernel finds the sockets.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 212

A program can have the new outcome `NO_MORE_CALLS` (`program_control::outcome`)
where it had `FORCED`. Every Worker that did not prove it was done was then in
no system call when it was told to leave, and made none until it was ended. The
kernel sees that by itself, in the channels that it closed. The host reports
nothing new.

Programs keep ABI 56. Rebuild the kernel and host together.

### The `kandelo.fork-functions.v1` extension and host adapter 213

This section describes the contract at the time of the change. See
[ABI 57](#program-abi-57), which removed this extension.

A program or side module that resumes on demand now exports a function that
returns its functions by index, and says so by importing the program extension
`kandelo.fork-functions.v1`. It replaces the tables
`__wpk_fork_function_catalog` and `__wpk_fork_resume_functions`, which every
thread and forked child filled when it started. The resume map lists no
functions for such a module: `WPK_FORK_RESUME_MAP_FLAG_FUNCTION_INDICES` says
that generated code names them by index.

The generator and the hosts still read the tables, so programs built earlier
run as before, also beside side modules built later and the reverse. A host
without the extension refuses a new program before instantiation.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 214

The record with which a host starts the computer says how many processes and
threads may live at once (`MOST_TASKS` of `computer_start_wire`), 0 if the host
knows of no limit. The kernel refuses more with `EAGAIN`. A host in Firefox says
448, because Firefox runs 512 Workers for all pages of a site and lets one more
wait without an error.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 215

What runs is called a computer in every name, no longer a machine. The kernel's
exports `kernel_machine_request`, `kernel_machine_request_end`,
`kernel_machine_answer` and `kernel_memory_group_configure_machine` are now
`kernel_computer_request`, `kernel_computer_request_end`,
`kernel_computer_answer` and `kernel_memory_group_configure_computer`. The
import `host_machine_usage` is `host_computer_usage`, the notice
`KIND_MACHINE_REQUEST` is `KIND_COMPUTER_REQUEST`, and the records are in
`computer_request_wire`. The numbers and layouts are the same. Entries for older
versions use the names of their time.

`/proc/kandelo/memgroups/machine` keeps its name, because programs read it.

Programs keep ABI 56. Rebuild the kernel and host together.

### Host adapter 216

What changes between the kernel and its host with
[program ABI 57](#program-abi-57):

- **A program's arguments and environment** no longer pass through the host. A
  program gets them with a system call. `kernel_get_argc`, `kernel_argv_read`,
  `kernel_environ_count`, `kernel_environ_get` and `kernel_push_argv` are gone,
  and `kernel_program_take_memory` does not write whether the program runs with
  more rights than its caller.
- **A program's time limit for itself:** a system call too, so
  `kernel_set_interrupt_timer` is gone.
- **The start of a `fork` child:** `kernel_is_fork_child`,
  `kernel_get_fork_exec_argc`, `_argv` and `_path`, `kernel_clear_fork_exec` and
  `kernel_apply_fork_fd_actions` are gone. No child is told to exec at its start.
  `kernel_launch_fork(pid, thread, mode, scratch_bytes)` takes no size of frame
  prefixes.
- **What a thread's Worker saves for a `fork`:** `kernel_fork_core_next_frame`,
  `_replay_frame` and `_prefix_bytes` are gone, and so are `_has_layouts`,
  `_add_layouts`, `_define_object`, `_value_bytes` and `_load_object`.
  `kernel_fork_core_records_of(stack)` says where the records of a saved stack
  are. `_add_module(id, prefix, largest_frame)` takes a 32-bit size, and
  `_begin(operation, at, borrowed)` asks for no memory of its own.
- **A thread's slot** always has the same length, so
  `thread_slot_contract` does not give one. Its variables are in a block beside it.

Rebuild the kernel, the host and all programs.

### Host adapter 217

The generated constants have the numbers of the devices' groups
(`DEVICE_GROUPS`, from `shared::device_groups`). No call and no record changes.

Programs keep ABI 57. Rebuild the kernel and host together.

### Host adapter 218

A computer can start with the devices that have a group open to everyone: the
start record has a flag for it (`DEVICES_OPEN`).

Programs keep ABI 57. Rebuild the kernel and host together.

### Host adapter 219

The kernel's rewriter for WebKit (`crates/retirement-checks`) has version 2 of
its interface. Its checks now and then wait for no time, where WebKit ends a
Worker whose page was reloaded. Programs in memory groups get these waits too,
so the answer "unchanged: in a memory group" is gone, and the base `GROUPED` is
new, for generated code that does not name its group.

Programs keep ABI 57. Rebuild the kernel and host together.

### Host adapter 220

`kernel_program_take_memory` has one answer, `ENDED`, for a process that ended
before it got the memory. `REAPED` is gone, and so is the status in the record:
how a process ended is told in one way, whenever it does.

Programs keep ABI 57. Rebuild the kernel and host together.

### Host adapter 221

A program has one number, the one that the kernel gives its launch. The host
passes it first to
`kernel_program_take_memory(program, pid, channel, place, parent, out, out_len)`,
and reports the end of the program under it. Before, the host chose another
number for a program that ended or that exec replaced. The numbers of memories
stay the host's. The kernel's log names an end of a program that it did not
start.

Programs keep ABI 57. Rebuild the kernel and host together.

### Host adapter 222

A host's record of a key can say that the chord copies, cuts or pastes at that
host (`KEY_CLIPBOARD_CHORD`), as Cmd+C does on a Mac. While an agent holds
`/dev/kandelo/clipboard`, the kernel then gives programs the chord that they
know: Ctrl+Insert, Shift+Delete or Shift+Insert.

Programs keep ABI 57. Rebuild the kernel and host together.

### Host adapter 223

A device notice (`KIND_CLIPBOARD`) says whether an agent holds
`/dev/kandelo/clipboard`, and that the desktop has a copy which no request of
the host asked for. It carries a number, not the text. The host takes that text
with `KIND_NEXT_SELECTION` and value 1 set to 1, which answers at once.

Programs keep ABI 57. Rebuild the kernel and host together.

### Program ABI 57

Forms that no build produces any more are gone, so programs and hosts have one
way to do each of these:

- **Loading libraries:** `kandelo.loader.v3`. Versions 1 and 2 are gone, and so
  are the imports with which the host loaded libraries itself
  (`env.__wasm_dlopen` and its relatives). Every shared library lists its
  functions only in its symbol index (`--kandelo-table-bound-dynsym`).
- **Opening a library:** one request, MAP or MAP_VERSION, does all of it but the
  library's constructors, which libc runs. The ADVANCE request and its flag
  DEFER_CONSTRUCTORS are gone, and so is the word in the program's memory that
  named the owner of a library that was half open (`DLOPEN_OWNER_OFFSET_*`). A
  library that has constructors and no row for them in its symbol index is
  refused.
- **Filling memory:** a module has no start section. Its export
  `__wasm_init_memory` fills its memory, and the host calls it once, when a
  program starts or a library is new in a process. Fork instrumentation puts its
  version under the same name, in place of `wpk_fork_module_bootstrap`. A library
  whose addresses have to be computed exports `__wasm_init_addresses`, which the
  host calls for every instance. A program or library with a start section is
  refused.
- **The kernel's list of libraries** (request 608): a library is added or taken
  away with one request, and never changes. A Worker reads only what is newer
  than what it knows. Names, needed libraries and bindings are not in it: every
  Worker takes them from libc's record.
- **System calls:** `kandelo.syscall-submit.v2`. Version 1 and its way to end a
  signal handler are gone, with the import `kernel.kernel_heap_safepoint`. The
  channel field `SIG_OLD_MASK`, which that import read, is gone too.
- **Stack capture:** `kandelo.stack.v2`, which knows inlined functions.
- **Resuming on demand:** `kandelo.continuation-resume.v3` and version 7 of the
  resume map. `kandelo.resume-map.v1`, which declared that version, is gone.
- **A module's functions for the host:** the exported function
  `__kandelo_fork_function(index)`. The tables `__wpk_fork_function_catalog` and
  `__wpk_fork_resume_functions`, which it replaced in ABI 56 for programs built
  since adapter 209, are gone, and so are `kandelo.fork-functions.v1`, which
  declared it, and the flag `WPK_FORK_RESUME_MAP_FLAG_FUNCTION_INDICES`: no
  resume map lists callable functions.
- **Going on after `fork`:** code that the host generates, with frames in
  `kandelo.fork-resume.v1`. `wasm-fork-instrument --resume replay`, which
  compiled that code into the program, is gone, and so are its imports
  (`env.__wpk_fork_frame_reserve`, `_commit`, `_next` and `_peek`,
  `env.__wpk_fork_resume_peek`, `env.__wpk_fork_boundary` and the peek of
  `kandelo.fork-tables.v1`), its tables (`env.__wpk_fork_resume_table` and
  `env.__wpk_fork_ref_gc_transit`) and its exports (`wpk_fork_abort_begin` and
  `_end`, `wpk_fork_resume_start`, `_thread` and `_sink`). Every module that
  can fork claims `WPK_FORK_CAP_ON_DEMAND_RESUME`. Version 2 of
  `kandelo.wpk_fork.boundaries` lists the sinks alone, and the linked-frame
  descriptor has no flag for `ABORT_UNWINDING` any more. A fork child in
  WebKit goes on from fewer nested calls than with replay
  ([engine stack depth](browser-support.md#engine-stack-depth)).
- **Process-shared locks:** `kandelo.psync.v1`. Requests 400 to 414 are gone.
- **The old GL stack:** its requests (`GLIO_*`, `WPK_BIND_FOREIGN_TEXTURE`,
  `WPK_IMPORT_IMAGE`, `WPK_IMPORT_PLANAR_IMAGE`, `WPK_EXPORT_IMAGE` and
  `WPK_EXPORT_FENCE`) are unknown requests now. Since adapter 50 the kernel had
  refused them all.
- **`/proc/kandelo/memgroups/machine`** is `/proc/kandelo/memgroups/computer`.
- **A child that execs at its start:** eight imports with which libc asked
  whether it had to (`kernel_is_fork_child`, `kernel_apply_fork_fd_actions`,
  `kernel_get_fork_exec_path`, `_argc` and `_argv`, `kernel_clear_fork_exec`,
  `kernel_push_argv` and `kernel_execve`). The answer was always no: a forked
  child goes on from its saved stack, and `posix_spawn` starts its program
  itself. `kernel_exit`, `kernel_clone` and `kernel_fork` stay.
- **How a program starts:** with one system call, 417. The kernel writes the
  arguments, the environment and the auxiliary vector to memory that the
  program gives it, laid out as other Unix systems put them on a new stack. The
  imports `kernel_get_argc`, `kernel_argv_read`, `kernel_environ_count`,
  `kernel_environ_get` and `kernel_get_secure_exec`, with which startup code
  copied string by string, are gone. Only all strings together are limited, to
  4 MiB (`ARG_MAX`). Startup code also refused a string of more than 64 KiB and
  more than 4,096 arguments or variables.
- **The environment of a running program:** its own memory, as on other systems.
  libc told the kernel of every `setenv()`, `putenv()` and `unsetenv()`, with
  system calls 43 to 45, and refused a variable of more than 64 KiB. Those calls
  are gone. `/proc/<pid>/environ` shows what the program started with.
- **A language runtime's time limit:** `__wasm_posix_vm_interrupt_after`, which
  PHP calls, is a function of libc and makes system call 416. It was an import
  that a host had to serve with a timer of its own, so it worked only in
  JavaScript hosts.
- **References and imported globals of a fork:** the constants of their old
  descriptions are gone. Hosts have not read them since adapter 168.
- **A thread's variables:** each pthread has a block of its own for them. Before,
  they shared a page with control data if they fitted there. A thread's slot has
  three pages now: fork scratch, syscall channel, channel spill.
- **How a thread starts:** a host makes a new instance of the program and calls
  one export, `__kandelo_thread_start(function, argument, stack, tls,
  thread_pointer)`. libc sets the stack pointer, the thread-local variables and
  the thread pointer. Before, each host did that through the exports
  `__stack_pointer`, `__wasm_init_tls` and `__wasm_thread_init`, and looked up
  the function in the program's table.
- **A thread's blocks for libraries:** a program that loads libraries exports
  `__kandelo_thread_blocks` and `__kandelo_release_thread_blocks`. The blocks are
  in a list in the thread's memory, and libc unmaps them when the thread
  ends. Before, the host kept them and unmapped them in the thread's exit call.
- **GPU streams:** version 24 only. Programs that were linked with a driver from
  before OpenGL ES 3.0 wrote version 23. The kernel refuses such a stream and
  names the program in its log.
- **System calls that no libc makes:** 25 to 27 and 116 to 118 (directory
  streams), 42 (`isatty`), 55 and 56 (`send`, `recv`), 68 (`usleep`), 70 and 71
  (`tcgetattr`, `tcsetattr`), 73 (`signal`), 76 (`sysconf`), 106 and 107
  (`seteuid`, `setegid`) are gone. Kandelo's libc makes these functions out of
  other calls (`getdents64`, `ioctl`, `sendto` and so on), as musl does
  elsewhere. A program that calls such a number itself gets `ENOSYS`, and the
  kernel's log names it. The numbers are never given to another call.
- **Names:** Kandelo's own symbols have its name now, written out.

  | Before | Now |
  |---|---|
  | functions, globals and imports `__wasm_posix_*`, `__wpk_*` | `__kandelo_*` |
  | exports `wpk_fork_*` | `kandelo_fork_*` |
  | sections `kandelo.wpk_fork.*` | `kandelo.fork.*` |
  | constants `WPK_FORK_*` | `KANDELO_FORK_*` |

  There are no other names for them. The entries for older versions, and those
  above, use the names of their time. The section `wasm-posix-abi`, which nothing
  wrote or read, is no longer listed; a program says its version with its export
  `__abi_version`.
- **The contract digest is required.** A program that names an ABI version, and
  every shared library, must have the running kernel's `kandelo.abi.contract`
  digest. Before, one without a digest ran with a warning, and a library's was
  not compared. The SDK now stamps the libraries it links, too. A program for
  WASI names no version and has no digest.
- **Wasm GC objects and `fork`:** a program that has structs, arrays or `i31`
  values cannot fork any more. `wasm-fork-instrument` and the kernel refuse it
  and say why ([Wasm GC objects](fork-instrumentation.md#wasm-gc-objects)). The
  extension `kandelo.fork-tables.v1`, the sections `kandelo.wpk_fork.gc_codec`
  and `kandelo.wpk_fork.static_root_catalog`, and the imports and exports
  `__wpk_fork_ref_gc_*` and `__wpk_fork_static_root_*` are gone. A saved
  `externref` goes through `__wpk_fork_ref_encode_externref` and `_decode_externref`.
  Such a program without `fork` runs as before.

Every program, library and disk image must be built again. Kandelo refuses
older programs before they run, and says so. This includes programs that were
built while ABI 57 was in development: they have the number 57, but another
digest.
