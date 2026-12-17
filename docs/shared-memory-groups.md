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
GPU serves the group (`--gpu`), and whether `fork` shares private pages
copy-on-write (`--copy-on-write`; see
[copy-on-write fork](#copy-on-write-fork)). The kernel rounds the budget up to its 64 KiB granule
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

When the option is omitted the hosts use the runtime memory profile: 1 GiB
and 8 groups on a desktop browser and on Node.js, 512 MiB and 2 groups on a
constrained browser. On WebKit a shared memory's maximum is reserved when it
is constructed, so the kernel constructs a group's backing at its full budget
there and the total is real address space; elsewhere a backing starts at one
granule and grows. A reservation the engine has not yet collected can make a
new group's construction fail with `ENOMEM` on WebKit even though the kernel
has returned the old group's budget.

**Launches the host starts.** A machine's first process has no guest parent
to run the utility for it, so `spawn` and `spawnFromVfs` accept a relay of
the same operations, performed with the root's own credentials:

```ts
// Create a group for this root.
host.spawnFromVfs('/usr/bin/sway', ['sway'], { memoryGroup: { create: { memoryBytes: 512 << 20, gpu: true } } });
// Join "desktop", creating it if it does not exist.
host.spawnFromVfs('/usr/bin/foot', ['foot'],
  { memoryGroup: { create: { name: 'desktop', memoryBytes: 512 << 20 }, joinExisting: true } });
// Join a group that must exist.
host.spawnFromVfs('/usr/bin/foot', ['foot'], { memoryGroup: { name: 'desktop' } });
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

Image-mutating mappings, fork and pthread-control reservations enter a kernel-owned operation queue. Rust issues exact task-bound tokens and permits only the earliest live operation on an image to begin its pause. Cancelling an operation from the middle cannot let its successor bypass an earlier operation. Outstanding operations prevent image reclamation; an owning task's scratch cannot retire while its operation remains live. Host promises wake continuations, which must recheck Rust readiness before proceeding.

Rust combines adjacent frames when clearing a pool selection. Fork shares
untouched private frames between parent and child, and copies only the
observed pages listed under [copy-on-write fork](#copy-on-write-fork). It
copies a run only when both the parent and child physical pages are
consecutive. Private aliases of one frame name the same child copy or the
same shared frame, and shared mappings still refer to the original shared
frames. Root launch, exec and fork use the same bounded writes for an
unpublished page table and publish its extent after the table is complete.

Root preparation, mapping, fork, exec replacement and pthread preparation use kernel-owned continuations. Rust computes grouped layouts from the SDK artifact and retains exact admissions through allocator contention and cancellation. Normal executable commits retain the parsed layout metadata; direct byte-supplied roots read their attached executable once before admission. The host receives copied layouts and transport descriptors.

After exec commit, the retained Rust controller selects detachment, exact stop observation, native Worker termination/join, replacement installation or signal cancellation, old-image retirement, replacement binding/start and final publication. At the join effect the kernel adapter uses the existing Worker bindings for the exact predecessor group, process and generation. A binding already detached has passed its own containment. The host reports completion with the exact future receipt and effect identity. Out-of-order or repeated completions cannot advance the operation. A failed platform action retains custody; it does not become proof of Worker absence, stop or reference release. Registration still reports actual platform bindings through the kernel entry gate.

Worker terminal fences, native exit/join observations and sealed never-started handles are reported as distinct facts to the actual Rust group owner. Rust uses the bound platform capability to decide whether a native exit is a join; a browser's synthetic exit leaves execution custody intact. One host object holder retains real endpoints, callbacks and native observations, without deciding release eligibility.

Normal image/thread retirement first detaches and settles its transport. Rust then authorizes an exact task's reference disposal and retains the corresponding charge until JavaScript acknowledges it. The issued effect and launch rollback share the same pending host disposer. An independent rollback requests authorization before disposal. Stopped scratch and image pages remain charged until the exact disposal and native-wait observations settle. A disposer failure remains attached to that Worker and leaves the kernel's acknowledgement outstanding.

Post-construction image and thread retirement also use kernel-owned continuations. Rust checks eligibility and exact receipts, identifies exec futures requiring cancellation, and waits for actual host detachment before reclaiming storage. Native retry replies carry an observation identity and backing resource, without granting an execution descriptor after source revocation.

Process-exit stopping and publication use a kernel continuation as well. It retains the exit status and parent identity before native reaping, selects stop/progress effects, and requires exact Worker-stop proof before returning the exit event for host notification. A stopped event cannot be consumed by a replacement generation.
A reaped process-group leader retained in `Limbo` carries identity, not live execution, so it cannot block retirement of its already stopped image. Cooperative stop changes the SDK pause wait predicate before notifying; a task entering its wait after the notification must observe the changed predicate instead of sleeping indefinitely.
A stop can also land while a Worker is inside a host import, for example while a sibling thread follows its exit-retirement marker into `kernel_exit` during process exit. The Worker's address-space accessor treats the replica's cleared run word as that stop and unwinds the Worker, as the native checkpoint does, instead of reading the stopped address space. Import failure classification counts that unwind as retirement. A replica whose serial, generation or root names another image is still a protocol fault.

The SDK translator emits a checkpoint at each source function entry and loop
header. A direct call just after one of those checkpoints can use a private
copy of a short integer-only leaf that needs no second checkpoint. The
translator limits the combined caller and leaf work to 16 units, counting
scalar operations, the call, its parameters and results, and leaf local
initialization. Control-flow joins, other calls, memory effects, and potentially
trapping instructions end the proof. Exported and indirect entries still reach
the original checked function, and every loop header still polls. When the
translator redirects any calls, its report includes an `elidedEntryPolls` count.

A source loop loads the replica's checkpoint word and calls the full
checkpoint when the word is zero. Rust clears it to request a pause or a
copy-on-write grace, or to retire execution, always after publishing the
request or stop itself. It restores the idle value for a resumed, live
replica after clearing the old wait predicate. A task restores it after
clearing a grace request, then rechecks its run words and request, so a
stop or request published before the clear is still seen (see
[grace after a copy](#grace-after-a-copy)). Function entries still perform
the full check. The word occupies previously zeroed replica storage.
Execution barrier 2 names this protocol. An executable whose checkpoint
would park on a grace request declares barrier 1, and the kernel and host
refuse it.

Grouped completion authority also belongs to the actual `ProcessTable`. It retains the exact task/channel/request, full-width result, prepared signal and native observation identity. Rust consumes flags and grants dispatch, publication, stop holds, interruption, discard and the terminal unwind selected by actual thread exit, process exit or exec commit. Native Promise settlement grants no publication or reuse permission. A completion holds physical controls independently of native pins until Rust accepts its final acknowledgement; physical release prunes idle metadata without a later host callback. Ordinary signal dequeue and direct host transfer publication cannot bypass this owner for grouped tasks.

Rust preflights all destination words before writing a signal record or publishing a result. Consecutive words on the same virtual page reuse the private-frame translation for that synchronous operation. Publication validates the entire locked SDK wait queue, records the first matching waiter, then writes the result and wakes that waiter. An unlinked node stays allocated until its waiting task returns.

The kernel Worker holds one physical atomic-word view per group backing. The view covers a prefix of the shared memory. When Rust requests a word beyond it, the adapter checks the current extent and refreshes the view. Per-process translation and exact native-wait pins still follow the current mapping and the Rust-issued receipt. See the [grouped completion and desktop measurements](measurements/2026-11-26-grouped-syscall-desktop-latency.md).

For a grouped process launch, the kernel Worker can send the compiled WebAssembly module it already holds for the exact, privately owned executable bytes. The process Worker accepts this optional value through the prepared launch channel and still validates the artifact, including its imports, group layout and absence of a start section, before instantiating it. A cache miss compiles the bytes in the new Worker. Pthreads continue to prepare their thread-entry variant. [Firefox launch measurements](measurements/2026-11-26-grouped-process-module.md)

The actual Rust root, fork, exec and pthread owners select execution transactions and cancellation. Rust also selects Worker containment before reference disposal and orders pthread retirement against whole-image retirement. Image retirement joins existing pthread retirements before selecting transport detachment. A later pthread retirement joins that exact image retirement. For natural pthread exit, the host starts retirement from the logical `SYS_EXIT` notification and waits for the exact Worker stop observation. An accepted Node native join or sealed constructor absence already satisfies containment; a browser terminal fence still requires the requested platform termination. References and physical frames remain charged until their distinct acknowledgements and native waits settle.

Group shutdown seals admission and selects current members in the actual Rust `ProcessTable`, using normal signal delivery. Native creator draining starts after that stop request, so a pending or stopped launch cannot hold the shutdown open indefinitely. A constructed root awaiting readiness or backing delivery receives exact scalar-only cancellation and must return a real terminal fence. An already completed native retirement can satisfy its late acknowledgement. TypeScript retains genuine platform objects, native observations and pending platform operations. Existing IPC, fork serialization, dynamic loading, graphics presentation and build/lazy-loading helpers remain in their normal layers unless this feature placed group policy there. Moving ordinary algorithms to Rust is not a requirement of this feature.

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

Each root, fork, exec and pthread admission reserves its completion-channel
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
`threadAttach: 2`, `cooperativeStop: 3`, `executionBarrier: 2` and
`orderedWaitQueue: 2`, `kernelGrowth: 1` and `kernelCopyOnWrite: 1`. The
required function namespace `kandelo.memory-group-growth.v1` exports
`__kandelo_memory_group_grow_v1(i32) -> i32`: an unsigned page delta returns
the old virtual page count or -1 on allocation refusal. The required namespace
`kandelo.memory-group-cow.v1` exports
`__kandelo_memory_group_break_cow_v1(i32) -> i32`: a virtual address on a
copy-on-write page returns the physical address of a private frame or -1 on
refusal. A grouped artifact without either exact import is rejected. These
identities come from `crates/program-abi/src/program_extensions.rs` and the
normal SDK translator; readers must validate them, rather than infer
compatibility from a report title.
Program ABI 56, host adapter 61, kernel group protocol 1 and mapping-description
protocol 6 are separately versioned contracts.

The historical research candidate was called **format4**. That label is not the
normal SDK's executable version or memory namespace. The integrated implementation
re-expresses the prototype's pointer translation and lifecycle behavior through
the supported SDK and kernel contracts. Matching a prototype label does not
prove semantic parity: actual memory-operation, pthread/wait, fork/exec/exit and
desktop tests provide that evidence. No artifact is restamped or admitted merely
to match the historical name.

## Executables and process lifecycle

The actual root, fork, exec and pthread owners grant native construction and
launch delivery after checking the exact execution and pending default signals.
A stopped operation stays pending in Rust. TypeScript retains native objects
and executes each granted effect in the same kernel-entry transaction; grouped
starts never enter the ordinary host deferred-constructor registry.

Root, fork, exec and pthread effects use the same host Worker object for
scalar-only preparation, readiness observation and memory delivery. The
readiness observer matches the exact expectation sent to the Worker. A memory
delivery requires a started backing Worker on that same deferred handle and
fails if the handle has retired. Reference disposal cancels any pending
readiness observation. Rust still selects the sequencing and failure path of
each operation, including fork replay and old-image exec retirement.

The launch transport carries scalar identity and the backing envelope. The
kernel Worker uses the registered image's translated address-space view for
syscall and device access. Each guest Worker constructs its own view upon
receiving the envelope. The session reads a process's PID and replica handle
from its Worker owner.

Exec readiness and memory delivery are separate kernel-selected effects. While
handoff is pending, the actual exec owner retains a replacement's normal or
signal exit status and selects exact stop, native join, reference detachment
and physical retirement before publication. After successful handoff, the normal
process-stop owner handles later exit. A constructed Worker awaiting launch
receives an exact scalar-only cancellation and returns its real terminal fence
without guest memory. Readiness requires the exact host adapter version before
memory delivery, so an older Worker cannot claim this cancellation contract.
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
independent child state: fork copies them, or, in a group created with the
copy-on-write attribute, parent and child share each untouched private frame
and each side gets its own frame at its first store (see
[copy-on-write fork](#copy-on-write-fork)). Shared mappings keep their backing
identity and live visibility. Each task has a 64-byte control record and its
own translation scratch and initialization state. Threads share their
process's virtual root.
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
Kernel exit status cannot become visible before the required execution stop.
Page reuse requires exact execution-generation quiescence and release of every
remaining alias/object/snapshot owner. Quarantine is containment, not successful
reclamation. A stopped image with an unexposed exec preparation retains both
owners until Rust cancellation succeeds; allocator contention delays deactivation
and retirement. A live predecessor cannot use that cleanup path. Existing
ordinary-pthread gaps, including asynchronous cancellation and robust mutexes, are not silently broadened by this preview.

Logical growth and host control allocations serialize with the same mapping
publication rules. Missing pages below a logical high-water mark still need
mapping and initialization. Reused payload, scratch and control storage must
not expose a predecessor's bytes. Sustained growth and release must not consume
physical capacity monotonically when the released pages are reusable.

## Copy-on-write fork

In a group created with the copy-on-write attribute
(`kandelo-memgroup --copy-on-write`, `copyOnWrite: true` from a host, or
`MEMGROUP_COPY_ON_WRITE` through the extension), a fork shares the parent's
untouched private memory with the child instead of copying it. Without the
attribute, which is the default, fork copies every private frame of the
paused parent into new child frames, as an ordinary fork does. A forking
server whose workers touch little of their private memory, such as a
grouped `php-fpm` master, pays for that whole copy on every fork; with the
attribute a page is copied only when one side first stores to it. The
saving and the cost of each break are not yet measured.

The attribute is off by default because copying fails where POSIX expects:
a group short of memory refuses `fork` with `ENOMEM`. With sharing, the
same shortage surfaces later, at a write, and a syscall that has already
consumed its input can lose it (see the boundaries below). Programs see the
same memory either way, and they are translated the same way, so one build
runs in both kinds of group. The rest of this section applies to groups
with the attribute.

Only fork creates this sharing. `vfork` borrows the parent's memory until
exec and stays outside the grouped preview. Ordinary fork outside a group
still copies the parent's whole memory (see [fork](architecture.md#fork)).
`MAP_PRIVATE` file mappings are filled into the caller's own frames at
`mmap` time. Shared mappings stay shared. `experimentalMemoryGroup` stays
opt-in.

### Page-table entries and custody

A page-table entry is `frame << 16 | flags`. Bits 0 and 1 are the read and
write rights. Bit 2 (`0x4`) marks a copy-on-write frame. Bits 3 to 15 stay
reserved, and every validator rejects them. Reads translate through the
frame bits alone, so a copy-on-write page reads in place. `mprotect` changes
bits 0 and 1 and keeps bit 2.

At fork, each shared private frame leaves the parent's payload and enters
kernel custody. `cow_shares` in the Rust storage owner, indexed by physical
page, counts the images whose table names the frame with bit 2. An image
counts once, however many of its virtual pages alias the frame. Zero means
the frame is not copy-on-write. Custody owns the frame, not any one image,
so the parent can write first or exit first without stranding the child's
bytes or freeing the frame twice. Custody is exclusive: a frame is either in
one image's payload with no marked entry, or in custody with every entry
that names it marked. Fork and the break report anything else as corruption
(`EIO`). Forking a page that is already copy-on-write adds one share.
The owner also counts the frames in custody. While that count is zero, no
entry in the group carries bit 2, so no copy-out into the group can meet a
copy-on-write page.

Only a process whose image can hold a copy-on-write page pays for breaking
one. The kernel decides once per syscall frame, with one lookup, whether the
frame's process has a grouped image whose group has frames in custody. If
not, which is always the case for an ordinary process and for a grouped one
that has not forked or whose children have released their shares, the frame
copies out through its own host exactly as it did before copy-on-write
existed. The answer cannot go stale inside the frame: the frame holds the
memory groups mutably for as long as it copies out, so no fork can alias a
frame meanwhile, and its own breaks only release shares. The kernel Worker
likewise writes an ordinary process's memory directly and installs a break
callback only for a grouped image.

### Breaking an alias

A store, a read-modify-write, an atomic wait or a notify on a page with
bit 2 first breaks the alias. A wait breaks whatever the page's rights, so
a waiter sleeps on the frame its own image will write. Loads never break.
Under the image's root growth lock, the kernel:

- with other sharers, charges a new frame from the pool fork uses and
  copies the page into it;
- as the sole sharer, takes the frame from custody in place, without
  allocating, and sets the count to zero.

Either way it rewrites every entry of the writer's table that names the
frame. Each entry keeps its own rights and loses bit 2, so aliases inside
one process never diverge. The copy, or the taken frame, joins the writer's
payload. The kernel never rewrites another running image's table: the last
remaining sharer keeps bit 2 and takes the frame on its own next store.
After a copy, the writer's share of the old frame drops at once or after a
grace epoch, as the next section describes.

### Grace after a copy

The break parks none of the writer's threads. Another thread of the
writing process may have translated an address through the old entry just
before the rewrite, and it uses that translation for the whole access it
made it for. A load reads one value, but a contiguous bulk copy (`vm_copy`,
behind `memcpy` and `memmove`) translates its source span once and copies
every byte of it from there. If the writer's share dropped at once, the
other sharer could take the old frame in place and write to it, or the
frame could be freed and reused by another process, and that access would
read those bytes.

So after a copy the writer keeps its share of the old frame, still counted
in custody, until each of its other threads has been somewhere it holds no
translation. Until then another sharer's store sees two shares and copies
too, instead of taking the frame in place, and the frame is not freed.
Writes were never at risk: a store, wait or notify never translates through
a marked entry.

The kernel drops the share at once when no other thread of the writer can
hold such a translation: the writer has one thread, or each other thread is
parked for a pause the image is under or is blocked in the group's wait
queue, which includes a thread blocked in a syscall. The thread whose guest
store asked for the break is exempt: it waits for the answer and translates
again afterwards. A kernel-side break has no requesting thread, so in a
one-thread process it is exempt only when that thread is blocked.

Otherwise the kernel records the share with a grace epoch and asks each
running thread for it. A grace request is the replica's request word with
bit 31 set, from the counter pause epochs use. The SDK checkpoint, at the
next function entry or loop header, acknowledges it like a pause, then
clears it, restores the idle word and runs on. It does not park. A later
acknowledgement of either kind covers an earlier grace. The kernel
publishes a stop or request before it clears the idle word, and a thread
rechecks both after restoring it, so restoring idle cannot hide either.

Nothing wakes the kernel when the last thread acknowledges. Deferred shares
settle before every break, private growth and mapping allocation, after an
image resumes from a pause, and when the image retires, whose threads are
then all stopped. A pause that ends before a thread parked clears the
request it would have acknowledged, so resuming asks that thread again. A
thread that is being stopped cannot acknowledge, so the share waits for its
release. A guest break or private growth that finds no free frame while a
pending grace would free one is retried, as a busy root lock is.

A sibling thread's mapping change (`mmap`, `munmap`, `mprotect`, `mremap`
or `brk`) can stay staged across kernel entries while its image is paused,
for example while a file mapping is populated. A kernel copy-out to
another thread of that image, blocked in a syscall, may then need a break.
The break proceeds. The staged change keeps a snapshot of the table and
its planned table; the break rewrites the entries that name the broken
frame in both, as it rewrites the table, and the change no longer drops
that frame's share when it finishes. Publication still matches the table,
and cancel or rollback keeps the break. Once a change is published it
holds the root lock until it finishes or rolls back within its own kernel
entry.

A refused break changes no entry and no count, and returns any frame it
charged, so neither image sees a byte change. `ENOMEM` means no frame is
free. `EAGAIN` means the root lock is held: another kernel change to the
table is in progress, such as a mapping being published. `EFAULT` means
the page is unmapped or `PROT_NONE`. A write-only page breaks like any
other: the kernel copies its bytes whatever the guest's rights. Only an
entry that cannot be put back after a failed table store poisons the
storage owner. Corrupt custody (`EIO`) contains the breaking image, as
private growth does, and a kernel copy-out that meets it fails with `EIO`.

### Dropping shares

Each image that stops naming a copy-on-write frame drops its one share. A
count that reaches zero returns the frame to the pool. A share a break
deferred drops when its grace passes, or when its image retires.

- Exit and exec replacement retire the image. Retirement drops its shares
  in the same pool transaction that returns its own pages, so a busy pool
  changes nothing.
- `munmap`, `MAP_FIXED` replacement, a shrinking `mremap` and a lowered
  break drop shares when the mapping finishes. A frame whose count reaches
  zero goes back through the normal reclamation of removed pages.
- Cancelling an unpublished fork child drops its shares. When this fork
  first aliased a frame and only the still-paused parent shares it, the
  parent gets the frame back exactly as before the fork.

`mprotect` and a moving `mremap` still name the frame, so they drop nothing.
Releasing a pthread slot leaves the slot mapped for reuse and drops nothing.
Containment removes no entry: an exposed contained image drops its shares
when it retires, and an unexposed one keeps every charge, as before.
`VmRSS` counts a copy-on-write page in each image that names it (see
[per-process resident bytes](#per-process-resident-bytes)).

### Pages fork still copies

Some private pages are watched through their physical address. If fork
shared one, a later break would move one side to a new frame and leave the
watcher on the old one. Fork therefore copies these pages into the child,
and the parent keeps its frame without bit 2:

- every parent task's completion channel, including the forking task's
  channel, which becomes the child's mailbox;
- the forking task's fork-save page, directly below its channel: the
  child's process Worker reads the fork continuation anchor there and resets
  its copied dynamic-loader lock words before it has a break transport;
- every page holding a native wait pin;
- every page holding a guest wait-queue node.

So completion delivery, child mailbox setup and pinned waits never meet a
copy-on-write page, and the completion path never allocates. Those paths
still refuse such a page with `EFAULT`. A fork that is not given every
parent task's channel fails with `EINVAL` before it allocates. A new
pthread's slot pages are broken before the kernel initializes them.

A shared-object frame (anonymous `MAP_SHARED`, memfd, tmpfs objects and
graphics buffers) never gains bit 2 and never enters custody. Fork keeps its
single identity, and a write stays visible to every image that maps it.
Bit 2 on a shared-object frame is corruption (`EIO`).

### Who breaks

Every writer into grouped memory breaks first:

- Translated guest code calls the
  [`kandelo.memory-group-cow.v1` import](program-extensions.md#shared-memory-execution-private-growth-and-copy-on-write).
  The kernel serves it as request 608 on the task's own channel. A paused
  image retries; a refusal traps.
- Host code in a process Worker, such as the loader and fork replay, breaks
  through the host access helper's `private` (`kandelo.host-memory.v3`),
  which sends request 608 on that Worker's own channel.
- The kernel Worker, writing between kernel entries, calls the
  `kernel_memory_group_break_cow(pid, address)` export. A completion with
  several outputs breaks them all before it writes the first, so a refused
  break leaves no partial completion.
- A Rust copy-out inside a kernel entry cannot re-enter the kernel. The
  kernel frame that borrows the target process splits the `ProcessTable` to
  also borrow its memory groups, and, when the image can hold a
  copy-on-write page, wraps its host in
  `runtime_core::copy_out::CopyOutHost`. Its `proc_write_bytes` breaks each
  page as it is written. So only bytes actually written are broken,
  including outputs found through pointers inside a request, such as iovecs
  and DRM arrays. Wait status, `epoll_wait`, `getrandom`,
  `read`/`readv`/`recvmsg`, System V IPC, `mq_receive`, `F_GETLK`,
  `MADV_DONTNEED`, DRM and `SIOCGIFCONF` ioctls and futex condition
  sequences all copy out this way.

Kernel-side breaks take no pause gate. A parent break while the parent is
paused for fork keeps the counts consistent; a cancelled child then frees
its share instead of restoring the parent. If a kernel copy-out reaches an
unbroken alias, the kernel Worker reports a `copy-on-write` host diagnostic
and the syscall fails with `EFAULT`.

### Syscall channel invariant

Request 608 travels on the caller's own syscall channel. A store that needs
a break may therefore happen only while that channel carries nothing. Any
runtime's syscall glue must keep three windows before it can run grouped:

1. Before the `CH_PENDING` store, while it writes the request header and
   arguments, it stores only channel words, which fork never shares. A break
   here would overwrite the header.
2. From the `CH_PENDING` store through the `CH_IDLE` reset, it stores
   nothing except that reset. The kernel owns the channel, so a break would
   need a busy channel. The process Worker refuses it, and the process
   fails.
3. After the `CH_IDLE` reset, while it copies out data words and reads the
   signal record, a break may send request 608. That request carries flags
   0, the kernel marks it `REQUEST_FLAG_DEFER_SIGNAL_DELIVERY`, and its
   publication writes neither the signal record nor `CH_DATA`. The prior
   completion survives.

libc's `__do_syscall_impl` keeps all three. Its
[JavaScriptCore safepoint workaround](../tests/runtime-workarounds/JSC-BLOCKED-WAIT-GC-STARVATION/entry.md)
keeps the host's answer in a local during the wait and stores the shared
bound only after the reset. `host/test/channel-syscall-pending-window.test.ts`
checks windows 1 and 2 in the glue the SDK links, for wasm32 and wasm64:
window 1 from the first request header store, and that the deferred bound
store still follows the reset. The Go
runtime port does not keep window 2 yet: its wait loop stores
`kandeloHeapSafepointBound` while a request is pending. Go programs are not
built as grouped alternatives today and must fix this first.

### Known boundaries

- **Out of memory after input is consumed.** A kernel copy-out breaks at
  write time. A refused break (`ENOMEM`) therefore arrives after the syscall
  has consumed its input: pipe bytes, `epoll_wait` events, a child's wait
  event or a System V message. This happens only when the group's frame
  pool is exhausted. A bad output pointer already loses input the same way,
  with `EFAULT`.
- **Frames waiting for grace.** A frame whose last share waits for a grace
  epoch is not free yet. A guest break or private growth that needs it is
  retried until it is. A kernel copy-out, a kernel-side break and a mapping
  cannot wait, and fail with `ENOMEM` if the pool has no other frame. The
  share waits for every running thread of the writer to reach a checkpoint;
  a thread stuck in a long host call without one holds it longer.
- **Old grouped artifacts.** An artifact without `kernelCopyOnWrite: 1` and
  the break import cannot break an alias, and one with `executionBarrier: 1`
  would park on a grace request. Admission refuses both, and they must be
  rebuilt through the normal SDK. There is no eager-copy fallback.

Host adapter 60 adds request 608, the `kernel_memory_group_break_cow`
export and host-memory v3 (see
[ABI versioning](abi-versioning.md#host-adapter-60-kernel-broken-grouped-copy-on-write)).
Program ABI 56 is unchanged.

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
can close it (`pthread_dlopen_serves_every_thread`). A grouped child
forked from a pthread runs on that thread's channel (the kernel's fork
layout), whose save page holds none of the dynamic loader's control words
(archive head, writer lock, staged-load owner, generation fence). When the
kernel copies the child's memory it also copies those words, in the
child's memory, from below the process main channel's save buffer to below
the child's (`Storage::adopt_fork_loader_control`, at the fork's copy
phase), so the child's Worker finds the loaded modules to replay and the
host only transports the launch; the ordinary child keeps the main channel
and needs no copy. The word offsets are `process_memory::DLOPEN_*` in
`crates/shared`, generated for the host loader. A C++ side module
with a catch handler links its own unwinder, because the Wasm unwinder's
landing-pad context is thread-local and wasm-ld cannot relocate TLS
against another module. PostgreSQL and Apache are later
consumers, not prerequisites for the desktop milestone.

## Desktop-first opt-in

`BrowserKernel` and `NodeKernelHost` provision one machine budget,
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
requests a new snapshot through `KernelHost.getKernelState()`; it creates no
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
output and status. Failed fork setup first seals the exact never-started
Worker or requests cooperative stop and joins its terminal proof. Published
image metadata, channel observers and physical pages retire before the
allocated Process is removed or the parent's failure returns. A stop timeout
retains uncertain storage; it does not authorize reuse. The regression rejects
16 setups before registration and after actual replay, verifies no waitable
child or allocation leak, then performs a successful fork.

Both embedding hosts also support initial grouped `spawnFromVfs` and compatible
`posix_spawn` children of grouped parents. The kernel decides the backend of
the exact retained target before initial commit, from the root's exec memory
group or the parent's group. It reserves no task/image at that decision:
commit advances the generation and makes the decision again, then launch
reserves that committed generation before publishing a Worker. A pending
spawn child additionally proves its exact parent and that parent's group.
An ordinary launch keeps its existing checks. Committed path and spawn executables retain
their descriptor, inode and credentials instead of attaching an anonymous copy.
Group backing allocation remains lazy until a compatible executable launches.

Real SDK Node/browser regressions exercise path launch, fork, pthreads,
permission refusal, a grouped build launched with no group, and executable
identity in spawned
children. Dedicated kernel-Worker regressions additionally inject 16 initial
registration refusals before and after registration, then prove budget and
physical-image restoration before a successful fork. An uncertain constructor
failure stays fatal and charged; stopped and concurrently destroyed initial
launches retire through their exact receipts. These pass on Node and all three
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
LÖVE, grouped time over ordinary time: The translator, C helper and Rust kernel share the same copy-on-write bit. A byte store at the end of a shared page breaks only that page. The following page keeps its permissions.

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
the extent whose frame is still in the image's private payload, in
copy-on-write custody or in an attached shared object, also in KiB. Kandelo
pages are 65536 bytes, so both values are multiples of 64. The same snapshot
supplies both lines. Re-open the file for
a newer snapshot; procfs still freezes content at open.

Each virtual page counts, including two aliases of one frame. Threads of one
process share that process total, including a thread stack while that mapping
exists. A private fork has its own table. A page
fork copied, or a copy-on-write page both tables still name, counts in both
address spaces, as Linux counts a shared page in each process that maps it.
Fork leaves the parent's total unchanged, and a later private allocation in
one does not move the other. An exec generation counts only its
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

Root launch retains an actual `ProcessTable` operation through publication,
Worker binding, process registration, import connection and constructor scheduling.
The kernel publishes the task and physical descriptor itself and issues each
platform effect in order, including readiness and launch-message delivery.
A job-control-stopped constructor keeps its operation
until its exact start or cancellation observation arrives. Setup failure requests
sealed absence and normal reference/image retirement; an uncertain constructor
keeps its resources charged and contains the disposable kernel. Already accepted
absence from concurrent teardown is reused by Rust rather than requested again.
Fork, session shutdown and grouped delayed-result authority also reside in the actual kernel owners described here.

Grouped fork replay uses a kernel-owned word in the existing 64-byte task
control record. Its blocking wait is a normal stateless Rust SDK primitive.
The actual fork operation retains native effect sequence IDs, chooses startup,
replay commit, cancellation, stop/join and reference-detachment progression, and
ignores late native completions without granting the next effect. Native waits
can be cancelled while outstanding. A cancellation that arrives before the
first native effect is entered keeps the launch until its queued callback
settles: the native driver's next poll, or its entry of the effect it already
polled, answers the native cancellation and disposal effects and then the failed
fork effect and its errno, as a later cancellation does, never the refusal used
for an unknown operation; its setup-failure report then joins the kernel's
cleanup. Before any child Worker effect, Rust clears
the child's copied syscall mailbox using the actual caller's kernel-owned
channel/control slot, preserving the parent and surrounding continuation bytes.
Exact task liveness distinguishes process exit from a stopped parent without
waiting for host storage teardown. Memory-free Worker readiness checks the
kernel replay protocol before the shared backing is sent.
A committed child cannot be rolled back by
a later parent exit. Generic native setup failures report `EIO`; an explicitly
reported resource exhaustion remains `ENOMEM`. Constructor uncertainty retains
custody and contains the kernel. Native and real SDK Node/browser checks cover
this fork path. Kernel-selected group shutdown and SDK private-growth allocation
are implemented. The current validation receipt distinguishes the tested candidate from later source integration.

The actual kernel thread record retains its creator and grouped entry recipe.
The mapping operation emits the complete pthread control/bootstrap layout;
grouped channel attachments carry identity rather than a second host recipe.
Before native channel attachment, Rust consumes a one-shot binding grant for
that operation's exact task and selected offset. Missing, duplicate or mismatched
grants fail before native registration; binding cannot be acknowledged early.
Fork derives its continuation and caller mailbox from those retained records.
A thread-born process leader keeps its thread bootstrap role for subsequent
forks; exec clears the outgoing recipe.

Grouped clone enters the retained Rust operation before allocating a TID. The
ordinary direct clone entry refuses grouped callers, and the former separate
thread-preparation wire entry is unsupported. Rust chooses native object setup,
reference binding, connection, scalar-only preparation, readiness observation,
runtime listeners and guest-memory delivery. Issuing memory delivery commits
creation; a later child exit or parent death cannot roll it back. Parent stop
holds the result until continue, while parent exit or a pending fatal exit
suppresses publication without undoing the committed child or parent-TID word.

Before delivery, cancellation retains each entered native observation until its
actual settlement. A timeout permits another observation; it is not settlement.
The kernel can stop an undelivered task because no native Worker was authorized
to receive its memory. This does not fabricate Worker absence or a native join.
Rust still requires containment, exact reference disposal and control reclamation.
Uncertain construction or delivery quarantines the image and retains its charges.
The host holds objects and executes the exact requested effects; it no longer
selects grouped clone startup, rollback or failed-clone reclamation. Grouped delayed syscall-result publication and session shutdown use the same actual kernel owners. Ordinary host integration remains in TypeScript.
