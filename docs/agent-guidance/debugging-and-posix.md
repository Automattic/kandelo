# Debugging And POSIX Contract

## Debugging

Fix the platform failure, not the presentation of the failure. A bug is not
understood until the failing path has been traced to its real layer: user
program, package artifact, VFS image, SDK/libc glue, syscall semantics, kernel
state, host runtime, Node/browser adapter, service worker, or UI.

Generic symptoms are not root causes. Treat messages like `Segmentation fault`,
`Maximum call stack size exceeded`, hung panes, missing binaries, silent worker
exits, blocked `waitpid`, or empty browser output as entry points for
investigation. Before editing behavior, identify what operation failed, which
process issued it, which syscall or host operation carried it, and where the
expected state diverged from actual state.

Prefer evidence from the normal runtime path: package resolver output, VFS
image contents, browser console/page errors, service-worker request failures,
worker exit/crash messages, syscall traces, kernel process/fd/VFS state, and
minimized C or package-level repros. A test that only asserts final UI text is
weak evidence unless the bug is actually in UI rendering.

Do not special-case outputs, preset buttons, wrapper scripts, terminal
transcripts, package launchers, or demo state to hide a platform defect. A demo
may adapt presentation to product requirements, but it must not become an
alternate implementation of runtime behavior.

Standard triage shape:

1. Reproduce through the normal path.
2. Identify the failing layer.
3. Reduce to the smallest platform behavior that is wrong.
4. Fix shared behavior at the lowest correct layer.
5. Validate both the original user-visible symptom and the lower-level
   contract.
6. Report what was run and what was not run.

## Kernel export binding

`crates/kernel/src/wasm_api.rs` is the binding between host exports and the
kernel. It decodes arguments, calls the subsystem that owns the decision, and
encodes that answer onto the export's wire. It does not decide POSIX or
process policy.

Put the decision in the subsystem that already owns the state. A blocked-call
retry belongs in `blocked_retry`. How a parked call responds to signals belongs
in `wait_park`. Signal delivery and process state transitions belong in the
signal and process subsystems. A syscall result belongs in `syscalls`. The
export may translate a subsystem answer into the wire format that export can
carry, including a case where the wire cannot represent the answer. It must
not invent a second rule for the same state.

A comment in the binding that says why the wire is shaped that way is
appropriate. A branch that chooses `EBUSY`, `EINTR`, or "keep the call
blocked" by reading process or park state is the subsystem's branch, with a
test next to that state.

## Runtime Defects Versus Kandelo Defects

Kandelo runs on browser engines, Node.js and Bun, and is built with LLVM,
wasm-ld, wasm-opt and Rust. When a failure seems to come from one of them,
assume first that it is Kandelo's, and rule that out before writing that a
runtime is wrong:

- Check syscall semantics: a wrong return value, a missed wakeup, or a wait
  that should not block can look like an engine hang.
- Check host lifetime and ownership: a worker, `WebAssembly.Memory`,
  `SharedArrayBuffer`, pending `Atomics.waitAsync`, or audio node that the
  host still references looks like an engine leak.
- Check ABI drift and stale artifacts: rebuild programs, packages and VFS
  images through the normal path before blaming the runtime.
- A failure on one engine only is a clue, not proof. Kandelo may rely on
  behavior the specification leaves open.

Then reproduce the defect without Kandelo, in the smallest page or script
that does what Kandelo does. Only a standalone reproduction that reports
its own verdict lets an entry be called confirmed; anything less is a
suspected runtime defect, and docs, comments and PRs must say "suspected".
A workaround for such a defect gets a registry entry and a tagged comment
at each site. `tests/runtime-workarounds/README.md` is the guide: statuses,
the tag form, reproduction rules, and the `check`/`run`/`list` commands.
Agents never file, comment on, or vote on upstream trackers unless the
entry has `reports = "agents-allowed"` with a named channel.

## POSIX And Process

Kandelo presents an OS contract to user programs. Syscalls, libc glue, process
lifecycle, file descriptors, signals, memory, devices, and VFS behavior must be
implemented as platform behavior, not accommodations for a particular package.

Start from POSIX semantics. POSIX conformance is the north star. Matching
other Unix systems is valuable, but secondary: when multiple designs are
equivalent for POSIX correctness, internal integrity, maintainability, and
performance, prefer the behavior Unix systems share, such as macOS, Linux and
the BSDs. Where they differ, choose on the merits and record which systems
you compared. An interface that originated on one system (`epoll`,
`eventfd`, DRM, `/proc`) follows the system it came from; name that system as
the interface's origin ("Linux's DRM"), not as Kandelo's model. Preserve
documented errno values, blocking behavior, inheritance rules, atomicity
guarantees, ownership, permissions, and observable state. If Kandelo
intentionally diverges, document the divergence in `docs/posix-status.md` or
the relevant architecture doc.

