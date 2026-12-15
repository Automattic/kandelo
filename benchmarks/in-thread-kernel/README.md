# In-thread kernel experiments

Spike, prototype benchmarks and controls for the in-thread kernel, where
eligible syscalls run in the calling process Worker's own kernel instance.
Nothing here runs in CI. The kernel and libc changes these use are
off by default (`direct-entry` cargo feature, `KANDELO_DIRECT_SYSCALLS`
and `KANDELO_CHANNEL_SPIN` libc defines).

## Build

```bash
scripts/dev-shell.sh bash benchmarks/in-thread-kernel/build.sh
```

This writes `.scratch/in-thread-kernel/`: the benchmark Wasm modules and the
guest-memory bridge (assembled from their `.wat` sources by
`benchmarks/in-thread-kernel/sync-check` (its `wat2wasm` binary)), `kernel-direct.wasm`, the two libc
glue variants, and `sysbench.{channel,direct,spin}.wasm`.

`scripts/dev-shell.sh` starts with a clean environment, so set variables
inside the command it runs (`scripts/dev-shell.sh bash -c 'FOO=1 node ...'`).

## What each script measures

| Script | Measures |
|---|---|
| `instance-cost.mjs <kernel.wasm>` | Compile time, per-instance RSS and time for 100 instances in one isolate, and Workers with an instance |
| `worker-rss.mjs <kernel.wasm> <bare\|kernel> <n>` | Per-Worker RSS in a fresh process, with or without a kernel instance |
| `node-micro.mjs`, `browser-micro.mjs` | Engine primitives without Kandelo: cross-instance calls, lock entry, multi-memory copy, blocking and spinning wake round trips, lock contention |
| `spike.mjs <kernel-direct.wasm>`, `spike-browser.mjs <kernel-direct.wasm>` | The real kernel instantiated per Worker on one memory: direct `getpid` from a Wasm process module, refused-call cost, contention |
| `run.ts` + `sysbench.c` | Full host: `KERNEL=… [ROOTFS=default] npx tsx benchmarks/in-thread-kernel/run.ts <sysbench.*.wasm> <test> [n] [procs]` |
| `table.mjs [reps]` | The Node round-trip table: every test across channel, direct-off, direct and control arm (a), fresh host per run, alternating order |
| `parallel.mjs [test] [n] [procs...]` | Lock contention: that many processes run a test at once, channel vs direct |
| `workload.ts <configure\|ruby\|shell> [reps]` | Whole workloads timed inside the guest, with the kernel and rootfs from the active package projection |
| `variant.sh <baseline\|direct>`, `workload-ab.sh <workload> <reps> <runs>` | Switch the checkout between the baseline and direct package variants (rebuilt through the normal package path), and alternate whole workloads between them |
| `memory.ts`, `memory-table.mjs [reps] [procs...]` | Node RSS with the host idle and with N processes alive and blocked (`sysbench hold`), per process, kernel linear memory and the kernel Worker's peak JavaScript heap; `CALLS` sets each process's syscall count before it blocks |
| `browser/build.mjs <dir>`, `browser/run.mjs <dir> <reps> <engines> <procs...>` | The same memory run in Chromium, Firefox and WebKit: browser process-tree RSS, idle and live. Run `browser/run.mjs` outside `scripts/dev-shell.sh` (the browsers do not start inside it) |
| `disk-guard.sh <command...>` | Stop a long build or run if free disk drops below `DISK_GUARD_GIB` (default 8) |

`sysbench` timing tests: `getpid`, `getppid`, `clock`, `stat`, `fstat`,
`stat-rootfs`, `read-rootfs`, `open-read-close`, `pipe-pingpong`,
`fork-exit`, `fork-exec`, `create-files`. Correctness tests (they fail with a
nonzero exit on wrong behavior): `sigpipe` (a direct write kills the writer
with SIGPIPE), `sigint-read` (a signal interrupts a pipe read with EINTR),
`sigrestart-read` (the same with SA_RESTART), `stdin` (reads the bytes the
host feeds with `STDIN_BYTES`). `hold <calls> <procs> <seconds>` (used by the
memory runs) starts that many processes, each making that many syscalls and
then blocking, and prints `READY` when all are alive. A third argument runs
that many processes in parallel.

Host switches for `run.ts`:

| Variable | Effect |
|---|---|
| `KANDELO_DIRECT_SYSCALLS=0` | Direct-entry kernel with direct syscalls off (the kernel lock still wraps entries) |
| `KANDELO_CHANNEL_SPIN_NS=<ns>` | Control arm (a): the kernel Worker spins for the next request before arming `waitAsync` (pair with `sysbench.spin.wasm`) |
| `KANDELO_DIRECT_DEBUG=1` | Report refused direct syscalls and host imports a direct instance reached |
| `KANDELO_DIRECT_NO_DOORBELL=1` | Diagnostic: do not listen to the direct-syscall doorbell |
| `KANDELO_DIRECT_STACK_KIB=<n>` | Each direct instance's own stack (default 4; lock-held work uses the kernel's shared 1 MiB stack) |
| `KANDELO_DIRECT_ATTACH_AFTER=<n>` | Syscalls a process makes through the channel before its Worker instantiates the kernel (default 1) |
| `KANDELO_MEMORY_REPORT=1` | At shutdown the kernel Worker prints its linear memory, peak heap and direct-stack high-water marks |

The browser round-trip measurement uses the existing harness with the direct
kernel and glue:

```bash
scripts/dev-shell.sh bash -c "WASM_POSIX_GLUE_DIR=$PWD/.scratch/in-thread-kernel/glue-direct \
  KANDELO_SYSCALL_KERNEL=$PWD/.scratch/in-thread-kernel/kernel-direct.wasm \
  node apps/browser-demos/node_modules/@playwright/test/cli.js test \
  --config benchmarks/syscall-round-trip/playwright.config.ts round-trip.spec.ts --reporter=line"
```
