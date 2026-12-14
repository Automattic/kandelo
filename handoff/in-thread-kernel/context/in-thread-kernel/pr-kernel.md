## Purpose

Every Kandelo syscall travels from the calling process Worker to the kernel Worker and back, which costs tens of microseconds even for `getpid`. A process Worker could instead run eligible syscalls itself, in its own instance of the kernel on the shared kernel memory, if the kernel can safely be entered from several threads. This PR adds that kernel side behind the `direct-entry` cargo feature. Shipped kernels are built without it and do not change.

## Approach

- `crates/runtime-core/src/kernel_sync/`: the big kernel lock (a futex mutex with an owner, recursion, bounded spinning, then sleeping), per-thread wake words, and an optional lock-order checker. A lock whose holder died inside kernel code can be poisoned; every later acquisition and every waiter then traps instead of waiting forever, because the kernel cannot repair a half-done update.
- `crates/kernel/src/wasm_api/direct.rs`: per-thread descriptors owned by a Worker generation; the `kernel_direct_syscall` entry, which runs only syscalls whose targets the kernel owns (tmpfs, kernel pipes, rootfs metadata) and otherwise answers "use the channel" with no side effect; blocking by sleeping with the lock released; signal hand-off and exit; one shared kernel stack for lock-held work; and the exports the host needs to detect a dead lock holder (holder word, poison-if-held, poison-if-holder, try-enter) and per-syscall served/fallback counters.
- Signal, wakeup and pipe paths wake direct sleepers, behind the feature.
- `handle_owned_channel_allocation` takes its minimum allocation as a const generic; every host transport passes `MIN_CHANNEL_SIZE`, so the ordinary build compiles the same check as before.
- `crates/kernel/build.rs` exports the stack-pointer and TLS symbols only for `direct-entry` builds.

`benchmarks/in-thread-kernel/sync-check` holds loom models of the lock and a standalone copy of its unit tests.

## Validation

On this branch, rebased onto `develop` at cb894dfcf0:

- `cargo test -p runtime-core --lib`: 4,358 passed without the feature and 4,367 with `direct-entry`; `cargo test -p kandelo --lib`: 19 passed.
- `direct-entry` and `direct-entry,lock-order` kernel builds succeed; `scripts/check-abi-version.sh`: program digest unchanged, `ABI_VERSION` and snapshot consistent.
- Ordinary kernel (`cargo build --release -p kandelo -Z build-std=core,alloc --target wasm32-unknown-unknown`, same worktree and target directory for both): this branch and `develop` import the same 101 functions and every Wasm section has the same size; the only difference is link order, where two imports (`host_proc_compare_bytes`, `host_unbind_framebuffer`) swap places, renumbering the function index space.
- Lock semantics: Rust unit tests (refusal after poisoning, a sleeping waiter released into abort) and the loom models in `benchmarks/in-thread-kernel/sync-check` (4 models).

Not run here: the conformance suites, because nothing in the ordinary kernel changes. The direct path itself is exercised by the host and experiment changes that use it.

Changelog: none (the feature is off in every shipped kernel; nothing changes for users until a later PR turns it on).