A POSIX gap should stay visible as a platform gap until it is implemented. Do
not convert an unsupported or partially supported API into silent success just
because that lets a package continue. Stubs must be honest: return the correct
failure mode for unsupported behavior unless the API's correct compatibility
behavior is a no-op.

A caught signal waits for its thread's next syscall. A program whose own
Ctrl-C, `alarm()` or timer handler does not run while it computes has met
that boundary, not a package defect: see the introduction to
[Signals in `posix-status.md`](../posix-status.md#signals). Report it and
leave the program alone. Do not add a `sleep(0)`, a polling syscall or a
package-specific interrupt hook to make the signal arrive. The fix belongs
in the SDK's signal safepoints, so that it reaches every program.

Process state is authoritative. `fork`, `exec`, `posix_spawn`, `clone`, `exit`,
`waitpid`, process groups, sessions, credentials, CWD, umask, rlimits, signal
dispositions, fd tables, OFDs, locks, sockets, PTYs, memory layout, and
zombie/reaping state must remain coherent across transitions.

The Rust `ProcessTable` is the sole PID/TID authority. Its one monotonic task-ID
sequence allocates top-level process, fork, spawn, and clone identities; host
code and callbacks may only consume those assigned IDs and attach worker state.
Do not add a host allocator, caller-selected identity, collision-retry loop, or
watermark API. PID 1 remains the kernel-created synthetic init
reservation, outside the user task sequence that starts at 100.
Keep this boundary compile-enforced inside Rust: production process and thread
construction must consume the opaque allocation token minted by `ProcessTable`,
identity fields and thread membership must remain read-only elsewhere, and raw
caller-selected constructors may exist only as `cfg(test)` fixtures. Fork-state
deserialization must populate a process whose identity was already allocated;
it must not accept or construct a child PID independently.
Host-transported caller TIDs must be validated against the parent process's live
kernel task records before fork, spawn, clone, or exact-thread signaling; they
identify existing state and never delegate allocation authority. An unknown,
exited, or
cross-process exact-thread target must fail with `ESRCH`, not fall back to a
process-wide operation. A host channel that cannot bind to a task while its
kernel Process is live is a fatal host/kernel protocol failure; do not turn it
into an ordinary guest `EIO` and continue. Channels retained only while an
already-Exited Process's Workers are being terminated may complete musl's final
exit handshake, but must never dispatch another syscall into that zombie.
Thread-channel attachment must consume a one-shot transport proof bound to the
exact TID returned by that clone allocation. Do not expose a numeric attachment
API that lets host code substitute another valid sibling TID, reuse a proof, or
map one task to multiple mailboxes.
Likewise, the host may publish a Worker crash only after Rust accepts the
signal-death transition, and a trapped kernel exit path must be checked for an
authoritative `Exited` state before the host wakes a parent or reports success.

`fork()` means continuation preservation. If a change touches fork, fork
instrumentation, pthread fork, fd/resource inheritance, signal state, or memory
copying, verify that the child resumes at the correct call site with correct
process state and that the parent observes correct wait/reap behavior.

`exec()` means replacement without identity loss. Preserve PID and inherited
open fds, close `FD_CLOEXEC`, reset exec-defined process state, install the new
binary's memory layout, and do not leak the previous program's heap, stack,
handlers, or host worker assumptions into the new image.

`posix_spawn()` may be non-forking, but it must preserve POSIX spawn semantics.
It must not silently fall back to fork unless the contract explicitly changes.
File actions, attrs, signal behavior, CWD, fd inheritance, and
rollback-on-failure must remain correct.

File descriptors and open file descriptions are real shared state. `dup`,
`fork`, `exec`, `close`, `fcntl`, locks, append mode, nonblocking mode,
pipe/socket readiness, and device ownership must operate on the correct fd/OFD
boundary. Do not paper over fd bugs in package code.

The VFS must report honest filesystem state. `/etc` files, package files, VFS
image contents, device nodes, symlinks, modes, uid/gid, and mount behavior
should be visible through ordinary filesystem operations. Do not add synthetic
answers that disagree with what a program can read from the filesystem.

Memory layout is part of the process contract. `brk`, `mmap`, `munmap`,
`mremap`, pthread control slots, fork-save areas, syscall channels, and
guest-visible exported globals must not overlap or rely on browser reloads,
garbage collection, or host cleanup timing for correctness.

Devices are kernel/platform behavior. PTYs, framebuffer, mouse, audio, random,
null/zero/full, procfs, shm, sockets, and service-worker bridges should behave
through normal file/syscall/device paths. Demo code may present devices, but
must not implement substitute device semantics.
