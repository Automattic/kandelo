# dinit patches

`build-dinit.sh` applies every `*.patch` here, in lexical order, to the
verified upstream dinit source before cross-compiling it for wasm32-kandelo.

Patches 0001 and 0002 are **platform-level adaptations/optimizations for
Kandelo**, not package-specific hacks or workarounds for a single demo. They
keep dinit's semantics and its service contract intact. Patches 0003 and
0004 fix upstream dinit defects that also occur outside Kandelo.

## 0001 — `wasm-sjlj-pselect-noexcept`

A **compatibility** fix for the WebAssembly toolchain boundary. Clang lowers
Wasm `setjmp`/`longjmp` to an exception transfer; dasynq's pselect backend
places its `sigsetjmp` landing pad inside `pull_events()` but marks that
function `noexcept`, so a `SIGCHLD` reaches `std::terminate` before the landing
pad can consume the `longjmp`. The patch removes only that one conflicting
`noexcept` (dinit's real try/catch paths keep C++ EH). Without it dinit aborts
on the first child signal.

## 0002 — `posix-spawn-simple-service-launch`

A deliberate **optimization for Kandelo**. On this kernel an ordinary `fork()`
is expensive: the child pays an eager memory copy plus a wasm-fork-instrument
continuation replay before it can reach `exec`. dinit launches every service
with `fork()+execvp()`, so it pays that whole cost and discards the
reconstructed child state microseconds later at `exec` — pure waste for the
spawn-then-exec pattern.

musl's `posix_spawn()` issues `CLONE_VM|CLONE_VFORK`, which routes to Kandelo's
vfork path: the child borrows the parent's memory and execs immediately,
skipping the replay. This patch takes that cheaper primitive for **simple**
service launches (no socket activation, no readiness-notification fd, no
control-socket fd, default stdin, no uid change, no rlimits, not on the
console, NONE/LOGFILE log with no ownership change). Anything more — and any
spawn error — falls through to the **unchanged** `fork()`+`run_child_proc`
path, which still reports the precise failing exec stage. Behavior is
identical; only the common case gets cheaper.

**Scope (honest):** this speeds up the fork-then-**exec** service-launch path
that every `fork()+exec` spawner uses. It does **not** speed up pure `fork()`
with no exec (e.g. php-fpm's static worker prefork), where vfork cannot apply
because the child keeps running as a worker. It is worth landing as a correct,
low-risk platform optimization, independent of any single demo's boot time.

See the header comment in `0002-posix-spawn-simple-service-launch.patch` and the
extensive in-code comments the patch adds to `src/baseproc-service.cc` for the
full rationale and the parent-side state-machine details.

## 0003 — `backport-no-relaunch-interrupted-stop`

A **backport** of upstream dinit commit 5433c9e (2026-12-10), not yet in a
release; only its `src/service.cc` change. A service that loses its last
dependent first waits for its own dependents to stop, with its process still
running. If it is required again during that wait, dinit 0.19.4 starts it
again and launches a second copy of the process. Upstream now returns it to
started with the process it has. Patch 0004 puts dependencies in exactly this
state, so it needs this patch. Drop it when a dinit release includes 5433c9e.

## 0004 — `restart-released-dependencies`

An **upstream bug fix**. When a service loses its last dependent, dinit
releases the service's own dependencies and they begin to stop. If another
dependent requires the service again while its stop cannot be interrupted (its
process is still exiting, or its `stop-command` is running), dinit records
that the service should restart but never acquires those dependencies again.
They stop, and the restarted service waits for them forever: it stays
STARTING and `dinitctl start` does not return. In Kandelo images this hung
switching between two WordPress sites that share php-fpm.

The patch makes `do_start()` re-acquire the dependencies in that case, as it
already does for a stopped service, and makes `do_propagation()` skip any
dependency the service still holds, so a restart does not count one twice.

Stock dinit built for macOS shows the same hang on v0.19.4, v0.23.0 and master
(69db2d70, 2026-12-10, which includes 5433c9e), so the defect is dinit's, not
Kandelo's. The patch header gives the standalone reproduction and the
upstream-style unit test. `test/dinit-service-switch.test.ts` checks the same
sequence in a Kandelo guest, including that a dependency's process is not
launched twice. Drop the patch when a dinit release fixes the sequence.
