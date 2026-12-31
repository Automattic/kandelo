# Shared-memory process-group preview contract

This records the supported surface of the opt-in desktop-first iteration.
Chromium and Firefox are supported targets for this preview. WebKit is
experimental: repeated live desktop replacement can time out during Worker
retirement, leaving the computer locked because storage quiescence is unconfirmed.
Native Safari and iOS remain untested. The
[scanner and landing receipt](measurements/2026-11-25-shared-memory-scanner.md)
records validation, measurements and limits for the initial feature. The
[Worker startup and retirement receipt](measurements/2026-11-25-grouped-worker-startup.md)
records the follow-up and its comparison with develop. The earlier
[WebKit qualification](measurements/2026-11-25-shared-memory-webkit-qualification.md)
retains the successful runs preceding the reproduced failure.
The [historical evidence index](measurements/shared-memory-evidence.md) preserves
previous implementations, failed experiments and their narrower claims.

## Purpose and trust

A memory-sharing group lets compatible processes address shared in-memory
objects directly through one shared physical WebAssembly.Memory. Each process
has its own virtual address space. Private state, protection checks and fork
semantics still follow the process address space; shared mappings can alias
one backing without syscall-boundary mirror copies.

The intended first consumer is Sway with compatible graphical clients.

> **Group members must trust one another.** Translation enforces supported
> program semantics; it is not a security boundary against a malicious
> participant with access to the common physical backing. A machine can
> have several groups, and a program in one cannot reach another's memory.
> Every GL program joins the one group that has the GPU, because kgpu
> serves only that group's members
> ([kgpu security model](architecture.md#security-model)).

These groups are independent of POSIX process groups, sessions and signal
targets. A group has an owner and permission bits, which decide who may join
it. Ordinary processes
retain their existing memory backend. PHP-FPM sources, images, configuration
and defaults are outside this feature's integration scope.

## Creating, joining and ending groups

The kernel creates every group. A guest asks for one through the
`kandelo.memgroup.v1` program extension
([reference](program-extensions.md#memory-groups-version-1)); the
`kandelo-memgroup` utility is the command-line form. The host adapter never
selects a group: it constructs the `WebAssembly.Memory` and Workers the
kernel asks for.

```sh
# A group of its own for one program and what it starts.
kandelo-memgroup --new -- sway

# Join the group "desktop", creating it if no live group has that name.
kandelo-memgroup -n desktop --create --memory 512M --gpu -- foot

# Join a group that must already exist.
kandelo-memgroup -n desktop -- freeciv

kandelo-memgroup --list
kandelo-memgroup --kill desktop
```

**Attributes.** The creator chooses them and they are fixed for the group's
life: a memory budget in bytes (`--memory`, with `K`, `M` or `G` for powers
of 1024; the utility asks for 64 MiB when none is given), optional process
and task quotas, an optional name, permission bits, whether the machine's
GPU serves the group (`--gpu`), and whether `fork` shares pages until they are
written (`--copy-on-write`, see [copy-on-write fork](#copy-on-write-fork)). The
kernel rounds the budget up to its 64 KiB granule
and reserves all of it against the machine's total, so a request that does
not fit fails with `ENOMEM` at creation, and a count quota that is exceeded
later refuses the new member with `EAGAIN`. A group reports the size it
reserved.

**Joining.** A running process never moves. A process joins at `exec` or
`posix_spawn`: the utility records the group as the caller's *exec memory
group* and execs the program, as `setexeccon` works for a security context.
The setting applies to one exec and is inherited by `fork` and `posix_spawn`
children until then. Starting a program in a group needs the group's join
right, and the program needs a grouped build (below); without one the exec
fails with `ENOEXEC` and nothing changes.

**Staying and leaving.** A member's `fork`, `exec` and `posix_spawn` keep
the group while the new program has a grouped build. A program that has none
runs as an ordinary process, outside the group, with its own memory. There is
no other way to leave. Set-user-ID and set-group-ID bits are ignored for a
grouped image: every member can read and write its memory, so credentials it
gained would be the whole group's.

**Grouped builds.** A program runs in a group through a build made for it by
the SDK translator, which a package provides with a `shared_memory_from`
output and an image installs at
`/usr/libexec/kandelo/memory-group/<sha256 of the ordinary program>/program.wasm`.
The kernel finds it from the content of the ordinary executable being
started, so the path a user types is the ordinary one.

**Permissions.** A group has an owner user, an owning group and mode bits
like a file's: `x` allows starting a program in it, `w` allows stopping it,
and `r` allows listing its members and reading its counters. The default mode
is `0700`. The creator's descriptor carries every right; an opened one
carries what the mode grants the opener. Any user may create a group; the
machine's total and group count bound them all.

**Lifetime.** A group ends when it has no member, no image and no holder (an
open descriptor, or a process whose exec memory group it is). The kernel then
seals it, frees its name, and once its shared objects and pins are released
drops the backing and returns the reservation. A group created with a name
can be created again under that name as soon as the old one has ended.
`--kill` seals a group and sends `SIGKILL` to every member.

**The GPU group.** The GPU worker addresses one backing, so one live group
at a time has the GPU attribute. The kgpu driver and dumb buffers serve its
members and refuse everything else with `EOPNOTSUPP`: a process in no group,
and a member of any other group. Creating a second GPU group while one is
live fails with `EBUSY`. When the GPU group ends, the kernel detaches the
device from the GPU worker and the host stops it; the next group created with
the attribute gets a new worker, and a context created in between waits for
it. This is a handoff, not a device fault: it is not reported and not counted
against the device's restart limit.

**Inspection.** These files are read-only and come from the kernel's ledger:

| Path | Contents |
| --- | --- |
| `/proc/kandelo/memgroups/machine` | The machine's total and reserved bytes and its group count and limit. |
| `/proc/kandelo/memgroups/<id>/status` | One group's name, owner, mode, state, budget, allocated bytes, and process and task counts and quotas. |
| `/proc/kandelo/memgroups/<id>/procs` | The group's member PIDs, one per line. Needs the read right. |
| `/proc/<pid>/memgroup` | The id of the group that process's image runs in, or `0`. |

A group is listed by id because a name is optional and can be reused; the id
is what a descriptor and these paths agree on.

**The machine budget.** The embedder provisions one total, the way a virtual
machine is given its RAM size, and the kernel charges every group against it:

```ts
memoryGroups: { totalBytes: 1024 * 1024 * 1024, maximumGroups: 8 }
```

When the option is omitted the hosts use the runtime memory profile: 2 GiB
and 8 groups on a desktop browser and on Node.js, 512 MiB and 2 groups on a
constrained browser. The shell image asks for a 1 GiB `display` group, the
most one group can hold; the browser app lowers that to 512 MiB on a
constrained browser before it asks the kernel. On WebKit a shared memory's maximum is reserved when it
is constructed, so the kernel constructs a group's backing at its full budget
there and the total is real address space; elsewhere a backing starts at one
granule and grows. A reservation the engine has not yet collected can make a
new group's construction fail with `ENOMEM` on WebKit even though the kernel
has returned the old group's budget.

**Launches the host starts.** A machine's first process has no guest parent
to run the utility for it, so `spawn` accepts a relay of
the same operations, performed with the root's own credentials:

```ts
// Create a group for this root.
host.spawn('/usr/bin/sway', ['sway'], { memoryGroup: { create: { memoryBytes: 512 << 20, gpu: true } } });
// Join "desktop", creating it if it does not exist.
host.spawn('/usr/bin/foot', ['foot'],
  { memoryGroup: { create: { name: 'desktop', memoryBytes: 512 << 20 }, joinExisting: true } });
// Join a group that must exist.
host.spawn('/usr/bin/foot', ['foot'], { memoryGroup: { name: 'desktop' } });
```

The relay carries no policy. Tests and launches from supplied bytes use it;
the browser app and the shell profiles start grouped programs with the
utility.

## Authority and admission

The Rust kernel owns group identity, membership, budgets and backing leases, physical allocation and page custody, image roots, per-task scratch, shared objects, mapping publication, barriers and retirement. The owner is part of `ProcessTable`; it is not a separate helper module managed by the host. The host retains the corresponding `WebAssembly.Memory`, Worker and native Promise instances.

| Owner | Lifetime and changes |
| --- | --- |
| `ProcessTable` process and thread records | POSIX identity, guest wait state, descriptors, logical mappings and thread entry. Fork and clone add identities, exec replaces the image, and exit and reap advance guest state. |
| `MemoryGroups` group, image and task records | Group budgets and exact execution admissions. Preparation charges them. Publication, cancellation, stop and retirement advance or release those charges. An image may outlive its guest process record. |
| Physical storage | Page tables and private frames belong to an image. Scratch belongs to a replica. Shared object pages remain charged while descriptors or mappings retain them. Each native wait pins its exact storage until that observation settles. |
| Kernel continuations | Mapping and execution operations retain preconditions and pending effects through asynchronous progress. Exit publication holds a parent's event through execution stop. Retirement advances transport, reference and physical release. The completion owner retains terminal mailbox authority through its last publication or cancellation. |
| Host transport and Worker objects | Channel and memory views, import endpoints, native Workers and observation promises serve the exact kernel receipt. Reference disposal closes endpoints and observers. Worker termination and native wait settlement report separate platform facts. |

Page-table scans use a stateless Rust Wasm adjunct instantiated once for each
backing inside the disposable kernel Worker. It imports that existing memory
and performs bounded sequential atomic reads directly, returning the next
nonzero entry and its index. It has no allocation, writes, scratch memory,
platform callbacks or lifecycle state. The main kernel retains the existing
locks and validates every returned entry before publication or reclamation;
this is not a coherent snapshot of concurrently changing tables. TypeScript
retains the instance's callable function with the exact backing resource. Fork uses
the same scanner under the parent pause and growth lock. It checks the full
table, including holes beyond the live extent, before allocating child frames.
[Grouped fork measurement](measurements/2026-11-26-grouped-fork-scan.md)
`xtask dump-abi` generates/checks the embedded scanner, including a read-only
instruction check. Host adapter 40 introduced the scanner. The kernel manifest
requires an exact adapter version. The program ABI remains 56.

Mapping setup and reclamation read the backing size once for each root-locked
page-table scan. Physical WebAssembly memory can only grow. When checking a
live peer, Rust reads the size again if it sees a frame beyond the last known
extent. A frame outside the current backing still fails validation.
The [mapping scan measurements](measurements/2026-11-26-group-mapping-extent.md)
count these queries during a real terminal launch.

For a host byte transfer, the Rust access helper checks each virtual page
while finding contiguous physical spans. The host finishes collecting those
spans before it reads or writes any bytes. A range-only permission check asks
Rust to validate the range directly. Both operations check the live image
binding. [Grouped transfer measurements](measurements/2026-11-26-grouped-transfer-scan.md)

Image-mutating mappings, `fork` and the slots of new threads enter a kernel-owned operation queue. Rust issues exact task-bound tokens and permits only the earliest live operation on an image to begin its pause. Cancelling an operation from the middle cannot let its successor bypass an earlier operation. Outstanding operations prevent image reclamation; an owning task's scratch cannot retire while its operation remains live. A call that has to wait does so in the kernel, like any other call: for an earlier operation, for a time, or for a word in the group's memory (`host_group_memory_wait`; `crates/runtime-core/src/group_operation/calls.rs`). No signal ends such a wait, because the call is halfway through.

Rust combines adjacent frames when clearing a pool selection. Fork copies a
run only when both the parent and child physical pages are consecutive. (In a
group with the [copy-on-write](#copy-on-write-fork) attribute it copies few.)
Private aliases refer to the same child copy, and shared mappings still
refer to the original shared frames. Place reservation and fork use the
same bounded writes for an unpublished page table and publish its extent
after the table is complete.

### Places in a group

A program in a memory group starts, ends and is replaced by `exec` like any other program: the kernel runs the same steps, and the host performs the same effects (`runtime_core::program_control`, `host/src/kernel/program-launcher.ts`, `host/src/kernel/program-driver.ts`). Only its memory differs. An ordinary program has its own; a program in a group has a *place* in the group's memory (`crates/runtime-core/src/group_place.rs`, `host/src/kernel/group-place.ts`):

1. **Reserve.** When the host prepares the program, the kernel reads the layout from its file and takes a place of that size. A group that is full refuses it, and the caller of `exec` or `posix_spawn` gets an errno while its old program is untouched.
2. **Open.** Just before the host makes the Worker, the kernel lets the program use its place.
3. **Stop.** When the program ends, the kernel tells all its threads to leave, also those that wait or loop.
4. **Release.** Once the threads have stopped, the pages go back to the group. The host first stops listening to the channel of each thread, because that keeps the channel's page in use. A thread has stopped when its Worker said so (its fence), or when the engine joined it. If that is not known after 5 seconds, the group never uses the pages again.

`fork` gets the child's place in another way, because the child needs a copy of pages that its parent uses. The kernel makes the parent's threads stand still, makes the child, copies the pages (or [shares them](#copy-on-write-fork)) and lets the threads go on (`crates/runtime-core/src/group_operation.rs`). From then on the child starts as any forked child does (`runtime_core::program_control`): its Worker rebuilds the parent's stack and waits there until the kernel commits the `fork`.

A new thread is similar. It is made as in any program (`runtime_core::thread_create`), but its slot, which has its TLS block and its syscall channel, is a mapping in the program's address space, so the other threads stand still while the kernel makes it. The thread also gets a control block of its own from the group. Then the host starts its Worker as for any other thread. When that Worker has stopped, the host gives the slot back (`runtime_core::thread_slots`), and the next thread of the program can have it. If the host cannot tell whether it stopped, the program ends: every change of its memory waits until all its threads stand still, and this one may never answer. In a program outside a group only the slot is lost.

A place belongs to one image: a pid and its exec generation. It outlives the process record, so a parent can reap a child whose Workers are still stopping. During `exec` the old and the new image each have one.

So a parent can go on while the room that its child had is still taken. Programs do not notice: whatever finds a group full waits for programs that have ended to leave it, and fails only if that does not make room (`crates/runtime-core/src/group_room.rs`). This holds for `fork`, `exec`, `posix_spawn`, new threads, `mmap` and heap growth, and for a new group that needs the name, the GPU or the memory of one whose programs have all ended.

Mappings, `fork` and `clone` use kernel-owned continuations. Rust computes grouped layouts from the SDK artifact and retains exact admissions through allocator contention and cancellation. The host receives copied layouts and transport descriptors.

A reaped process-group leader retained in `Limbo` carries identity, not live execution, so it cannot block retirement of its already stopped image. Cooperative stop changes the SDK pause wait predicate before notifying; a task entering its wait after the notification must observe the changed predicate instead of sleeping indefinitely.
A stop can also land while a Worker is inside a host import, for example while a sibling thread follows its exit-retirement marker into `kernel_exit` during process exit. The Worker's address-space accessor treats the replica's cleared run word as that stop and unwinds the Worker, as the native checkpoint does, instead of reading the stopped address space. Import failure classification counts that unwind as retirement. A replica whose serial, generation or root names another image is still a protocol fault.

Grouped completion authority also belongs to the actual `ProcessTable`. It retains the exact task/channel/request, full-width result, prepared signal and native observation identity. Rust consumes flags and grants dispatch, publication, stop holds, interruption, discard and the terminal unwind selected by actual thread exit, process exit or exec commit. A request can outlive its image: a Worker parks on a request it has just published, a parked Worker counts as quiescent, and so a stop can finish before the host dispatches that request. Capture and terminal both acknowledge such a request without a call, and its channel goes with the image's retirement (`ProcessTable::group_request_outlived_image`). Native Promise settlement grants no publication or reuse permission. A completion holds physical controls independently of native pins until Rust accepts its final acknowledgement; physical release prunes idle metadata without a later host callback. Ordinary signal dequeue and direct host transfer publication cannot bypass this owner for grouped tasks.

Rust preflights all destination words before writing a signal record or publishing a result. Consecutive words on the same virtual page reuse the private-frame translation for that synchronous operation. Publication validates the entire locked SDK wait queue, records the first matching waiter, then writes the result and wakes that waiter. An unlinked node stays allocated until its waiting task returns.

The kernel Worker holds one physical atomic-word view per group backing. The view covers a prefix of the shared memory. When Rust requests a word beyond it, the adapter checks the current extent and refreshes the view. Per-process translation and exact native-wait pins still follow the current mapping and the Rust-issued receipt. See the [grouped completion and desktop measurements](measurements/2026-11-26-grouped-syscall-desktop-latency.md).

The kernel Worker sends a program's or a thread's Worker the compiled WebAssembly module it already holds for the exact, privately owned executable bytes. It checks the program's imports and extensions once and sends the result along; the Worker refuses a program that failed. The Worker itself checks the group layout and the absence of a start section before instantiating it. A cache miss compiles the bytes in the new Worker. [Firefox launch measurements](measurements/2026-11-26-grouped-process-module.md)

Group shutdown seals admission and selects current members in the actual Rust `ProcessTable`, using normal signal delivery. Native creator draining starts after that stop request, so a pending or stopped launch cannot hold the shutdown open indefinitely. TypeScript retains genuine platform objects, native observations and pending platform operations. Existing IPC, fork serialization, dynamic loading, graphics presentation and build/lazy-loading helpers remain in their normal layers unless this feature placed group policy there. Moving ordinary algorithms to Rust is not a requirement of this feature.

Host address translation and ordered queue notification execute shared stateless Rust SDK primitives against the admitted foreign memory; that extraction owns no pages, membership or lifecycle. Its bounded publication callback reports failure as data so Rust releases its own queue lock. The normal generator rejects start/data initialization, memory growth and mutable instance writes. Platform objects and native completion observations remain host responsibilities.

Grouped mappings must enter the Rust physical/PTE transaction owner. The ordinary direct/synthetic mmap, munmap, mremap and mprotect entries refuse grouped images; direct brk leaves the break unchanged. SysV attachment to a grouped image is unsupported and is refused by the kernel before attachment accounting, rather than entering the legacy synthetic-mmap and byte-mirror path. Ordinary processes retain that path. This refusal does not add SysV sharing to the grouped preview.

Mapping publication and rollback verify the whole live page table against
the transaction's expected snapshot while the image is paused and the
growth lock is held. They write only blocks that differ between the
transaction's before and after tables.

The kernel and a group's backing are separate Wasm memories. Raw host imports perform Rust-requested bounded byte and atomic operations; they do not choose frames or authorize reuse. Rust retains the actual logical memory-manager and driver plans through physical publication and commit, rather than asking TypeScript to reconstruct their effects. SDK private growth sends only its unsigned page delta through the admitted syscall channel. The actual kernel storage owner allocates and zeroes frames through its existing pool, retains image custody before publishing page-table entries, and publishes the new virtual extent last. Contention retries through the existing completion owner; stopped tasks cannot grow, and uncertain publication contains the image without dropping its charges. No SDK or TypeScript allocator chooses frames. A native wait's timeout permits a retry, never page reuse. After a fatal uncertainty, a copied snapshot captured before the fatal latch may describe retained charges; it does not reopen the failed kernel for inspection.
Inspection and UI consume that state; they do not invent group membership or
authorize reuse. The optional scalar usage API reports allocator contention as
`EAGAIN` without poisoning the kernel. No persistent browser or audio realm receives the guest
memory or a view into it.

Each program, fork and pthread admission reserves its completion-channel
metadata before publishing the task or constructing a Worker. The Rust task
ledger owns that allocation until the exact channel layout binds it. Binding
uses the reservation even when the metadata budget is full; an incorrect
channel cannot consume it. An unbound reservation grants no dispatch or signal
publication rights, and cancellation or retirement drops it with its task.
Once bound, the node stays with the exact physical owner through transport
detachment and acknowledgement. A live task can bind its same channel again
after the previous call settles without another allocation. Physical release
prunes the binding; a detached channel cannot dispatch or receive signals.

Unconstructed cancellation returns physical storage and releases task admission
in one Rust operation. Allocator contention retains the exact receipt and its
budget for retry. The host drops its platform references only after Rust
acknowledges cancellation; a failed attempt is not an absence or stop proof.

The embedding launcher explicitly selects a group through the normal host
contract. A caller cannot join an unrelated group by guessing an identifier.
The initial preview does not expose a guest syscall for arbitrary membership
changes. Two groups in one machine must have distinct identities and backing
ownership, with no accidental cross-group attachment. A failed admission must
roll back both kernel and host reservations exactly once.

Declared physical capacity, committed allocation, process and thread limits
must be explicit. Resource refusal remains visible through the existing
error path. The desktop preview does not raise the renderer or memory limits
to conceal duplicated storage. Browser-engine reservation costs constrain
capacity even when resident memory is low.

## Executable identities and prototype labels

The normal SDK currently emits the required memory namespace
`kandelo.memory-group.v3`, custom section `kandelo.memory-group`, and executable
metadata `version: 3`, `layout: 3`. Its additional metadata requires
`threadAttach: 2`, `cooperativeStop: 3`, `executionBarrier: 2`,
`orderedWaitQueue: 2`, `kernelGrowth: 1` and `kernelCopyOnWrite: 1`. The required function namespace
`kandelo.memory-group-growth.v1` exports
`__kandelo_memory_group_grow_v1(i32) -> i32`: an unsigned page delta returns
the old virtual page count or -1 on allocation refusal. The required function
namespace `kandelo.memory-group-cow.v1` exports
`__kandelo_memory_group_break_cow_v1(i32) -> i32`: an address on a page that
`fork` shared returns the physical address of a page of its own, or -1. A
grouped artifact without both exact imports is rejected, also in a group that
never shares pages, and has to be rebuilt. These identities come from
`crates/program-abi/src/program_extensions.rs` and the normal SDK translator;
readers must validate them, rather than infer compatibility from a report title.
Program ABI 56, the host adapter version, kernel group protocol 1 and mapping-description
protocol 6 are separately versioned contracts.

The historical research candidate was called **format4**. That label is not the
normal SDK's executable version or memory namespace. The integrated implementation
re-expresses the prototype's pointer translation and lifecycle behavior through
the supported SDK and kernel contracts. Matching a prototype label does not
prove semantic parity: actual memory-operation, pthread/wait, fork/exec/exit and
desktop tests provide that evidence. No artifact is restamped or admitted merely
to match the historical name.

## Executables and process lifecycle

The kernel starts a program of a group as it does any other: its Worker is made when the place opens, and a stopped process starts when it continues.

The launch transport carries scalar identity and the backing envelope. The
kernel Worker uses the registered image's translated address-space view for
syscall and device access. Each guest Worker constructs its own view upon
receiving the envelope. The session reads a process's PID and replica handle
from its Worker owner.

Kernel-owned SDK private-growth allocation is implemented and covered by the
real SDK validation. The [landing receipt](measurements/2026-11-25-shared-memory-scanner.md)
records validation of the develop-integrated candidate separately from earlier
runtime revisions and identifies checks not rerun for landing.

The normal SDK prepares versioned compatible executables. The runtime checks
the translated contract, program ABI and kernel-host contract before admission.
An incompatible executable fails clearly before replacing the current image;
editing a stamp is not compatibility. An ordinary executable keeps its ordinary
execution path. Running a translated executable outside a selected group is a
separate compatibility decision that requires explicit implementation and tests;
the desktop preview does not promise it implicitly.

Fork within a group preserves virtual pointer values. Private pages become
independent child state, at once or at the first write
([copy-on-write fork](#copy-on-write-fork)); shared mappings keep their backing identity and live
visibility. Each task has a 64-byte control record and its own translation
scratch and initialization state. Threads share their process's virtual root.
The v3 SDK layout calls these task control records `REPLICA_*`; the name refers
to an execution instance, not a copy of shared memory. For example,
`REPLICA_GROUP` is the group-ID field at byte offset 40 in that control record.
Constructors and active data initialization are not replayed into already
initialized shared state.

Exec preserves POSIX process identity while replacing the execution generation.
A compatible replacement may retain the explicitly selected group. Leaving a
group for an ordinary executable requires the same exact retirement and alias
accounting as exit. Unsupported transitions must fail before replacement,
leaving the old image usable. No implicit cross-group copy or attachment may
silently change shared-pointer semantics.

Exit, cancellation, exec, SIGKILL, construction failure and machine destruction
must retire all affected Workers, including threads in native atomic waits or
syscall-free loops. A peer waiting on the same physical word must remain live.
A parent can learn of an exit before those Workers have stopped, as with any
program. The pages stay taken until they have.
Page reuse requires exact execution-generation quiescence and release of every
remaining alias/object/snapshot owner. Quarantine is containment, not successful
reclamation. Existing ordinary-pthread gaps, including asynchronous cancellation and robust mutexes, are not silently broadened by this preview.

Logical growth and host control allocations serialize with the same mapping
publication rules. Missing pages below a logical high-water mark still need
mapping and initialization. Reused payload, scratch and control storage must
not expose a predecessor's bytes. Sustained growth and release must not consume
physical capacity monotonically when the released pages are reusable.

## Copy-on-write fork

In a group created with the copy-on-write attribute
(`kandelo-memgroup --copy-on-write`, `copyOnWrite: true` from a host, or
`MEMGROUP_COPY_ON_WRITE` through the extension) `fork` shares each private
page of the parent with the child until one of them writes it. The writer then
gets a copy. Without the attribute, which is the default, `fork` copies every
private page at once, as outside a group.

The attribute is off by default because of where a group that is too small
shows it. A copying `fork` fails with `ENOMEM`, which programs handle. With
sharing, the shortage comes later, at a write. A call into whose buffer the
kernel writes, such as `read` or `waitpid`, then fails with `ENOMEM` and has
done nothing. A store of the program itself has no error to return and ends
the program. The C library stores the results of calls such as `pipe` and
`clock_gettime`, so a shortage there ends the program too. The same grouped build runs in both kinds of group and reads the
same memory. Neither the saving nor the cost of a copy has been measured.

Only `fork` shares pages this way. `MAP_SHARED` memory stays shared for good,
a file mapped with `MAP_PRIVATE` is read into pages of the caller, and
ordinary `fork` outside a group copies all memory.

### Which images name a page

A page-table entry is `frame << 16 | flags`. Bits 0 and 1 are the read and
write rights, and bit 2 (`PTE_COPY_ON_WRITE`) marks a shared page. All other
flag bits must be 0. Reads use a marked entry like any other. `mprotect`
changes the rights and keeps the mark.

The kernel (`crates/runtime-core/src/memory_group/storage/`) counts the images
that name each shared frame. An image counts once, however many of its pages
name the frame. The frame belongs to no image, so either process may write or
end first. A frame is either in the private payload of one image, with no
marked entry, or it is counted here and every entry that names it is marked.
Anything else is corruption (`EIO`), and so is the mark on a shared object's
frame.

### Making a page private

Before a write the kernel gives the writer a frame of its own:

- If others name the frame too, it takes a new one from the group's pool and
  copies the page.
- If only the writer still names it, the writer keeps it, and nothing is
  copied or allocated.

It then rewrites every entry of the writer that names the frame, so that two
mappings of one page in one process stay the same page. It never touches the
page table of another image. A refusal changes nothing: `ENOMEM` if no frame
is free, `EFAULT` if the page is unmapped or its rights forbid the write.

An atomic wait or notify needs a private page too, although it only reads:
the thread must sleep on the frame that its process will write.

### Readers of the old frame

Other threads of the writer go on running meanwhile. One of them may have
looked an address up just before the entry changed, and it may still read the
old frame: a `memcpy` looks its source up once. If the writer gave up its
share at once, the other process could take the frame and write to it in the
middle of that read.

So the writer keeps its share until each of its other threads has been where
it holds no address of a frame (`storage/grace.rs`). The kernel posts a request
with bit 31 set (`REPLICA_REQUEST_GRACE`) to each thread that runs. The thread
acknowledges it at its next function entry or loop and goes on; it does not
stop. The share goes back at the next operation on the group's memory after
the last acknowledgement. A thread that waits in the kernel or stands still
holds no address, so nobody waits for it, and a program with one thread gives
its share back at once. Writers never need this, since no write goes through a
marked entry.

Each loop therefore polls. It loads one word of its control block, at offset
48 (`REPLICA_CHECKPOINT_IDLE`), and calls the checkpoint only if that word is
0. The kernel clears it whenever it asks for something, always after the
request itself is there. A thread sets it again when it goes on, and then
looks once more for a request that came in between. Programs that know this
protocol declare `executionBarrier: 2`.

### Who asks for a private page

Whoever writes a program's memory makes sure of it first.

- **The program.** A translated store that meets a marked entry calls the
  [`kandelo.memory-group-cow.v1` import](program-extensions.md#shared-memory-copy-on-write-version-1).
  That is request 610 on the thread's channel. When the group is full but an
  ended program or a thread's acknowledgement is about to free a page, the
  request waits for it. If it is refused, the program traps.
- **The kernel's Worker.** The Rust kernel makes the pages private just before
  it writes to them (`process_table::let_kernel_write`), below all its
  handlers, so no handler has to know of it.
- **The kernel in a program's own Worker** (the
  [in-thread kernel](in-thread-kernel.md)). It cannot change the group's page
  tables. It checks where a call will write before the call does anything, and
  leaves the whole call to the kernel's Worker if such a page is shared.
- **The host code in a program's Worker**, such as the loader and the code
  that rebuilds a stack after `fork`. It sends request 610 like the program
  (`WorkerChannelIPC.makePrivate`). The thread may be in the middle of
  filling in a request of its own, so this puts back the header words and the
  status that it found.

A call that has a result to give checks where it will go before it takes
anything: before a child is reaped, a signal is dequeued, or bytes leave a
pipe. It checks again after it has waited, because another thread may have
forked meanwhile. So a call that fails with `ENOMEM` for want of a page can be
made again.

### Pages that fork copies all the same

`fork` copies some pages also with the attribute, because someone watches
their frame or writes to it with nobody to tell about a failure:

- the syscall channel of each thread of the parent;
- the child's channel and the page below it, which the child's Worker writes
  before it may ask for anything (it may once its launch cannot be canceled
  any more, which is before the program exists);
- pages in which a thread waits for a word;
- the words that the kernel writes when a thread ends (`CLONE_CHILD_CLEARTID`)
  or when an interrupt timer fires (`Process::words_the_kernel_writes`).

### Limits

- A call does not wait for a page. If the group is full it fails with
  `ENOMEM`, even when an ended program is about to give pages back.
- A thread that stays in a long host call acknowledges nothing, so an old
  frame stays taken until it returns.
- `set_tid_address`, called directly by a thread other than the first, does
  not check the word it names. If its page cannot be copied when the thread
  ends, the word is not cleared.
- An address that has been looked up for writing may be used until the next
  checkpoint, because only a `fork` marks an entry, and it waits until every
  thread has stopped at one. An address of a marked page must never be used
  for writing, and one looked up for reading must not outlive a checkpoint,
  even one at which the thread does not stop. An optimization that keeps
  addresses across a loop has to follow both rules.

## Ordinary shell image integration

The shell image carries ordinary executables at their normal paths and SDK-prepared alternatives under `/usr/libexec/kandelo/memory-group/<source-sha256>/program.wasm`, using normal producer-owned lazy package archives. When the kernel names a group for a launch, the host looks the candidate up by the retained executable's content, and the kernel validates and binds the exact source and implementation descriptors. Ordinary shell launches keep ordinary execution. A launch through `kandelo-memgroup` selects the alternative for the program it starts; compatible descendants stay in the kernel-owned group, and a descendant with no alternative runs ordinary. Starting a program with no alternative in a group fails before commit.

The Cage, Sway and Sway/SFWBar shell profiles declare their group in image-owned runtime metadata (`runtime.memoryGroup`: a name, a size and whether it has the GPU), and the session starts each grouped launch by having the terminal's own shell run `kandelo-memgroup --name NAME --create ...`, so whichever launch comes first creates the group and the others join it. A computer booted from a profile that declares no group still offers the image's KMS Activities and `--display=kms` terminals: those use the one group the image's other profiles declare, when they all declare the same one, and are refused otherwise. The declaration grants nothing: the kernel charges the group against the machine budget the embedder provisions and applies the group's permission bits like any other. Every terminal is an ordinary login shell. A desktop Activity gets a fresh one, and the session writes its command there as `kandelo-memgroup ... -- /bin/sh -c 'COMMAND'`, so the command and what it starts run in the group while the shell that ran it stays ordinary. ScummVM inside a desktop runs `scummvm` grouped, loading its engine plugins through their grouped variants.

Every computer is a kgpu display machine (the Rust GPU switch). Its KMS display is drawn by the kernel's GPU worker, and every program that draws there links the Rust GL driver from the SDK sysroot, which serves only processes in the memory group that has the GPU ([architecture](architecture.md#kernel-gpu-execution-kgpu)). So every profile with `kms` declares a group with the GPU: the Freeciv, ScummVM, SDL2, modeset, LÖVE and FFmpeg video computers since Rust GPU slices 6 and 7, and the Sway, Cage and Sway/SFWBar desktops, where Freeciv and ScummVM started from Foot draw through the same driver. The GPU worker starts at the first kick and a group's backing is allocated at the first grouped launch, so a computer that never draws pays for neither. The ScummVM computer runs the plugin `scummvm` (since slice 7 Task 9); a game dropped on any computer or fetched from the ScummVM dock starts grouped, and its engine plugin loads through its grouped variant. On a `kms` computer every terminal is ordinary, including the one a user lands in after the computer's command exits, so packages without a grouped output work there; the command, the dock actions, Activities and `kandelo-page-terminal --display=kms` requests start grouped in their own right (maintainer ruling 2026-12-02). A GL program typed in an ordinary terminal fails with the driver's one diagnostic, because a plain exec stays outside every group. `kandelo-memgroup -n NAME -- PROGRAM` in that terminal starts it in the display group for a user the group's mode lets join. The session's grouped launches are lines it writes to a terminal after `login` has changed user, so the logged-in user creates the display group and owns it, with the default mode `0700`. That user can therefore join it by name from any of their terminals, for example `kandelo-memgroup -n display -- glmark2-es2-drm` while a desktop is running; another user is refused with `EACCES`. The line the session writes is what the terminal shows and the shell's history keeps, and typing it again does the same thing.

Filesystem persistence is independent of the process memory backend. Normal shell storage policy remains applicable to ordinary files; persistent writable shared mappings and changing shared-object sizes remain unsupported. As with ordinary computers, use `fsync` or `sync` before relying on an abrupt browser reload to preserve file data. These integration changes require same-image ordinary/grouped Node and browser evidence before delivery.

## In-memory shared objects and graphics

The preview targets anonymous inherited shared mappings, memfd, POSIX shared
memory and in-memory graphical buffers. Object identity follows the underlying
object, not a pathname or individual descriptor. Compatible mappings of the
same offsets within a group alias the intended physical bytes. Visibility
between guest loads/stores must not depend on a syscall or notification poll.

Descriptor reads/writes and mappings observe the same authoritative content.
Offset mappings, protection, close, unlink, descriptor transfer, growth and
truncation require ordinary platform semantics and explicit lifetime tests.
Unsupported operations must return an honest error rather than create a
disconnected copy. Cross-group transfer must either have a documented coherent
implementation or fail explicitly. It must not join groups implicitly.

Graphics integration preserves buffer-release, upload, presentation and context
ownership fences. Direct CPU sharing does not remove independent GPU storage
or establish zero-copy presentation. Resize and context loss must not release
backing still used by a client, compositor or in-flight submission.

Persistent writable regular-file MAP_SHARED, mixed ordinary/grouped graphical
buffer clients, System V direct sharing, and vfork remain outside the initial
preview.

### Side modules

A grouped process loads any side module whose translated variant is
installed at `/usr/libexec/kandelo/memory-group/<sha256>/program.wasm`,
where the digest is that of the exact bytes `dlopen` read
(Rust GPU slice 7 Task 9, maintainer ruling on Open decision 3). The
variant imports the caller's physical memory and replica binding, so it
shares the process's page table.

The kernel admits each variant before the loader instantiates it, as exec
admits a grouped program (`runtime_core::side_module_variant`, extension
request 606). The process worker opens the content address with
`O_NOFOLLOW`, reads it, and asks the kernel about the descriptor. The
kernel refuses it unless every component of the address is reached
without a symbolic link, the file is a regular file and the one the
descriptor names, it is a side module (a `dylink.0` section: a grouped
program's image, which shares the content-address root, is refused, so
`dlopen("/usr/bin/ffplay")` fails there), its recorded source digest is the
SHA-256 of the bytes `dlopen` read, and its grouped layout and ABI are
current. The kernel streams the variant through a fixed 64 KiB window
(`SCAN_WINDOW` in `crates/runtime-core/src/side_module_variant.rs`),
decoding only the sections the checks need, so an admission never
allocates in proportion to the file (an entry the checks decode must fit
in half the window). Each pass reads and hashes every byte once; a variant
whose marker export is wrapped needs another pass per wrapper, up to
`MAX_MARKER_WRAPPER_DEPTH + 1` passes (`admit_variant`), so one request
reads and hashes at most that many times the file, and the file is at most
`MAX_VARIANT_BYTES` (64 MiB). Today's variants answer on the first pass.
It answers the digest of the bytes it admitted, and the loader
instantiates only bytes with that digest. The scan costs about 24 ms per
`dlopen` of libscumm (6.7 MB), measured natively; in the kernel on Node,
timing a 477 KB variant gave about 4-5 ms per MB, so about 25-30 ms for
libscumm (extrapolated, not measured in the kernel). A fresh `dlopen` of bytes that already declare grouped
memory is refused; such bytes pass only when the loader replays the
process's own archived libraries (a fork child, and a thread's Worker
materializing libraries another thread loaded), whose host-held archive
holds the variant the kernel admitted at the original `dlopen`. A library without an admitted
variant fails `dlopen` before the loader allocates for it (a refusal keeps
no memory; the one page a process's first refusal can leave is its dlopen
archive header, which the first loader operation of any kind creates and
later ones reuse), and `dlerror()`
leads with the boundary and the tool that produces a variant
(`wasm32posix-shared-memory --side-module`), then a reason, then the
library. Install a library stamped (`cargo xtask stamp-abi-contract`)
before translating it: the translator records the stamped bytes' digest.
Ordinary processes load the ordinary library unchanged.

**Programs linked against shared libraries** run in a group too, once the
program and each library are translated
([programs that share libraries](sdk-guide.md#programs-that-share-libraries)).
Each process has its own copy of a library's writable data, as in an ordinary
process.

Processes of all groups share one compiled copy of each translated library
(`host/src/kernel/shared-libraries.ts`). The kernel worker has the kernel admit the
variant with the same checks (`admit_installed_variant`), reads it, compares
its SHA-256 with the admitted one and compiles it. It does this before it
starts a program that was linked against the library, and after a program
opened one with `dlopen`. A process that receives the module then neither
reads nor scans the library again. Without it the process loads the variant
as described above.

The package build derives the variants: every `.so` runtime file of a
program package with a grouped output (ScummVM's engine plugins), and every
`.so` of a library package (Node's Amaro and Undici libraries), unless the
manifest opts out with `[shared_memory] side_module_variants = false` and a
reason ([package management](package-management.md#shared-memory-outputs)).
A program's variants are image lazy archives at their content addresses; a
library's sit at their content address in its package tree, and a bundle
that installs the library copies them (the Node archive does).

A `.so` built inside Kandelo with its own clang has no variant, so a grouped
process cannot load it; build it with the SDK and translate it, or load it
from an ordinary process.

`host/test/grouped-side-modules.test.ts` runs one C++ program ordinary and
grouped against one side module and requires the same results: virtual
calls and typeinfo across the boundary, calls through the shared table,
C++ exceptions thrown on each side and caught on the other, fork with the
module loaded, and dlclose followed by a fresh load. A `thread_local`
defined in a side module is per thread on both backends when the main
thread loads the module: each other thread gets its own block, freed at
thread exit and `dlclose`, and a child forked from a thread keeps that
thread's values and block (its `dlclose` frees it, and `dlsym` of a
thread-local symbol names it). A module a pthread loads serves the main
thread and later pthreads, each with its own block, and the main thread
can close it (`pthread_dlopen_serves_every_thread`). A child forked from
a thread runs on the process's main channel in its copy of the memory, as an
ordinary child does. The save page there holds the dynamic loader's control
words (archive head, writer lock, staged-load owner, generation fence), so the
child's Worker finds the loaded modules to replay. The word offsets are `process_memory::DLOPEN_*` in
`crates/shared`, generated for the host loader. A C++ side module
with a catch handler links its own unwinder: the Wasm unwinder's landing-pad
context is thread-local, and wasm-ld could not use another module's
thread-local variable when these modules were ported. PostgreSQL and Apache are later
consumers, not prerequisites for the desktop milestone.

## Desktop-first opt-in

`BrowserMachine` and `NodeMachine` provision one machine budget,
`memoryGroups: { totalBytes, maximumGroups }`, which has a default from the
runtime memory profile
([the machine budget](#creating-joining-and-ending-groups)). The kernel
creates each group, with the attributes its creator chose. Tasks counted
against a group's quotas include each process's main execution, pthreads,
pending admissions and executions awaiting exact retirement. The kernel
refuses a count quota with `EAGAIN` and backing exhaustion with `ENOMEM`.
Fallible kernel metadata allocation and host Worker construction can also
refuse admission; a group without count quotas is not promised unlimited
resources.

The Node/browser host method `getMemoryGroupUsage()` returns a copied scalar
snapshot of every live group, one record per group in id order, and an empty
list when the machine has none. A group that ended is not listed.
Reading does not create a group or reserve backing. Each record's admission
and backing counters are collected under one kernel entry; they describe
different owners and need not have identical image counts during preparation
or retirement. The result carries no memory, views, mapping roots or
admission capabilities. This optional troubleshooting API runs only when
called; it adds no polling. The normal browser app also exposes these copied
counters under Internals → Config → Kernel, as `kandelo.memory_group.count`
and one `kandelo.memory_group.<id>.admission.*` and `.backing.*` block per
live group. Opening or refreshing that view
requests a new snapshot through `ActiveComputer.getKernelState()`; it creates no
group. Inspection does not start programs in a group. Every size is in
bytes, and a `backing` value of `unallocated` means the group has no backing yet.
A machine replacement during inspection rejects the old response rather than
showing another machine's counters. Errors remain visible in the Inspector.
If a guest holds the allocator lock, the call rejects with `EAGAIN` instead of
blocking the kernel Worker. The caller can request a fresh snapshot later.
A guest reads the same ledger from `/proc/kandelo/memgroups`.

`admission` reports the kernel identity, effective limits and live/pending task,
process, image, backing and quarantine counts. `backing` is `null` until backing
exists; otherwise it reports allocator, shared-object, replica, native-observer
and mapping-staging counters. It also reports `devicePinnedBytes`: the memory
device pins still hold (`kernel_device_pinned_frames`), which a kgpu device may
still read or write and the allocator will not reuse. The kernel counts it over
every group, so each record repeats the machine's one number; only the group
that has the GPU can hold such pins. Every size in these records is in bytes.
The kernel accounts in 64 KiB granules, so each is a multiple of 65,536, but
the granule is not part of the record. `allocatedBytes` counts live pool
allocations once; `sharedBytes` counts unique object memory, not the sum
across aliases. `physicalExtentBytes` is the current common buffer capacity,
`highWaterBytes` is the allocator high-water mark and `maximumBytes` is the
group's reserved budget. A backing stays available for reuse while its group
lives; returning pages to the allocator does not shrink its buffer, and the
kernel drops the whole backing when the group ends.
None measures browser RSS, GPU storage or native
Worker/code memory. `mappingStagingBytes` counts independent host staging bytes;
`retainedMappingReferences` and `sharedImageReferences` are reference counts.
Copied inspection is observational and never authorizes reuse or admission.

Compatible byte launches through `spawn(bytes, argv, options)` start in the
group their `memoryGroup` launch attribute asks the kernel for. A group's
budget is a physical ceiling for that group; it does not raise ordinary
process or renderer limits. Ordinary artifacts keep the ordinary backend,
and a grouped build launched with no group is refused. The disposable kernel Worker owns launch, fork,
pthread, compatible exec and retirement; the embedding receives copied
output and status.

Both embedding hosts also support initial grouped `spawn` and compatible
`posix_spawn` children of grouped parents. The kernel decides the backend of
the exact retained target before initial commit, from the root's exec memory
group or the parent's group. It takes the place before the commit, for the
generation that the commit makes, so a full group refuses the program while the
caller can still get an errno.
An ordinary launch keeps its existing checks. Committed path and spawn executables retain
their descriptor, inode and credentials instead of attaching an anonymous copy.
Group backing allocation remains lazy until a compatible executable launches.

Real SDK Node/browser regressions exercise path launch, fork, pthreads,
permission refusal, a grouped build launched with no group, and executable
identity in spawned
children. A program whose Worker cannot be made dies of `SIGKILL`, as an
ordinary one does, and its pages go back to the group. These pass on Node and all three
browser engines. The pinned integrated runtime also passes the full normal
browser-memory gate and bounded built-app checks recorded in the
[current integration checkpoint](https://github.com/Automattic/kandelo/blob/fb798e1ea88a065b343fcb06a28b0def9c96bc66/docs/measurements/2026-11-20-shared-memory-desktop-current.md).
Those results do not establish sustained WebKit reliability or a resource benefit.
The earlier byte-launch controls remain separate from the normal app path below.

The normal shell configures the SDK catalog and group budget as embedder
policy. Its profiles and Activities select the backend per process family,
while retaining the computer library and normal filesystem storage policy.
Custom images and boot links cannot grant this capability. Grouped KMS
attachment uses the disposable bitmap display relay through the existing
display API.

The maintained canonical consumers described below cover the normal shell
profiles. Earlier standalone desktop pages, global build flags and derived
image recipes were removed after this integration. Their source and failed
experiments remain available in the [pinned pre-cleanup revision](https://github.com/Automattic/kandelo/tree/84f6213ee030300ce27e5a1de7aedaca078b924b)
and retained worktree evidence; they are not supported launch paths. The
[cleanup validation receipt](measurements/2026-11-22-shared-memory-cleanup.md)
records the current normal-app checks and observed failures, including the
WebKit admission-stress timeout and mixed Freeciv gameplay results.

They cover physical input, workspace changes, exit and CPU-renderer restart
on Chromium, Firefox and WebKit. These bounded checks are separate from
sustained lifecycle and resource acceptance.

The canonical capacity consumer checks twelve actual Foot processes and their shell children,
physical Ctrl+D exit, replacement by a new terminal PID and guest-driven Sway
exit. The final zero-terminal check requires init PID 1 in the same process
snapshot, so a transient loading table cannot satisfy cleanup. The check waits for an actual Bash
prompt in the focused tile before shell input, rather than treating process
creation as input readiness. It passes all three engines. Earlier Firefox exit
and diagnostic focus failures remain in the current measurement record. Twelve is a regression workload, not a capacity
promise or a configured maximum.

The same capacity consumer also checks two terminals on a native 3072×1728 scanout.
Six workspace moves and retiles resize the actual Foot buffers between full
and half width, including the hidden window. Both terminal PIDs must survive,
and each workspace must produce fresh exact file contents through physical
keyboard input before the next move. The check observes the kernel-reported
scanout mode, rendered focused prompts and guest-driven Sway exit with zero
Foot processes. It does not treat placeholder canvas dimensions as the guest
mode or claim that changing the browser viewport switches a live monitor mode.
These maintained checks pass on all three engines; the separate long WebKit
failures and resource limits remain in the
[current measurement record](https://github.com/Automattic/kandelo/blob/fb798e1ea88a065b343fcb06a28b0def9c96bc66/docs/measurements/2026-11-20-shared-memory-desktop-current.md).

Grouped child exit notification follows the same execution-stop boundary as
wait status. The kernel keeps SIGCHLD and automatic reaping pending while any
exact execution receipt still owns custody, including quarantined siblings.
A parent awakened by SIGCHLD can therefore observe the child's exit through
`waitpid(..., WNOHANG)`; it cannot consume its only notification before that
status is available. The public Node regression repeats this signal-driven
reaping pattern for 64 exits with live pthreads, in both prepared and ordinary
program modes.

### Shell desktops and partial development images

The canonical shell includes Cage/Foot, Sway/Foot and Sway/SFWBar as profiles
and Activities. Its default shell keeps ordinary execution. Select a desktop
profile in the computer library or start its Activity in an existing shell
computer. The Activity requests shared execution for its own process family;
it does not replace the computer or change other terminals' execution mode.
All three profiles use the normal computer storage policy.

Programs declare a compatible alternative in their own `package.toml` with
`[[outputs]].shared_memory_from`, using the normal SDK translator, resolver,
cache and lazy ZIP machinery. The shell composer installs available alternatives
at `/usr/libexec/kandelo/memory-group/<source-sha256>/program.wasm`; it needs no
separate program list or desktop package. Ordinary executables retain their
original bytes and guest paths. The host locates a candidate by source digest;
the kernel validates and binds the retained source and implementation descriptors
for an explicit shared launch. Both sides remember the source digest of a
kernel-attested file version or archive extent, so relaunching an unchanged
program does not hash it again. The kernel still checks every candidate's
recorded source digest, and it copies the candidate snapshot it already read
instead of reading the file again while that file's version is unchanged. The embedding host configures the backend and
budget. Image metadata or URL parameters cannot grant it.

For development, compose a normal partial shell containing the desktop
closure instead of rebuilding every shell package:

```sh
./run.sh partial shell cage foot sway swaybg sfwbar freeciv-browser-bundle scummvm curl unzip sysklogd desktop-data bibata-cursor-theme
./run.sh browser --partial
```

Add `cage-docs sway-docs foot-docs freeciv-docs scummvm-docs` for upstream manuals.
Partial images install named packages; building a dependency does not itself
install that dependency's application into the image. Compatible outputs follow the selected producers, including base shell tools.
A minimal `./run.sh partial shell grep` can therefore exercise grouped commands
without any desktop packages. This path produces
the normal partial manifest and image, without manufacturing another desktop
image at launch. The old standalone desktop recipe and eager preparation
tool are archived at the pinned revision above.

Run `freeciv` or `scummvm` from Foot. `scummvm-play GAME` uses the
existing SHA-256-pinned freeware catalog through guest curl and unzip.
ScummVM's fourteen engines, including SCUMM v7/v8, are plugins it loads
through their grouped variants. Compatibility is an SDK build requirement, not an app
certification gate before experiments.

The maintained canonical consumers use the normal app with no global preview
flag:

```sh
scripts/dev-shell.sh bash -c '
  export WASM_POSIX_RESOLUTION_POLICY=source-only-v1
  export WASM_POSIX_SOURCE_ONLY_BINARY_ROOT="$PWD/local-binaries/source-only-v1"
  unset KANDELO_TEST_MACHINE_URLS KANDELO_TEST_PARTIAL_LIBRARY_MANIFEST
  cd apps/browser-demos
  npx playwright test --config playwright.shell-shared-desktop.config.ts --project chromium --project firefox --project webkit
  npx playwright test --config playwright.canonical-shared-desktop.config.ts --project chromium
'
```

The first selection checks real Foot input, ordinary-file persistence across
reload, and an ordinary-shell-to-Sway Activity in the same computer. The
second selects normal-gallery desktop, Freeciv, ScummVM and capacity consumers.
ScummVM gameplay requires the actual pinned game download and a fixed
1280×840 unit-scale viewport. A missing download, incomplete gameplay, failed
native Quit or incomplete process retirement fails the run. Neither command
proves audio, sustained gameplay, net memory savings or performance.

Earlier dedicated-preview results are retained in the dated measurement
records. They do not establish acceptance of the normal shell integration.
The current validation receipt identifies the partial image and exact test scope. The first iteration was validated with partial builds at the maintainer's request; it does not claim a new full canonical-product or full-gallery browser-memory run.

## Accounting and acceptance

The desktop-first integration implements fixed-size tmpfs and memfd objects with shared mappings and coherent descriptor reads and writes within the existing file size. Kernel backing and mapping owners retain one physical object through descriptor close, unlink where applicable, and fork. Positioned I/O preserves the seek cursor; ordinary reads and writes advance the shared open-file-description cursor. Offset mappings use the platform page alignment and may select bounded prefixes, middle slices or suffixes within the object's page-rounded extent. First promotion transfers the complete object's content even when the first mapping covers only a slice, so later aliases and descriptor I/O cannot lose unmapped bytes. The real SDK shared-file probe has covered this bounded surface on Node, Chromium, Firefox and WebKit; the current receipt identifies which checks were rerun. See the current validation receipt for the selected conformance and repeated desktop/lifecycle checks; this is not full POSIX conformance.

Promotion refuses pre-existing legacy mapping holds; ordinary or cross-group shared attachment is refused. An unpublished preparation abandoned during cleanup releases its mutation fence. Descriptor writes that would extend EOF and size-changing truncation remain unsupported and return an error before modifying content. Growth, truncation and their effects on existing mappings remain an explicit follow-up; the fixed-size surface does not complete that mapped-file contract.

The desktop integration also admits read-only `MAP_SHARED` mappings of
rootfs files, including files on a persisted computer, under a kernel-held immutable read lease. Their VMA
keeps `MAP_SHARED`; physical read copies are independently reclaimable.
Writes, truncation, writable protection and legacy shared attachment are
refused while the lease exists. Closing the descriptor does not release the
lease; the final mapping/source reference does. The storage policy does not make a leased file writable: persistent writable shared mappings and expanding these mappings remain unsupported.
This is a bounded read-only surface, not general writable regular-file sharing.

Host-adapter 23 adds the exact owned-driver mapping bridge. EGL command
streams use private process pages through the same barrier acknowledged by every task and
staged physical allocation as other grouped mappings. Their existing driver
token and transaction retain authority through construction or rollback.
Exact unmapping retires the driver binding before releasing physical pages.
When `munmap`, `MAP_FIXED` or `mprotect` has split the mapping, one
scattered transaction covers every surviving fragment: the logical plan
unmaps each one from the same proposed snapshot, and the physical stage
clears only those fragments' page-table entries inside their hull, so a
replacement between them is untouched.
Host-adapter 24 additionally binds CPU graphical BOs to kernel-owned direct
group objects. Their fixed-size, page-padded backing is retained by the BO
through GEM/PRIME, framebuffer/cursor and VMA ownership. Bounded prefix maps,
aliases, fork inheritance, fragmented unmap/fixed replacement and shrinking
remap preserve object offsets. Expansion remains refused with `EFAULT`.
Ordinary mirrored and cross-group CPU mappings cannot join that backing.
Host device reads refresh independent bounded staging; device writes update
the same group object. No raw guest virtual pointer becomes a physical
Memory offset, and staging never writes itself back over guest changes.
The current validation receipt covers the desktop and lifecycle workloads exercised with this implementation.
GL submissions read checked virtual addresses and copy
only the submitted range into the existing command queue; they never treat
guest pointers as physical offsets into the common Memory. GPU storage and
presentation copies remain separate costs.

Report distinct quantities: per-process virtual mappings, private/shared and
proportionally attributed bytes; unique group payload; runtime scratch and
metadata; retained owners; reusable capacity; allocation extent; declared
physical backing capacity; and measured OS footprint. Mapping/admission charges
are not additional physical copies. Logical counters are not RSS or PSS.

The reproducible desktop baseline uses Sway and two Foot terminals at
3072x1728 with the existing GLES renderer, configuration and limits. The
ordinary arm loses a terminal after a compositor shared mapping is refused.
The grouped experiment survives visible/hidden workspace movement and retile
on Chromium, Firefox and WebKit. This establishes capacity value for that
workload. The lower-resolution [format-4 resource screen](https://github.com/Automattic/kandelo/blob/fb798e1ea88a065b343fcb06a28b0def9c96bc66/docs/measurements/2026-11-16-shared-group-desktop-cost.md)
found faster verified shell response and higher total browser footprint in
three fresh Chromium launches per arm. It does not measure the integrated feature.

The original staged roadmap remains follow-up work. This iteration keeps fixed-size
in-memory shared objects and compatible participants; it does not complete general
shared-file growth/truncation, persistent writable sharing or mixed graphical clients.

Validation must distinguish native, Node, browser, ABI, conformance and resource
results. Chromium and Firefox are supported preview targets. WebKit remains
experimental within the [landing receipt's scope](measurements/2026-11-25-shared-memory-scanner.md).
Playwright WebKit is not native Safari evidence. Record failed
and unrun checks, and distinguish the pinned tested runtime from later source
integration. A matched ordinary control measures group costs; it does not replace
a target-branch benchmark comparison.

No fixed performance threshold has been agreed. Publish the measured tradeoff
before promotion: capacity benefit, total footprint, CPU, input response and
presentation observations. Usable interaction permits measured overhead; it
does not waive correct semantics, bounded ownership or truthful reporting.

### Translated code speed

Grouped programs run translated code: every load and store is checked
against the process's page table. Since 2026-12-05 a wrapper resolves an
access inside one page inline and calls the checked helper only for page
crossings, scratch staging and failures
([translator README](../crates/shared-memory-instrument/README.md)). Since
2026-12-06 it compares the page index with the instance's own copy of the
page count rather than loading the root's count with an acquire load at
every access, which was about half of translated time on SpiderMonkey. The
bound is the per-access checks themselves (the root and page-count globals,
the page-entry load and their compares), not calls. Measured on CPU-bound work in the same
LÖVE, grouped time over ordinary time:

| Workload | Before, Node / Chromium | After, Node / Chromium / Firefox / WebKit |
|---|---:|---:|
| Lua table/math loop | 4.3x / 4.2x | 2.5-2.7x / 2.6x / 2.6-2.8x / 2.7x |
| Box2D world | 5.8x / 6.2x | 3.0-3.1x / 3.3-3.6x / 3.6-3.7x / 3.3x |
| Ogg Vorbis decode | 10.5x / 8.4x | 4.0-4.5x / 4.7-4.9x / 3.6-3.7x / 3.7x |

A system call costs about 1.4-2.2x its ordinary cost. Pointer chasing and
bulk `memory.copy` stay near ordinary speed; tight load/store loops still
pay about 6-7x on every engine. SNKRX's start went from about 40 s to
21-22 s on Chromium and WebKit and 27-28 s on Firefox, and its arena, at the
edge of its 60 Hz fixed-step budget, from 0.4-10 to 23-44 frames/s on
Chromium and WebKit; `kandelo-love-snkrx.spec.ts` holds both. Firefox's
arena runs at 12.6-13.9 frames/s and fails the spec's floor of 18: its
ordinary Box2D and Vorbis are already 1.4-1.5 times slower than Chromium's,
which puts SNKRX's unclamped fixed-step loop past the point where an
update costs a whole frame (see the record).

### Per-process resident bytes

`/proc/<pid>/status` reports one kernel measurement of the caller's current
address space. Grouped memory is the only backend with that measurement.
`VmSize` is the published linear extent in KiB, including holes left inside
that extent. `VmRSS` is the number of well-formed page-table entries below
the extent whose frame is still in the image's private payload or an attached
shared object, or shared with a `fork` relative, also in KiB. Kandelo pages are 65536 bytes, so both values are
multiples of 64. The same snapshot supplies both lines. Re-open the file for
a newer snapshot; procfs still freezes content at open.

Each virtual page counts, including two aliases of one frame. Threads of one
process share that process total, including a thread stack while that mapping
exists. A private fork has its own table: private
pages count in both address spaces, also those that the two still share
([copy-on-write fork](#copy-on-write-fork)), as in the resident size of macOS,
Linux and the BSDs. A later private
allocation in one does not move the other. An exec generation counts only its
own table. `PROT_NONE` still names a frame, so it stays resident. Discarding
advice, including `MADV_DONTNEED`, does not remove the entry. Unmap removes
the entry but does not shrink the extent and does not forget a frame that the
pool still charges. Control pages, scratch, pool high-water, the group's
budget and group-wide `allocatedBytes` are not this number.

A live ordinary process has no page table of guest frames. Its `VmRSS` line
is `0 kB`. That zero is the count of resident guest frames, so it is not the
linear reservation. Its `VmSize` line stays the historical `0 kB`
placeholder; that placeholder is not an extent. A zombie whose grouped image
is already gone reports `VmRSS` and `VmSize` as `0 kB`. While the image still
exists, including after exit and before retirement, the report is that table.
Limbo processes stay invisible. `EAGAIN` means the root grow lock or a mapping
publication was in progress. `EIO` means the pool or a page-table entry was
not something the image could own. Neither becomes a zero.

`/proc/<pid>/stat` `vsize`/`rss` and `ru_maxrss` stay the historical zeros.
That fixed record is not this measurement. The guest manual page `proc(5)` states the same contract. Peak resident memory is not tracked. The embedding host's
process RSS is a different quantity. Reading another process uses the same
procfs visibility rules as the other `/proc/<pid>` files. No new syscall or
host-adapter import carries this value. `uv_resident_set_memory` reads the
calling process's `VmRSS` line. `0 kB` is 0 bytes. The literal `unavailable`
stays `UV_ENOSYS` and does not become the linear reservation. `N kB` is
returned as `N * 1024` bytes. Peak
RSS remains `uv_getrusage`'s unsupported `ru_maxrss`, not this measurement.

## SDK contract checks

The maintained SDK cases prepare real C programs through `wasm32posix-cc`,
the normal fork instrumenter and `wasm32posix-shared-memory`. They cover
admission, private/shared mappings, protection, fork, exec, pthreads, waits,
rollback and executable identity. They run through the public Node/browser
launchers and disposable kernel workers. These bounded checks do not replace
full conformance, sustained desktop or resource acceptance.

Concurrent allocation checks run three real fork children through 384 SDK
`memory.grow`/kernel `munmap` cycles alongside 512 parent kernel `mmap`/`munmap`
cycles. They verify zeroed reuse, live payload stability and exact retirement.
Compiler-only checks use fixed protocol inputs, with no host allocator model.

The browser-memory gate also exercises the real Rust kernel through its host
worker boundary. Those checks cover exact Worker receipts, Node joins versus
browser exit notifications, constructor uncertainty, asynchronous reference
retirement and allocator contention. Rust tests own allocation, barrier,
mapping and reclamation coverage; copied wire replies test transport only.

After normal artifact preparation, run them through `scripts/dev-shell.sh`
with `WASM_POSIX_RESOLUTION_POLICY=source-only-v1` and
`WASM_POSIX_SOURCE_ONLY_BINARY_ROOT="$PWD/local-binaries/source-only-v1"`:

```sh
(cd host && npx vitest run --config vitest.grouped-sdk.config.ts)
(cd apps/browser-demos && npx playwright test --config playwright.grouped-sdk.config.ts)
```

See the [address-space architecture](architecture.md#experimental-process-address-spaces)
for the runtime mechanism. Earlier protocol revisions and investigation
checkpoints are retained in the [pinned implementation history](https://github.com/Automattic/kandelo/blob/84f6213ee030300ce27e5a1de7aedaca078b924b/docs/shared-memory-groups.md#implementation-history)
and dated measurement records. Those historical stages do not define the
current supported surface.

### Grouped channel publication

The host materializes detached syscall outputs before asking the actual Rust
completion owner to publish. Rust retains the result and prepared signal,
preflights physical destinations and publishes through its ordered wait queue.
Queue contention selects an exact native observation; its real settlement is
reported before Rust decides whether to retry, hold, publish or discard.
Queue validation precedes payload and status stores. Waking a node does not
retire the returning native waiter or release its physical pin. An uncertain
foreign write quarantines the image and retains its charges.


Private Worker IPC requests wake the kernel's native observer directly. Replies
and guest atomic notifications continue to use the versioned group wait queue.
Every notification validates the current source and virtual word; no translated
pointer or guest view is retained across calls.

A naturally exiting pthread may lose its Rust task and host registration before
its final EXIT response can take the queue mutex. That exact retired mailbox
keeps only terminal publication authority until the response lands. It never
relistens or dispatches another syscall; ordinary stale completions remain
rejected. The final wake grants no Worker quiescence or storage reuse proof: the
existing exact Worker, native-observer and image retirement fences still apply.
If teardown cancels this queued response, its last actual native observation
still settles before releasing the retired transport token. STOP/CONT preflight
preserves this terminal queue owner without reactivating the removed task.

Fork, session shutdown and grouped delayed-result authority also reside in the actual kernel owners described here.
