# Kernel-driven memory groups: several per machine, launched from the terminal

Date: 2026-12-09. Status: implemented as one PR to `develop`. [Changes made while building](#changes-made-while-building) lists where the implementation differs from the text below; the current reference is [shared memory groups](../shared-memory-groups.md#creating-joining-and-ending-groups).

Base: `develop` at `1cba30739`.

## Goal

A user in a Kandelo terminal creates a memory group and starts a program in it:

```sh
kandelo-memgroup --new -- sway                  # a new anonymous group
kandelo-memgroup --new --name build --memory 128M -- make -j4
kandelo-memgroup -n desktop -- foot             # join an existing group
kandelo-memgroup --list
```

A machine may have several groups. The kernel creates them and decides who is a member. The embedder provisions only the machine's total group budget, the way a VM is given its RAM size.

## What exists today

| Piece | Today | Where |
|---|---|---|
| Group ledger | Supports several groups: `configure(pages, maximum_groups)`, `create(limits)`, `seal`, `remove_empty`. A group has limits and counts, no name, owner or attributes. | `crates/runtime-core/src/memory_group.rs` |
| Who creates a group | The host. `GroupedSessionRuntime.ensureGroup` calls `configureMemoryGroups(maximumPages, 1)` and `createMemoryGroup` once, lazily. | `host/src/grouped-session-runtime.ts` |
| Who creates the backing | The host decides when (`ensureBacking`, at the first grouped launch). Rust then issues the resource with `host_group_memory_create(resource, initial, maximum)`. | `host/src/kernel-worker.ts` `createMemoryGroupBacking`, `host/src/kernel.ts` |
| Who picks the group for a launch | The host. Initial launch passes `groupedSession.initialPathGroup()` and the caller's `executionBackend`. Spawn reads `this.processes.get(parentPid)?.grouped?.receipt.group`. Exec reads `registration.grouped`. | `host/src/kernel-worker.ts` `launchInitialPath`, `#launchPreparedSpawn`, `#launchPreparedExec`; `host/src/execution-backend.ts` |
| How the grouped build is found | The host hashes the ordinary executable, opens `/usr/libexec/kandelo/memory-group/<sha256>/program.wasm`, and Rust verifies the variant's recorded source digest, ABI and layout before binding it. | `host/src/shared-memory-program.ts`, `crates/runtime-core/src/exec_target/prepared_image.rs` |
| Transitions | Fresh process into the group (root launch), grouped exec within its group, grouped fork, grouped pthread, grouped parent's `posix_spawn` child. An ordinary process cannot exec into a group. A grouped process cannot exec an ordinary program: a missing variant fails with `ENOEXEC` before commit. | `crates/runtime-core/src/grouped_exec.rs`, `process_table.rs` |
| Who asks for a group | Image metadata (`runtime.executionBackend` in ten shell profiles), the session library (`machine-display.ts`, `image-activities.ts`, `demo-dock-action.ts`) and the app (`experimentalMemoryGroup: { maximumPages: 8192 }` in `live-setup.ts`). | see [Migration](#7-migration) |
| kgpu | Records name backing offsets, not groups. The GPU worker is given `soleGroupMemory()` and goes down when there is not exactly one backing. | `host/src/kgpu/kgpu-host.ts`, `crates/shared/src/kgpu.rs` |

So three decisions sit in TypeScript today: when a group and its backing come to exist, which group a launch targets, and whether a launch must be grouped. The host-runtime contract says to move a policy decision into Rust before extending it. This plan moves all three.

## Prior art

| System | Create | Enter | Naming and lifetime | Limits and delegation |
|---|---|---|---|---|
| Linux namespaces | `unshare`, `clone` flags | `setns(fd)`, then exec (`nsenter`). For a PID namespace `setns` changes only `pid_for_children`: the caller never moves, its children do. | Anonymous. Alive while it has members or an open `/proc/<pid>/ns/*` descriptor. `ip netns` names one by bind-mounting that file. | None of its own. |
| SELinux exec context | — | `setexeccon()` writes `/proc/self/attr/exec`: a per-task attribute that applies at the next exec and is then cleared. `runcon` is `setexeccon` plus `execvp`. | — | Policy decides who may transition. |
| cgroup v2 | `mkdir` in cgroupfs | Write a PID to `cgroup.procs` (moves a running process), or `clone3(CLONE_INTO_CGROUP, cgroup_fd)` at creation. | Named by path. Lives until `rmdir`, which fails while it has members. | Limit files, changeable at any time. Delegation by directory ownership. `cgroup.kill`. |
| FreeBSD jails | `jail(2)` with parameters | `jail_attach(jid)` then exec (`jexec`). | Named by jid or name. Persists while it has processes, or with `persist`. | `rctl` rules. Only the host's root may attach. |
| illumos projects and tasks | `settaskid` creates a task in a project | `newtask -p project cmd`. | Projects are named in `/etc/project`. A task lives while it has processes. | Resource controls on the project. Membership in `/etc/project` says who may join. |

What fits Kandelo:

- **Membership follows the exec, not the caller.** A memory group is a property of an execution image: its Wasm instance imports the group's physical memory. A running image cannot move. That is the PID-namespace and SELinux shape (set an attribute on yourself, the next image gets it), not the cgroup `cgroup.procs` shape.
- **A descriptor is the handle.** Namespaces and `CLONE_INTO_CGROUP` both name the target by descriptor. A descriptor gives lifetime (alive while open), delegation (pass it over a socket), and anonymous groups with no extra machinery.
- **Limits are fixed at creation.** cgroup limits can change later. A group's memory budget cannot: the `WebAssembly.Memory` maximum is declared when the backing is constructed, and WebKit charges it at that moment. So attributes are creation parameters, as jail parameters are, not writable files.
- **Ownership-based permission.** cgroup v2 delegates by owner and mode. Guest credentials already exist in the kernel, so a group gets an owner and a mode, and the default is owner-only.

## Design

### 1. Guest interface

Both, with a clear split: **control through a small program extension that returns descriptors; discovery and inspection through read-only procfs.**

**Why an extension and not base syscalls.** The supported ABI-56 base program surface is frozen. New kernel services since then (`kandelo.klog.v1`, `kandelo.kgpu.v2`) are required imports that the process Worker forwards as a kernel-host request on the caller's own channel, so no base syscall number, descriptor or digest changes ([program extensions](../program-extensions.md)). Memory groups are a Kandelo extension to POSIX, so they belong there too. Only a program that links the interface imports it.

**Why not a control filesystem alone.** A cgroupfs-style tree (`mkdir`, then write limit files) was considered and rejected as the control path:

- Creation would not be atomic with its attributes. A group's memory is reserved against the machine total when it is created, so a `mkdir`-then-configure protocol needs a visible half-configured state and a rule for who may finish configuring it.
- It forces a name and an explicit `rmdir` on every group. `--new -- sway` wants an anonymous group that disappears with its last member.
- "Set the group for my next exec" is an attribute of the caller, not of the group. Linux exposes its equivalents as a syscall (`setns`) or a per-task file (`/proc/self/attr/exec`), not as a write to the target's directory.
- Kandelo's procfs and sysfs are read-only snapshots today. Writable control files, `mkdir` and `rmdir` in a synthetic filesystem would be a new class of VFS behavior, larger than four operations on one import.

**The extension.** Module `kandelo.memgroup.v1`, function `__kandelo_memgroup_v1(arg: pointer, size: i32, op: i32) -> i32`, the same `(pointer, i32, i32)` shape as the other extensions, forwarded as a new extension request (607 is the next free number on `develop`; 604 is never reused). Each operation takes one versioned `repr(C)` record. A negative return is a negated errno.

| Op | Argument | Result |
|---|---|---|
| `CREATE` | Attributes: memory budget in bytes, process quota, task quota, flags (`GPU`), mode, optional name, descriptor flags (`CLOEXEC`) | A group descriptor with every right. `EEXIST` for a live name, `ENOMEM` when the machine total or the group count would be exceeded, `EINVAL` for a bad attribute, `EPERM` per [permissions](#3-permissions-and-ownership). |
| `OPEN` | Name or id, requested rights, descriptor flags | A group descriptor carrying the granted rights. `ENOENT`, `EACCES`. |
| `SET_EXEC` | A group descriptor, or -1 to clear | Sets the caller's exec group. `EACCES` if the descriptor lacks the join right, `EBUSY` if the caller's current image is in a different group (see [exec](#2-exec-semantics)). |
| `STAT` | A group descriptor, or -1 for the caller's own image | A fixed record: id, name, owner, mode, attributes, live counts and state. |
| `KILL` | A group descriptor with the admin right | Seals the group and sends `SIGKILL` to every member, as `cgroup.kill` does. This is the existing `stop_next_memory_group_member` shutdown, reachable by a guest. |

The descriptor is a new open-file-description type (like a pidfd or memfd). It supports `close`, `dup`, `fcntl(F_GETFD/F_SETFD)`, inheritance across fork and exec subject to `FD_CLOEXEC`, `fstat` (owner, mode), and `SCM_RIGHTS`. `read`, `write`, `mmap` and `lseek` fail with `EINVAL`. Passing a descriptor passes its rights: that is the delegation mechanism, and the documentation must say so.

A C header `<kandelo/memgroup.h>` and the Rust binding are generated by `cargo xtask program-extensions` from `crates/program-abi/src/program_extensions.rs`, as `<kandelo/kgpu_v2.h>` is.

**Naming.** A group always has a kernel-minted numeric id (`MemoryGroupId`, already monotonic and never reused within a machine). A name is optional, unique among live groups, at most 31 bytes of `[A-Za-z0-9._-]`. Names exist so two unrelated terminals can agree on a group (`-n desktop`); descriptors cover every other case.

**Discovery and inspection (procfs, read-only).** `/proc/kandelo/` already holds Kandelo-specific state (`writeback_losses`, `fs_memory`), so the view goes there rather than in sysfs, which is a static device tree for udev walkers.

| Path | Content |
|---|---|
| `/proc/kandelo/memgroups/machine` | Machine total and reserved group memory in bytes, live groups, maximum groups, default group memory in bytes. |
| `/proc/kandelo/memgroups/<id>/status` | Name, owner uid and gid, mode, attributes, state (`open`, `sealed`, `draining`), admission counts (processes, tasks, images, quarantined, backing owners) and backing counters in bytes (budget, allocated, shared, extent, high-water, device-pinned). The same values `getMemoryGroupUsage` copies. |
| `/proc/kandelo/memgroups/<id>/procs` | One member PID per line. Readable with the read right. |
| `/proc/<pid>/memgroup` | `image: <id> <name>` or `image: none`, and `exec: <id>` or `exec: none`. Same visibility rules as the other `/proc/<pid>` files. |

`status` is readable by any process, as `/proc/<pid>/status` is: it holds budgets and counts, not memory. Like the rest of procfs, content is frozen at `open`. Allocator contention reads as `EAGAIN`, never as zeros.

**Lifetime.** A group is alive while any of these hold: a member image (including one still retiring or quarantined), an open descriptor, a process whose exec group names it, or a backing owner (a shared object or graphics buffer that outlived its mappers). When the last of the first three goes, Rust seals the group and frees its name. When the last backing owner also goes, Rust drops the storage (`host_group_memory_drop`), removes the ledger entry and returns its reservation to the machine total. A sealed group that still has backing owners shows as `draining` and keeps its reservation, because the memory really is still held. Nothing is destroyed on request while members run; `KILL` asks them to stop and lets the same rule finish the job. A quarantined task (a Worker whose stop could not be proven) keeps its group charged, as today.

To keep a named group with no members, something holds its descriptor. `kandelo-memgroup` creates with `CLOEXEC`, so the launched program does not pin its own group by accident.

### 2. Exec semantics

**The attribute.** Each process has an **exec memory group**: empty, or a reference to a group. `SET_EXEC` sets it. It is:

- applied by the next successful exec of that process, and then cleared;
- kept after a failed exec;
- inherited by `fork`, and by a `posix_spawn` child, which is therefore created in the group (`posix_spawn` is fork plus exec, and Kandelo's non-forking `SYS_SPAWN` must not observe differently);
- per process, not per thread: any thread's exec replaces the whole process.

After the exec the process is a member because its image is, and today's rules carry on unchanged: forks, spawns and execs of a member stay in the member's group. A running image never moves.

**One Rust decision for every launch.** A single function in `runtime-core` answers, for a process and its retained exec target, which backend the new image uses:

1. Target group, and how it was chosen. **Requested:** the process's exec memory group, if set. **Inherited:** otherwise the group of its current image, or for a spawn child the parent's. Otherwise none.
2. No target group: ordinary rules, unchanged. A bare grouped artifact is still refused.
3. A target group: look for the grouped build. If the target already is one (a direct launch of a translated artifact, as the SDK probes do), it is used. Otherwise the variant at `/usr/libexec/kandelo/memory-group/<sha256 of the ordinary executable>/program.wasm` is bound.
   - Found: the image runs in the target group.
   - Not found, group **requested**: `ENOEXEC`. Membership was the request.
   - Not found, group **inherited**: the image runs ordinary and is not a member. Membership does not continue through a program that has no grouped build. The host may keep proposing that address from its digest cache, since hashing bytes the kernel attests is a pure function, and Rust keeps verifying the variant's recorded source digest, ABI and layout against the retained source. What moves is the decision to look for a variant, for which group, and what happens when there is none.
4. Admission, when the image runs in a group: the group must be accepting, within its process and task quotas, and able to reserve the image. A `#!` script resolves to its interpreter first, as now, and the decision applies to the interpreter.

`launchInitialPath`, `#launchPreparedSpawn` and `#launchPreparedExec` stop computing a group and ask this function. `execution-backend.ts` and the `initialGroup`/`requestedBackend` parameters go away.

**Transitions.**

| From | To | Status |
|---|---|---|
| Fresh process (root launch, spawn child) | Group G | Exists (root control). The group now comes from Rust. |
| Image in G | G | Exists (grouped exec control). |
| Ordinary image | Group G | **New: the join exec.** Rust reserves the image in G for the next generation and its physical storage before commit, as `prepare_grouped_exec` does for a member, so a refusal leaves the old image running. After commit the old ordinary generation retires through the existing generation ledger and the new image starts through root control with the executable already committed, which is the path an initial grouped launch already takes. |
| Image in G | Ordinary | **New, and only for a program with no grouped build.** See below. There is no way to ask to leave a group in this plan. |
| Image in G1 | G2 | Not in this plan. `SET_EXEC` by a member naming a different group refuses with `EBUSY`, so the failure arrives when the caller asks, not as a confusing exec error later. |

**Errors an exec into a group can return** (a join, or a member's exec of a grouped program), all before commit, with the caller's image intact:

| Condition | errno |
|---|---|
| A join whose target has no grouped build (including a wasm64 target), or any stale or mismatched grouped artifact | `ENOEXEC` |
| Group sealed or gone | `EBUSY` |
| Process or task quota reached | `EAGAIN` |
| Memory budget, kernel metadata or the host's `WebAssembly.Memory` constructor refused | `ENOMEM` |

**A member runs a program with no grouped build.** A member's plain `exec` or `posix_spawn` of such a program succeeds, and the program runs ordinary, outside the group. Today this fails with `ENOEXEC`. Only 22 of the 385 registry packages ship a grouped build (counted on `develop`, 2026-12-09), so a shell inside a group could otherwise run almost nothing. The caller asked to run the program, not to run it in the group, and the kernel state stays accurate: `/proc/<pid>/memgroup` reports `image: none`.

- **`exec` by a member.** Rust prepares the ordinary image before commit, so a refusal leaves the grouped image running. After commit the grouped generation retires through the group ledger, as it does when a member execs a grouped program, and the new image starts through the ordinary exec path. The group's process and task counts drop, and the lifetime rule applies if it was the last member.
- **`posix_spawn` by a member.** The child is created as an ordinary process. The parent stays a member. A `fork` child is always a member, because it is a copy of a grouped image, and the rule applies at its `exec`. The two paths must be indistinguishable to the program.
- **It is one-way.** The ordinary process's own children are ordinary, including programs that do have a grouped build, because an ordinary parent's children are ordinary. To start a program in the group from there, the process joins explicitly (`kandelo-memgroup -n desktop -- prog`), subject to the group's permissions.
- **What the process keeps and loses.** It keeps its PID, parent, descriptors, pipes, signals, session and terminal, which all live in the kernel. It can no longer map another member's shared buffers or use kgpu, and a descriptor it still holds for a group-backed shared object must refuse `mmap`, as a cross-group mapping is refused. What an ordinary process gets from that `mmap` today is not yet checked; stage 5 checks and tests it.
- **Only a missing grouped build does this.** A grouped build that exists but is stale or mismatched is `ENOEXEC`, because a bad artifact must fail loudly. A group that is at its quota or budget is `EAGAIN` or `ENOMEM`, and a sealed group is `EBUSY`. None of these fall back to ordinary: which backend a program gets must not depend on how full the group is.
- **An explicit join still requires the build.** `kandelo-memgroup -n desktop -- prog` for a program with no grouped build fails with `ENOEXEC`. The utility prints which program lacks one and that its package must declare a `shared_memory_from` output.
- **Trust.** A program with no grouped build never gains access to members' memory. A program with one, started by a member, does, as today.

**Set-ID targets.** Today a set-user-ID program started in the group gains its credentials while other members can read and write its memory. With owner-based joining that is a privilege path: a user's process and a set-user-ID root program in the same group. Recommended rule: an exec whose new image is grouped ignores set-ID bits, as Linux does for a traced process and on a `nosuid` mount. `AT_SECURE` stays clear and credentials do not change. This is a behavior change for grouped set-ID programs and is listed as a decision. A member that execs a set-ID program with no grouped build runs it ordinary, so the bits apply as they do for any ordinary exec.

### 3. Permissions and ownership

A group has an owner uid, an owner gid and a mode, set at creation from the creator's effective uid and gid. The default mode is `0700`.

| Right | Bit | Allows |
|---|---|---|
| Join | `x` | `SET_EXEC` with a descriptor carrying it. "Execute into." |
| Read | `r` | `procs`, and `STAT` through a descriptor. |
| Admin | `w` | `KILL`. |

- **Check at open.** `OPEN` checks the requested rights against owner, group and other bits with the caller's effective uid, effective gid and supplementary groups, exactly as a file open does. Effective uid 0 passes. The descriptor then carries those rights. `CREATE` returns all of them. `SET_EXEC` checks the descriptor, not the caller, so a passed descriptor works: that is deliberate delegation.
- **Default: same owner only.** With mode `0700` only the owner's processes and uid 0 can open by name. A creator can pass `--mode 0710` to admit a Unix group.
- **Who may create.** Any process, bounded by the machine total and the machine's group count. An unprivileged flood is bounded by those two numbers, and creation fails with `ENOMEM` when either is exhausted. See the decision on whether to restrict creation further.
- **Who may set limits.** Nobody after creation; attributes are immutable.
- **Who may destroy.** Nobody directly. `KILL` needs the admin right; removal follows from the lifetime rule.
- **What the gate does and does not give.** The check happens when a process joins. Members can read and write each other's memory from then on, whatever their uids become: a root member that drops to another user stays a member. The trust statement in `docs/shared-memory-groups.md` and the kgpu security model stay true and must say this.

Guest processes run as uid 0 by default, so on a default machine every process can join every group. The model becomes meaningful on machines that run real users, which is also when it matters.

### 4. Budgets

- **Sizes are bytes at every interface.** A person or a program states and reads group memory in bytes: the `CREATE` record, `STAT`, procfs, the embedder option and the host's usage snapshot. The utility accepts `K`, `M` and `G` suffixes, powers of 1024, as `truncate`, `dd` and systemd's `MemoryMax=` do. The engine's allocation unit does not appear in any of them, so the interface stays the same on an engine with a different unit.
- **Rounding.** The kernel rounds a requested size up to its allocation granule (64 KiB on the WebAssembly hosts) and charges the rounded size. `STAT` and `status` report the size actually reserved, so a caller can see the rounding. Zero and a size that overflows are `EINVAL`. Rust keeps its ledger in granules internally, and the `host_group_memory_create` import keeps passing the engine's unit, because that is the engine boundary.
- **The embedder provisions one number.** `experimentalMemoryGroup: { maximumPages }` is replaced by `memoryGroups: { totalBytes, maximumGroups }` on `BrowserKernel` and `NodeKernelHost`. Its default comes from the runtime memory profile, where the other budgets live: two new fields in `RuntimeMemoryProfile` (`host/src/runtime-memory-profile.ts`), counted by `declaredMachineReservationBytes`. The host passes them to `kernel_memory_group_configure` once at boot. Proposed starting values, to be measured before they are fixed: desktop 1 GiB and 8 groups; constrained 256 MiB and 2 groups.
- **Each group reserves its whole budget at creation.** `MemoryGroups::create` already charges a group's maximum against the configured total and refuses with `ENOMEM`. That stays the single admission point. A request is never clamped: asking for more than is free fails and `machine` shows what is free.
- **Budgets are explicit and small.** `CREATE` requires a memory budget. The utility's `--memory` default is a fixed kernel constant shown in `machine` (proposed 64 MiB), not "whatever is left".
- **The backing stays lazy, and Rust decides when.** Creating a group constructs nothing. Rust creates the storage, and so asks the host for the `WebAssembly.Memory`, inside the first admission into that group. `ensureGroup` and `ensureBacking` are deleted.
- **WebKit.** JavaScriptCore charges the declared maximum when the Memory is constructed, and the existing workaround ([`JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN`](../../tests/runtime-workarounds/JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN/entry.md)) provisions the whole extent up front. So on WebKit a group's first launch commits its full budget. The host reports "this engine needs the extent provisioned at construction" as a platform fact at configure time, and Rust chooses how much to provision at construction from it. A constructor `RangeError` already becomes `ENOMEM` and now reaches the exec that caused it.
- **Returning a budget.** Rust returns a removed group's reservation to the total after the storage drop and every Worker's reference disposal have been acknowledged. The engine reclaims the old Memory when it collects it, which the host cannot observe. A new group created immediately afterwards can therefore still be refused by the constructor on WebKit, as `ENOMEM`. That boundary is documented, not hidden.
- **Process address-space limits are unchanged.** A grouped image's virtual maximum still comes from its artifact and the per-process profile.

### 5. kgpu

Sequence it. In this plan kgpu serves **one explicitly chosen group**; several backings come later.

- `GPU` is a group attribute set at creation (`kandelo-memgroup --new --gpu`). At most one live group may hold it; a second `CREATE` with `GPU` fails with `EBUSY`. kgpu contexts, KMS dumb buffers and buffer-object mappings are served only to members of that group. A program in another group, or in none, gets the driver's existing one diagnostic and `ENODEV`.
- The choice is explicit, not "whichever group draws first", so it does not depend on start order.
- The host stops guessing: `soleGroupMemory()` is replaced by the resource the kernel names for the GPU group, and the GPU worker starts with that Memory. When the GPU group is removed, the device resets and the GPU worker drops the Memory before Rust returns the reservation.
- Why not several backings now: submission records name backing offsets only (`crates/shared/src/kgpu.rs`), so that needs a `KGPU_PROTOCOL_VERSION` change, a per-backing map in the GPU worker, and a retirement fence per backing. It also buys little yet, because a compositor and its clients must share one group anyway: cross-group shared mappings are refused, so `wl_shm` and PRIME buffers cannot cross.
- Why not wait for copy-in: the planned kernel copy-in path for GL programs outside any group removes the trust requirement and is the better answer for "a GL program in an ordinary terminal". It is separate, larger work and does not block this plan. Both follow-ups stay listed under kgpu's known gaps.

The kgpu security model text changes from "a machine has one memory group" to "GL programs share the machine's GPU group, and its owner and mode decide who may join".

### 6. Inspection

- `getMemoryGroupUsage()` returns one copied record per live group (id, name, owner, mode, attributes, state, then today's `admission` and `backing` sections, with sizes in bytes), or an empty list. It still creates nothing and still rejects with `EAGAIN` under allocator contention. This is a breaking change to a host API that only tests and the Inspector use.
- Internals → Config → Kernel shows `kandelo.memory_group.machine.*` and `kandelo.memory_group.<id>.admission.*` / `.backing.*`.
- `devicePinnedFrames` is reported for the GPU group.
- The procfs view in [section 1](#1-guest-interface) is rendered by Rust from the same ledger, so the guest view and the host view cannot disagree.
- `/proc/<pid>/status` `VmRSS`/`VmSize` are unchanged.

### 7. Migration

- **The utility.** `kandelo-memgroup` is a Rust program in a new registry package, installed in the shell image. It has a `shared_memory_from` output, so a member's shell can run it (`--list`, or joining its own group).
- **One creator, others join by name.** The command that starts a computer's display program creates the named group with its attributes (`kandelo-memgroup --new --name display --memory … --gpu -- sway`). Dock actions, Activities and later terminals join by name (`kandelo-memgroup -n display -- foot`). A join that names a group that does not exist fails with `ENOENT`. There is no separate group-definition file.
- **Profiles.** `runtime.executionBackend` is removed from `source-rootfs-shell-demo.json` and `source-rootfs-shell-demo-profiles.json` and from `images/vfs/scripts/shell-demo-contract.ts`. Each profile's `init.shellCommand` calls the utility, for example `kandelo-memgroup --new --name display --memory … --gpu -- /usr/bin/ffplay …`. The shell that runs the command stays ordinary, as terminals on a `kms` computer are today.
- **Session library.** `machine-display.ts`, `image-activities.ts`, `demo-dock-action.ts`, `demo-config.ts` and `kernel-host.ts` in `web-libs/kandelo-session` lose `ExecutionBackend`. Activities, dock actions and `kandelo-page-terminal --display=kms` requests that today add `executionBackend: "memory-group"` wrap their command with the utility instead.
- **App.** `live-setup.ts` drops `experimentalMemoryGroup` and `applyMachineTerminalBackend`'s host check. The machine budget comes from the memory profile.
- **Host launch API.** `executionBackend` is removed from `spawn`/`spawnFromVfs` and both kernel protocols. About 25 host tests and specs use it, and the SDK probes launch translated artifacts as bytes, where there is no image to hold the utility. They need a way to say "start this root in a group". Proposed: a root-launch attribute, `memoryGroup: { create: attributes } | { name }`, that the host relays to the same Rust create/open/set-exec operations with the launch's credentials, the way `uid` and `cwd` are launch attributes. It carries no policy and is not accepted from image metadata or URLs. This is a decision.
- **Parity.** Every change above is in code shared by both hosts (`kernel-worker.ts`, `grouped-session-runtime.ts`, the session library) or is made symmetrically in `node-kernel-worker-entry.ts` and `browser-kernel-worker-entry.ts`. Each stage's tests run on Node and in the three browsers.

### 8. ABI

- **Program ABI: no bump.** `ABI_VERSION` stays 56 and every program-surface section stays byte-identical. The new interface is a required import that only programs linking it carry, plus read-only procfs paths. Existing programs and existing grouped artifacts stay valid; the memory-group layout (v3) and the translator do not change.
- **Program extensions: additive.** `kandelo.memgroup.v1` is added to `abi/program-extensions.json`, the generated host constants, the SDK linker allowance and the sysroot header. It must also be in the grouped Workers' supported set.
- **Kernel-host: `HOST_ADAPTER_VERSION`.** Kernel-host changes are: extension request 607 and its descriptor; the group attribute and snapshot records; `kernel_memory_group_configure` gaining the platform-fact flags; a launch-decision export replacing the `group` parameters of `kernel_initial_group_exec_target_admit` and `kernel_group_exec_target_bind_image`; group enumeration for inspection and shutdown; the GPU group's resource; and removal of the host-called `kernel_memory_group_create`, `_seal` and `_remove`.
- **One bump.** The work lands as one PR, so there is one `HOST_ADAPTER_VERSION` bump and no `ABI_VERSION` bump.
- **Rebuilds to state in the PRs.** A new sysroot header and linker allowance change SDK inputs, so the PR re-keys packages built against the sysroot. No program becomes invalid.

## What remains a host responsibility, and why

| Host keeps | Why it cannot be Rust |
|---|---|
| Constructing and dropping each backing's `WebAssembly.Memory` when the kernel issues or drops the resource, and reporting a constructor failure | It is an engine object. Rust names the resource, its initial and maximum size, and the moment. |
| Constructing, starting, terminating and joining Workers, and reporting their exact start, stop and exit facts | Engine objects and platform events. Rust selects every effect and consumes every fact, as it does now. |
| Reporting platform facts at boot: the machine's total group memory and group count, whether the engine needs a provisioned extent, whether termination proves quiescence | Only the embedder knows its budget and only the adapter knows its engine. |
| Moving bytes: the variant file's content, and the digest it proposes for the content address | Byte transport and a platform hash primitive. Rust verifies the result. |
| The GPU worker's lifecycle, and handing it the Memory the kernel names | Engine objects. Rust owns which group the device serves. |
| Copying inspection snapshots to the embedder | Transport. Rust renders the values. |
| Relaying a root launch's group attribute (if approved) | The first process of a machine has no guest parent to run the utility. |

The host no longer decides when a group exists, how many there are, which one a launch targets, whether a launch must be grouped, who may join, or when a group ends.

## Stages

The work is one PR to `develop`. The stages below are its ordered commits, so it can be reviewed and bisected stage by stage. Each stage keeps its Rust units and host tests; the browser, conformance and product validation runs against the final state. Validation runs through `scripts/dev-shell.sh`. "Grouped SDK probes" means `host/vitest.grouped-sdk.config.ts` on Node and `apps/browser-demos/playwright.grouped-sdk.config.ts` on Chromium, Firefox and WebKit, with `WASM_POSIX_RESOLUTION_POLICY=source-only-v1`.

### Stage 1: group attributes, names and lifetime (Rust only)

- **Change.** `memory_group.rs`: a group gains name, owner uid/gid, mode, flags (`GPU`), descriptor and exec-reference counts, and a state (`open`, `sealed`, `draining`); a name index; automatic seal and removal under the lifetime rule; machine counters for `machine`. The host-called `create` keeps today's behavior by passing `GPU`, so nothing observable changes yet.
- **Tests.** Rust units: attribute validation, including size rounding, zero and overflow; duplicate names; a name freed at seal and reusable; removal only after members, descriptors, exec references and backing owners are gone; reservation returned exactly once; quarantine keeps the group; two groups with different limits side by side.
- **Validation.** `cargo test -p runtime-core --lib`, `scripts/check-abi-version.sh` (expect no snapshot change), the grouped SDK probes on Node to confirm the legacy path is unchanged.

### Stage 2: the guest control surface and the procfs view

- **Change.** `crates/program-abi/src/program_extensions.rs` declares `kandelo.memgroup.v1`; `crates/shared` gains request 607, its descriptor and the attribute, stat and snapshot records; a new `runtime-core` module implements `CREATE`, `OPEN`, `SET_EXEC`, `STAT` and `KILL` with the permission checks; `ofd.rs`/`fd.rs` gain the descriptor type; `procfs.rs` gains the four paths; `host/src/program-extensions.ts`, `worker-main.ts` and the grouped Worker runtime forward the import on both hosts. `HOST_ADAPTER_VERSION` bump; `docs/program-extensions.md`, `docs/abi-versioning.md`.
- **Tests.** Rust units for each operation and errno, permission matrices over uid, gid, supplementary groups and mode, descriptor inheritance, `SCM_RIGHTS` transfer of rights, close releasing the group. Real-kernel host tests (alongside `host/test/group-memory-kernel.test.ts`): a C fixture creates, opens by name, stats and kills through the real import on an ordinary process; a host with no support refuses the program at admission. procfs content read from a guest. Node and all three browsers.
- **Validation.** Rust units; `scripts/check-abi-version.sh update`, then the resolver bundle scripts; `cargo xtask program-extensions --check`; the new host tests; `./run.sh test browser-memory` (new descriptor type and procfs touch lifecycle accounting).

### Stage 3: Rust decides the backend for existing transitions (no behavior change)

- **Change.** The launch-decision function in `runtime-core`, exported from `crates/kernel/src/wasm_api.rs`. `launchInitialPath`, `#launchPreparedSpawn` and `#launchPreparedExec` call it and stop reading the host's registration or options. Rust creates the storage at the first admission; `ensureGroup`/`ensureBacking` are removed and `GroupedSessionRuntime` keys its state by the group the kernel names. Shutdown stops every group Rust lists. The legacy host-created group remains the only group.
- **Tests.** Rust units for the decision table. Existing real-kernel and grouped-session host tests pass unchanged, which is the point. A new test proves the host cannot pick a group: a stale or forged group id in a launch is ignored.
- **Validation.** Rust units; host vitest for the grouped files; all grouped SDK probes on Node and the three browsers; `./run.sh test browser-memory`; libc-test, Open POSIX and Sortix on Node, because ordinary exec and spawn now pass through the decision; `process-lifecycle` and `spawn-scratch` benchmarks before and after on Node and browser, with the claim bounded to those two suites.

### Stage 4: the join exec, the exec group attribute and several groups

- **Change.** `Process` gains the exec memory group, inherited by fork and spawn and cleared by a successful exec. `SET_EXEC` goes live. The ordinary-to-group exec transition (reserve before commit, retire the ordinary generation, start through root control) in `grouped_exec.rs`, `exec_control.rs` and both worker entries' exec paths. The set-ID rule. Several live groups with separate backings.
- **Tests.** Rust units: inheritance and clearing; every refusal leaves the caller running with its exec group intact; quotas and budgets per group; no cross-group attachment. Real-kernel host tests: an ordinary process joins and runs; a multithreaded ordinary caller joins; exec failure after `SET_EXEC` returns to the caller; 16 injected refusals before and after commit restore both ledgers, as the existing fork regression does. New grouped SDK probes (C, built through the normal SDK): join by descriptor; join by name; a spawn child of a parent with an exec group; two groups with independent memory, where a write in one is not visible in the other and a shared mapping across them is refused; set-ID target in a group; `ENOEXEC` for an explicit join of a program with no grouped build. Each on Node and the three browsers.
- **Validation.** As stage 3, plus `./run.sh test browser-memory` with two groups created and destroyed repeatedly, since this stage adds and removes shared Memories during a machine's life.

### Stage 5: a member runs a program with no grouped build

- **Change.** The launch decision returns "ordinary, not a member" for an inherited group and a target with no grouped build. `grouped_exec.rs` and `exec_control.rs` gain the grouped-to-ordinary exec transition: the ordinary image is prepared before commit, and the grouped generation retires through the group ledger after it. A member's `posix_spawn` child with no grouped build is created ordinary. Both worker entries' exec and spawn paths follow the kernel's answer. Docs: `docs/shared-memory-groups.md` ("Authority and admission", "Ordinary shell image integration"), which today say a missing alternative fails before commit.
- **Tests.** Rust units for the decision table: inherited with a build, inherited without, requested without, stale artifact, quota and budget refusals with no fallback, sealed group. Real-kernel host tests: a member execs an ordinary-only program and it runs with the same PID, parent, descriptors and pipe ends; the group's counts drop and its old image retires; the last member doing this empties and removes the group; a multithreaded member execs out; a spawn child is ordinary while the parent stays a member; injected refusals before commit leave the grouped image running and both ledgers unchanged. New grouped SDK probes on Node and the three browsers: `fork` then `exec` and `posix_spawn` of an ordinary-only program from a member, with a pipe back to the parent and `waitpid`; the ordinary process's own child is ordinary even when it has a grouped build; `mmap` of a group-backed shared object from the ordinary process is refused; `/proc/<pid>/memgroup` shows `image: none`.
- **Validation.** Rust units; host vitest; the grouped SDK probes on Node and the three browsers; `./run.sh test browser-memory`, because images now retire from a group by a new route; libc-test, Open POSIX and Sortix on Node, because `exec` and `posix_spawn` results change for members.

### Stage 6: the `kandelo-memgroup` utility

- **Change.** The Rust utility package with its grouped output and manual page; `docs-site` guide page.
- **Tests.** Package tests for argument parsing, including size suffixes. Guest tests in a partial shell image on Node and the three browsers: `--new -- prog`, `-n name -- prog`, `--list`, `--kill`, the refusal messages, and a shell started in a group running a program with no grouped build.
- **Validation.** `./run.sh partial shell kandelo-memgroup bash coreutils grep` (announce the image and packages first), the guest tests, and a manual `./run.sh browser --partial` session.

### Stage 7: the GPU group

- **Change.** `dri/kgpu` and the DRM dumb-buffer and mapping paths check the caller's group against the group holding `GPU`. `kernel.ts` and `kgpu-host.ts` replace `soleGroupMemory()` with the kernel-named resource. Docs: the kgpu security model and known gaps in `docs/architecture.md`.
- **Tests.** Rust units for the attribute's exclusivity and the refusals. `host/test/kgpu-host.test.ts`, `kgpu-demos.test.ts`, `old-gl-refusal.test.ts` extended with a second, non-GPU group whose GL program is refused while the GPU group keeps drawing; removal of the GPU group resets the device and a new GPU group draws. `kgpu-*.spec.ts` in the three browsers.
- **Validation.** Those tests, the graphics CTS guest run, `./run.sh test browser-memory`.

### Stage 8: migration and inspection

- **Change.** Everything under [Migration](#7-migration): profiles, the shell-demo contract, the session library, `live-setup.ts`, the memory profile fields, removal of `executionBackend` and `experimentalMemoryGroup` from both hosts and protocols, removal of `execution-backend.ts` and the legacy exports, and the per-group `getMemoryGroupUsage` and Internals counters. Docs: `docs/shared-memory-groups.md` ("Purpose and trust", "Authority and admission", "Ordinary shell image integration", "Desktop-first opt-in"), `docs/architecture.md`, `docs/browser-support.md`, `docs-site/guide/vfs-images.md`, `docs/future-improvements.md`.
- **Tests.** The roughly 25 host tests and specs that pass `executionBackend` move to the root-launch attribute or to the utility. `host/test/memory-group-usage.test.ts` and the session library tests cover the list form. `tests/package-system/source-rootfs-shell-bridge.test.ts` covers the profile contract.
- **Validation.** Full builds, because this changes canonical images: `./run.sh setup --all`, the shell image, then host vitest, the grouped SDK probes, `playwright.shell-shared-desktop.config.ts` on the three browsers, `playwright.canonical-shared-desktop.config.ts` on Chromium, `./run.sh test browser-memory`, and a manual `./run.sh browser` pass over a Sway desktop, a `kms` demo and an ordinary terminal typing `kandelo-memgroup`.

### Later, not in this plan

- An explicit way to leave a group, and moving between groups at exec.
- Several kgpu backings (per-record backing in the kgpu protocol), and kernel copy-in for GL programs outside a group.
- `fchmod`/`fchown` on a group descriptor, `poll` for "group became empty", per-user creation limits.

## Decisions taken in review

1. **Interface shape.** A `kandelo.memgroup.v1` extension returning descriptors for control, plus read-only `/proc/kandelo/memgroups/` keyed by group id for discovery.
2. **Exec group semantics.** One-shot: applied by the next successful exec, then cleared; inherited by fork and spawn.
3. **No grouped build.** A member's plain `exec` or `posix_spawn` of such a program runs it ordinary, outside the group. An explicit join fails with `ENOEXEC`. There is no explicit way to leave a group yet.
4. **Set-ID programs in a group.** Set-ID bits are ignored when the new image is grouped.
5. **Who may create.** Any user, bounded by the machine total and group count.
6. **Sizes.** Bytes at every interface; the engine's allocation unit is not exposed.
7. **Budget numbers.** Machine totals of 1 GiB and 8 groups (desktop), 256 MiB and 2 groups (constrained), and a default of 64 MiB per group. These are starting points to measure on WebKit, not measured values.
8. **kgpu.** One explicit, exclusive GPU group now; several backings and copy-in later.
9. **Root-launch attribute on the host API.** A relay (`memoryGroup: { create } | { name }`) for host-launched roots and byte launches, used by tests and SDK probes and refused from image metadata.
10. **Group definitions.** None. One command creates a named group and the others join by name.
11. **Delivery.** One PR, one `HOST_ADAPTER_VERSION` bump.

## Changes made while building

The sections above are the design as reviewed. The implementation differs in these ways.

1. **Create-or-join is one kernel operation.** `CREATE` takes a `MEMGROUP_JOIN_EXISTING` option (`kandelo-memgroup -n NAME --create ...`): if a live group has the name, the caller joins it with the rights its mode grants, and otherwise the group is created. This replaces "one creator, others join by name" (decision 10). A computer's command, a dock action and an Activity can each be the first to need the display group, and the group ends when its last member exits, so a fixed creator would leave the others failing with `ENOENT` and a guest-side "open, else create" would race. A plain join (`-n NAME`) still fails with `ENOENT`.
2. **Profiles declare their group; the user's shell runs the utility.** A profile's `init.shellCommand` is unchanged. Its runtime block declares `memoryGroup: { name, memory, gpu }` in place of `executionBackend`, and the session library writes each grouped launch to a terminal's shell as `kandelo-memgroup --name NAME --create --memory SIZE [--gpu] -- ...`. Every terminal is an ordinary login shell: the computer's command is that line behind `exec`, and an Activity, a dock action or a `--display=kms` request is that line around `/bin/sh -c 'COMMAND'`. The declaration is launch parameters in the image's existing demo metadata, not a group definition the kernel reads: nothing creates a group until a launch runs the utility.
3. **kgpu refusal and the GPU group's end.** A member of a group without the GPU gets `EOPNOTSUPP`, the answer a process outside every group already gets, not `ENODEV`, which means the machine has no renderer. When the GPU group ends the device is not reset as after a fault: the kernel detaches it from the GPU worker and holds a restart until a group has the GPU again (`kernel_kgpu_reset` answers -3, and the host parks). The handoff is not reported to the embedder and not counted against the restart limit, and a context created in between waits for the new worker.
4. **Constrained budget.** The constrained profile's total is 512 MiB, not 256 MiB, so the 512 MiB desktop group the app requested before this change still fits there. Both totals remain starting values to measure.
5. **Usage records are in bytes.** `getMemoryGroupUsage()` returns one record per live group, and every size in it is bytes (`maximumBytes`, `allocatedBytes`, `sharedBytes`, `physicalExtentBytes`, `highWaterBytes`, `devicePinnedBytes`), as at the guest interface, in procfs, in the utility and in the launch attribute. The kernel worker converts the ledger's granule counts before the record leaves it. `devicePinnedBytes` is still the machine-wide amount, repeated in each record.
6. **A host cannot create a group for itself.** The exports with which a host made, sealed and removed a group and its backing (`kernel_memory_group_configure`, `_create`, `_seal`, `_remove`, `_storage_create`, `_storage_drop`, `_storage_sweep`) and the `CentralizedKernelWorker` methods over them are removed. SDK probes and fixtures that drive a kernel worker directly have the kernel create the group for a process, as the launch attribute does, and the kernel ends it by the lifetime rule.
7. **Ended groups are reclaimed at the next create.** Besides the background lifetime pass, `CREATE` runs the pass first, so a name, the budget and the GPU attribute of a group whose last member has just exited are free for the group being created.
8. **The utility is in the base root filesystem.** A partial shell image is the base plus named packages, so a shell-only package would leave partial images listing KMS profiles they cannot launch. A computer whose boot profile declares no group uses the one group the image's profiles agree on for KMS Activities and `--display=kms` terminals.
9. **The display group belongs to the logged-in user.** The session writes its grouped launches to a terminal after `login` has changed user, so the user's shell runs `kandelo-memgroup` and that user creates and owns the shipped display group, with mode `0700`. They can join it by name from any of their terminals; the dock and `kandelo-page-terminal --display=kms` do the same thing for them. Whether profiles should declare a mode is open.
10. **Internals counters.** Internals shows `kandelo.memory_group.count` and one `kandelo.memory_group.<id>.admission.*` / `.backing.*` block per live group.
11. **Manual page.** `kandelo-memgroup-docs` generates `kandelo-memgroup(1)` from what the utility prints for `--help` and `--version` inside Kandelo, as `kandelo-exchange-docs` does for its commands. The shell image carries it and `man-index` indexes it.

