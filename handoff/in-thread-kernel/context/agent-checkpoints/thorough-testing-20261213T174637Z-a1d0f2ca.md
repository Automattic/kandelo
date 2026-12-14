<!-- kandelo-checkpoint {"version": 1, "recorded_at": "20261213T174637Z", "worktree": "/Users/brandon/.t3/worktrees/wasm-posix-kernel/t3-0139ae12-b7ab61ff4c211083", "head": "3266c3c6a00e98a50d03f84dfeac44137cd28e04", "tracked_diff_sha256": "0f23fe41f0d36b8a2c71d79068f7cfce2346a5de81678a47288d47507500aa06", "status": " ? tests/libc/libc-test\n m tests/sortix/os-test\n"} -->

## Goal and acceptance
User asked for thorough testing: (1) keep experiment out of package cache keys, (2) direct-variant packages + configure/Ruby workloads Node(+Chromium) + full conformance suites both paths, (3) app suites channel-only first.

## Decisions and rejected approaches
- kernel_sync moved into runtime-core; loom/unit checks in standalone benchmarks/in-thread-kernel/sync-check; glue code as direct-glue.patch. Cargo.toml/Cargo.lock/libc identical to base -> baseline rootfs set 22/23 cache hits.
- Direct variant built through normal package path: variant.sh applies direct-variant.patch (kernel package --features direct-entry; xtask package audit declares kernel.kernel_direct_syscall (i64)->i32) + glue patch with define. Distinct keys, shared cache safe. Never use WASM_POSIX_GLUE_DIR for package builds (override not in key).
- Projection snapshots can't stand in for the other variant (image lazy members resolve from current projection); switch with variant.sh.
- App suites (WordPress/MariaDB) provisioning stopped: closure large, disk 12-15 GiB with neighbor worktree t3-8851cf4f consuming. disk-guard.sh (8 GiB) wraps builds.

## Changes
Commits 9ba8637e3e..(latest): restructure, stdin-pump deadlock fix (dd8fc234e8), workload/stdin tooling, variant.sh, workload-ab.sh.

## Evidence and limitations
Direct variant suites: libc 306/0/17 XFAIL/0 XPASS; Open POSIX 252/0/5/0, 3 SKIP; Sortix 5062 pass /1 FAIL/15 XFAIL/0 XPASS/50 SKIP. The FAIL basic/sys_stat/stat-unreported-fields also fails on baseline and with direct off (pre-existing). configure: baseline 35-37 s (state A, 10:40), direct 28-29 s. shell loop: baseline 12.1-13.8, direct 9.85-9.96 (not interleaved yet). stdin 1 MiB: channel 21.3 ns/B, direct 5.5 ns/B; test hangs with fix reverted.

## Live jobs and ownership
conformance-baseline (mine): libc, posix, sortix on baseline state.

## Open failures
None attributable to direct path.

## Next step
After baseline suites: workload-ab.sh configure/shell (switches variants), Ruby (disk permitting), update doc, report.
