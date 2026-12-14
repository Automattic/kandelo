# In-thread kernel: plan to mergeable

Goal: the in-thread (direct) syscall approach is entirely mergeable into
`develop`: split into reviewable PRs that each pass CI and their validation,
off by default, with the safety guarantees that make turning it on a
decision rather than a rewrite.

Rules (user, 2026-12-14): open PRs when their checks are done; ask before
merging. The design doc is NOT to be merged (user, 2026-12-14): it lives in
.context/in-thread-kernel/design/; user docs get written as features ship.
NO big rebuilds (package closures, browser images): test against
artifacts already built, using the develop ref already provisioned in dev-wt
(89068a4dec) as the baseline. Git-only restacking is fine. NEVER move dev-wt past
develop's libc change (#2011 realpath): it invalidates every package (MariaDB etc.). Never weaken the artifact, ABI, signal-correctness or
kernel-scratch contract checks. Fallback-backend suites keep passing.
Process modules never import kernel memory. `develop` is moving fast (big
merges): re-fetch and rebase every branch at the start of each loop tick
and before every push. Write `blocked: <reason>` under an item that needs a
user decision.

Disk (2026-12-14 09:10): disk hit 100% (123 MiB free) and broke builds;
removed base-wt, gate-wt, audit-wt, pr-sourcemap, pr-gate (branches kept),
44 GiB free. Keep at most dev-wt, pr-inthread, split-wt; recreate others on
demand. The develop browser-image closure (wp-vfs etc.) pulls in GTK,
ffmpeg, freeciv, SpiderMonkey...: many hours. Benchmarks: full Node suite
in dev-wt; browser suites only where inputs exist; state the gap in PRs.

Worktrees (under `.scratch/`, provisioned by `.scratch/provision.sh`):
`dev-wt` develop baseline; `pr-sourcemap`, `pr-gate`, `pr-inthread` PR
branches; `gate-wt` exploration (retire after the gate PR opens);
`base-wt` old merge-base comparison (retire).

