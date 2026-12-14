Stacked on #2031 (kernel side, behind the `direct-entry` feature).

## Purpose

With a `direct-entry` kernel, a process Worker can run eligible syscalls in its own kernel instance on the shared kernel memory instead of sending each one to the kernel Worker. This PR adds the host side of that: how a process Worker attaches its kernel instance, how the kernel Worker tracks and releases those instances, and the rules that keep a failure inside kernel code from hanging every other process. With an ordinary kernel none of it activates, and every path behaves as before.

## Approach

- `host/src/direct/direct-kernel-instance.ts`: on the first eligible syscall, the process Worker instantiates the kernel module on the shared kernel memory, attaches a per-thread descriptor and installs `kernel_direct_syscall` behind a one-slot trampoline, so later calls go from guest Wasm straight into the kernel without JavaScript. A small bridge module reads and writes only this process's memory, bounds-checked in Wasm. The few host imports a direct entry may reach (clock, random bytes) range-check their kernel destinations and answer `EFAULT` for a bad pointer instead of throwing while the kernel lock is held.
- `host/src/kernel-worker.ts`: per-generation attachments, freeing a generation's descriptors when it ends (including exec-superseded images, through the generation ledger), and a doorbell for processes that exited inside a direct call.
- Lock safety, in both hosts:
  - A thread that traps inside kernel code poisons the kernel lock before anything else; every other entry, the kernel Worker's included, then fails the kernel instance instead of waiting forever.
  - When a Worker generation ends while the holder word names it, the kernel Worker poisons the lock and fails the instance with a message naming the process.
  - The kernel Worker never blocks its event loop on a busy lock for deferrable entries: it retries them when the lock word changes, so it keeps hearing about Worker exits.
  - `terminateTrackedWorker` waits, bounded at 2 s, until the Worker's process holds no kernel lock, so a Worker is never stopped inside kernel code.
- The kernel-scratch contract treats `DirectKernelAttachment.memory` as kernel memory, so every host access to it is audited, and reviews each resulting site.
- `directSyscallCounts()` reports, per syscall, calls served directly and calls sent back to the channel; the Node kernel Worker prints them with `KANDELO_MEMORY_REPORT=1`.

WHY JavaScript: this is host glue that instantiates Wasm modules inside Workers, which only the JavaScript hosts can do. Which syscalls may run directly, and what a dead lock holder means, is decided in Rust (#2031).

## Validation

- Host type-check passes; the kernel-scratch contract, entry-gate, process-generation and worker-adapter tests pass (101 tests). The contract audit covers every new host access to kernel memory.
- With an ordinary kernel the direct path never activates. On `develop` 89068a4dec with existing artifacts (Node 24, macOS; this layer as it stood before rebasing onto #1967, same code): the full Node benchmark suite, `develop` and this change alternated twice, had three rows that moved the same way in both rounds: `mariadb-innodb/bootstrap_ms`, `syscall-io/select_timeout_us_per_op` and `syscall-io/lock_dense_file_unlock_us_per_op`. A focused re-run (5 rounds, alternated three times) put the first two within noise (`select` timeout medians 1,728 vs 1,743 µs; InnoDB bootstrap 3,191 vs 2,966 ms). The lock-unlock row needed more runs: in those first runs `develop` measured 30–32 µs in all 5 runs and this change 39–44 µs in 4 of 5. Six more alternated `syscall-io` runs (5 rounds each, side order flipped every round) overlap fully: `lock_dense_file_unlock` 35.3–44.1 µs on `develop` (median 39.7) and 34.5–44.9 µs with this change (median 41.8). The other dense-lock rows came out slightly lower with this change (acquire 35.9 vs 33.3, conflict 37.4 vs 32.9, replace 36.5 vs 34.7 µs medians), so the dense-lock rows are noisy in both directions and none shows a regression.
- Browsers: the syscall round-trip harness passed in Chromium 159, Firefox 159 and WebKit 27.2 with and without this change, with medians within −0.3% to −5.4%.
- With a `direct-entry` kernel (rebuilt from #2031): direct `getpid`, `fork`/`exit`, pipe ping-pong, 8-way contended `stat`, `SIGPIPE`, `SIGINT` and `SA_RESTART` runs complete on Node; kernel-lock poisoning is checked on the real kernel in Node (10/10) and in Chromium, Firefox and WebKit (8/8 each) by standalone check scripts that are not part of this PR.

- Conformance with a stock kernel, on the same `develop` 89068a4dec artifacts with this layer applied: Open POSIX 252 PASS, 0 FAIL, 5 XFAIL; libc-test 306 PASS, 0 FAIL, 17 XFAIL, 0 XPASS; sortix `--all` 5,060 PASS, 0 FAIL, 15 XFAIL, 3 TIMEOUT (`basic/poll/poll`, `basic/sys_select/select`, `basic/sys_time/select`). Run alone three times each, those three pass on both `develop` and this change, and earlier full runs on `develop` timed out on the same tests, so they time out under full-suite load regardless of this change.

Not run: the full host Vitest suite and the conformance suites on this exact branch (an earlier run of the full suite on the same code found no failures caused by it), and the browser application benchmark suites, whose images need a large package rebuild.

Changelog: none (inert without a `direct-entry` kernel, which no shipped build uses).
