# In-thread kernel: handoff notes (do not merge)

Working notes, scripts and results from the in-thread kernel work, saved
here because the machine they lived on is being cleared. This branch exists
only to carry them; nothing in it is meant for `develop`. The design doc
under `context/in-thread-kernel/design/` is deliberately not merged; it
becomes user documentation only as features ship.

## Where the code is

| PR / branch | What | State (2026-12-14) |
|---|---|---|
| #2030 `t3/entry-gate-fewer-allocations` | Entry-gate allocations (−22.6% heap per syscall) | Open, all checks pass, awaiting merge approval |
| #2031 `t3/in-thread-kernel-kernel` | Kernel lock + `direct-entry` feature (Rust) | Open, checks pass, awaiting merge approval |
| #2033 `t3/in-thread-kernel-host` | Host direct path, stacked on #2031 | Open, awaiting merge approval |
| draft `t3/in-thread-kernel-experiments` | `benchmarks/in-thread-kernel`, stacked on #2033 | Draft; whether it merges at all is the maintainer's call |
| `t3/in-thread-kernel-rebase` | Development branch; the stack is rebuilt from it | Same tree as the experiments branch |
| `t3/in-thread-kernel-syscalls`, `t3/entry-gate-allocation` | Earlier prototype and WIP history | Superseded; kept for history |

All are based on `develop` cb894dfcf0.

## Resume

1. Read `context/in-thread-kernel/plan.md`: open items, decisions and
   findings. Unchecked items there are the remaining work.
2. Develop on `t3/in-thread-kernel-rebase`, then rebuild the stack with
   `scripts/restack.sh` (kernel = `crates/` + sync-check, host = `host/`
   without the experiment allowances, experiments = the rest). Messages
   come from `/tmp/m-{kernel,host,exp}`.
3. The scripts assume this layout under a worktree's `.scratch/`:
   `dev-wt` (a `develop` baseline with built artifacts), `pr-inthread`
   (`t3/in-thread-kernel-rebase`), `split-wt` (the stack), `gate-pr-wt`.
   Run anything that builds the host through `scripts/dev-shell.sh` (the
   host prebuild needs the dev shell's `wat2wasm`).
4. Direct-entry kernel for experiments (kernel build only):
   `CARGO_TARGET_DIR=.scratch/in-thread-kernel/target cargo build --release -p kandelo -Z build-std=core,alloc --features direct-entry`
   then copy `kandelo_kernel.wasm` to `.scratch/in-thread-kernel/kernel-direct.wasm`.
   `benchmarks/in-thread-kernel/build.sh` builds it plus the glue variants
   and `sysbench`.

## In flight when the machine was cleared

- Conformance with #2033's host layer (stock kernel) on `develop`
  89068a4dec artifacts (`scripts/conformance-host.sh`): Open POSIX 252
  PASS, 0 FAIL, 5 XFAIL, 0 UNRESOLVED; libc-test 306 PASS, 0 FAIL,
  17 XFAIL, 0 XPASS, 0 TIMEOUT. A second POSIX run and sortix `--all`
  were still running; rerun sortix if `results/conformance-host/` has
  no `sortix.log` summary. (`SKIP_POSIX` does not pass through
  `scripts/dev-shell.sh`; export it inside the script instead.)

## Results

- `results/bench-gate/`: #2030 Node A/B (`compare-*.txt`).
- `results/browser-gate/`: #2030 browser round trip, 3 engines (`summary.txt`).
- `results/bench-host/`: #2033 with a stock kernel: full suite A/B,
  focused re-run (`focus-*`), lock-row re-run (`lock-*`, noise).
- `results/worker-reuse/`: a reused idle Worker re-attaches its direct
  kernel (8 sequential fork children, 7 reused, all direct, 0 fallback).
- `context/in-thread-kernel/`: earlier conformance, memory and heap results.