## 0. Every tick
2026-12-14 ~09:20: develop merged #2028 (ours) and #1967 (kernel-owned memory
groups). t3/in-thread-kernel-rebase rebased onto 6cfd72e288: kernel.ts
(kept onGroupMemoryDropped, dropped soleGroupMemory, kept direct accessors);
the runtime-access allowance key reset to develop's and MUST be set from a
clean audit before the stack is rebuilt. Type-checks. Stack in split-wt is
on the old base: rebuild it after validate-stack2 finishes.
Last rebase: all three branches onto 793d24380e (develop +240 commits,
incl. #1630 spare Worker pool and #2018 idle-Worker reuse). In-thread
conflicts were realtimeClock vs direct fields (kept both) and the fork
harness (moved directAttachment into develop's hoisted fake). Type-checks.
- [x] In-thread + #2018: a reused Worker gets a fresh init and re-attaches.
      Verified 2026-12-14 on t3/in-thread-kernel-rebase (ab70de1c34) with a
      freshly built direct-entry kernel (host version 58): 8 sequential fork
      children, 7 of them in a reused idle realm (temporary spare-pool trace,
      reverted), each saw its own pid via direct getpid; getpid 16016 and
      stat 16000 served direct, 0 fallback. evidence/worker-reuse.{c,log}.
      No committed test: CI has no direct-entry kernel.
- [ ] `git fetch origin develop`; if it moved, rebase every branch, resolve,
      re-type-check, re-run its targeted tests, push if a PR is open.
- [ ] Check open PRs' CI; fix failures the branch causes.

## Open PRs (2026-12-14)
- #2030 entry-gate allocations (Node A/B + browser round trip in 3 engines).
- #2031 kernel, direct-entry feature (stock kernel: link-order-only difference).
- #2033 host, stacked on #2031 (inert with stock kernel: Node A/B + focused
  re-run + browser round trip). lock_dense_file_unlock looked +30% in 4/5
  runs; 6 more alternated syscall-io runs overlap fully (medians 39.7 vs
  41.8 us, ranges 35-44 both; other dense-lock rows lower with the change):
  noise. Results .scratch/bench-host/lock-*.log, script bench-host-lock.sh
  (needs scripts/dev-shell.sh for the host prebuild).
- Experiments layer (benchmarks/in-thread-kernel): blocked: user to decide
  whether it merges at all.

## 1. Independent PRs (unblock first)
- [x] Source-map fix: PR #2028 MERGED 2026-12-14 (12.7 MiB less per process).
- [x] (was, superseded by #2028 merge) Source-map fix (`t3/worker-bundle-linked-source-map`): 23 tests pass.
      Measure per-process RSS develop vs branch (memory.ts needs a rootfs:
      the develop kernel build dropped it from the source-only projection;
      `./run.sh build rootfs` in dev-wt, re-provision), changelog, open PR.
- [x] Review `setCpuCount` in the kernel-scratch contract: develop added the
      allowance itself (2026-12-14); rebased branches inherit it.
- [x] Entry-gate allocation: PR #2030 open (all checks pass). (`t3/entry-gate-fewer-allocations`, rebased onto cb894dfcf0 in
      .scratch/gate-pr-wt). Benchmarks: .scratch/bench-gate.sh in dev-wt (89068a4dec
      artifacts), heap profile + full Node suite A/B alternating; run after validate-stack3.
      Browser suites: inputs not built (no big rebuilds) -> state in PR.
      (old note:): 636/637
      targeted tests (the 1 = setCpuCount), package builds. Needs benchmark
      suites develop vs branch, Node and browser; changelog; open PR.

## 2. Benchmarks (shared develop baseline)
- [ ] Browser images (`bench-vfs-build`: wp-vfs mariadb-vfs mariadb64-vfs) —
      compiling clang, slow.
- [ ] develop baseline Node + browser (dev-wt, its own kernel).
- [ ] gate, in-thread (stock), source-map (Node); compare.ts into each PR.

## 3. In-thread kernel as reviewable PRs (off by default)
Stack built 2026-12-14 in .scratch/split-wt from t3/in-thread-kernel-rebase
(top of stack tree == source branch):
  2 t3/in-thread-kernel-2-kernel      crates/ + sync-check
  3 t3/in-thread-kernel-3-host        host/ (experiment allowances removed)
  4 t3/in-thread-kernel-4-experiments benchmarks/ + their allowances
Per-layer validation: agent job validate-stack (.scratch/validate-stack.sh).
Keep developing on t3/in-thread-kernel-rebase, then rebuild the stack.
- [x] 3a Kernel: futex kernel lock + direct-entry feature (Rust only): PR #2031.
- [ ] 3b libc: opt-in direct glue (compile-time, in no package).
- [x] 3c Host: PR #2033 (stacked on #2031). direct path + per-generation descriptor release + contract
      review (60 allowances) + range checks.
- [ ] 3d Experiment benchmarks/tooling (decide what stays in tree).
- [x] 3e Design doc: NOT merged (user). Removed from the branch (30f928b4dc);
      code comments no longer link to it.
- [ ] Each: rebase, targeted tests, ABI check, open (3c draft until 4 is done).
      Revalidated after rebase onto 793d24380e: runtime-core direct-entry 4335
      pass; kernel crate 19 pass (fixed source guards: dispatch body back in
      handle_owned_channel_allocation); direct-entry + lock-order builds; ABI
      digest unchanged. main-worker-absence fails on develop itself
      (programArtifactPolicy missing from its fake, #2006): pre-existing.

## 4. Safety guarantees (before any default-on; do now)
- [x] Dead lock-owner detection: a lock held by an exited Worker fails the
      kernel generation (truthful failure), not a hang. Design (2026-12-14):
      today the kernel Worker takes the BKL synchronously in every entry
      (kernel_direct_bkl_enter), so a dead holder blocks it inside Wasm and it
      never sees the Worker-exit event. Steps:
      (a) DONE 2b5571ac7f: KernelLock poisoned word; acquire/try_acquire/sleep
          refuse it via Futex::abort (Wasm trap); kernel Worker's entry traps
          inside the gate, which fails the generation.
      (b) DONE 2b5571ac7f: worker-main's failure path calls
          kernel_direct_poison_if_held first (attached thread's own id only;
          boot owner on attach failure) and reports a kernel fault. Verified:
          Rust unit tests + poison-check.mjs on the real Wasm kernel (5/5),
          sync-check 9, loom 4, contract test.
      (c) DONE (holder commit after 2b5571ac7f): BKL_HOLDER word; raw
          kernel_direct_poison_if_holder called in releaseDirectGeneration,
          which fails the kernel instance with a truthful message.
          poison-check.mjs 10/10.
      (d) DONE b41f05174c: deferrable void ingress try-enters the lock and
          requeues (FIFO kept) with an Atomics.waitAsync retry; immediate
          ingress/result exports still block. Gate tests + direct sysbench pass;
          contract audit passes in a clean worktree (94 s).
      Tests: kernel trap in a direct call; Worker terminated while holding
      the lock (test hook); both Node and browser.
- [x] Kernel trap vs guest trap: a trap with the kernel lock held reports a
      kernel fault and fails the machine (2b5571ac7f, see 4a/b).
- [x] Enforced cooperative termination: never terminate() a Worker inside
      kernel code (0beb42c9b7: terminateTrackedWorker waits for the holder
      word to leave the process, bounded 2 s, both hosts). Audit rerunning
      in a clean worktree (.scratch/audit-wt, keep for reruns).
- [x] Fallback-rate counters (direct vs channel per syscall): kernel_direct_syscall_counts,
      directSyscallCounts(), printed in the Node KANDELO_MEMORY_REPORT shutdown report.
- [x] Tests for each, Node and browser: Rust unit tests, gate tests, poison-check.mjs (Node,
      10/10) and poison-check-browser.mjs (Chromium/Firefox/WebKit, 8/8 each), direct
      sysbench set incl. fork-exit and signals.

## 5. Validation for the in-thread PRs
- [ ] Conformance libc/posix/sortix on both backends after rebase.
- [ ] Full host Vitest in a provisioned tree (or CI).
- [ ] Browser Playwright suites; `./run.sh test browser-memory`.
- [ ] Benchmarks: develop vs branch (stock) and direct on/off.

## Notes
- main-worker-absence.test.ts fails on develop itself (its fake kernel
  Worker lacks programArtifactPolicy since #2006); not this branch.

## 6. Follow-ups (not merge-blocking)
- [ ] Grouped processes on PR 1967's kernel-owned groups (1967 MERGED 2026-12-14: unblocked).
- [ ] Firefox ~6 MiB extra per direct process.
- [ ] Folded after-syscall export (ABI bump); scratch-view and channel
      re-arm allocations; lazy fork/dylink loading.

## Done (2026-12-13/14)
- Kernel-scratch contract on the branch: DirectKernelAttachment.memory seeded
  as kernel memory, range-checked direct clock/getrandom/boot-lock/doorbell
  writes, 60 reviewed allowances.
- Full host Vitest: A/B of the 116 failing files vs develop with the same
  artifacts; branch-only failures fixed (CJS top-level await; fork harness).
- Entry-gate allocations 23.7 -> 18.2 KB/syscall, with forgery and
  cross-ingress tests.
- Rebased in-thread branch onto develop (`t3/in-thread-kernel-rebase`).
