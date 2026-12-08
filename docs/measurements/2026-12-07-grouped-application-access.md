# Grouped scalar memory access in packaged applications

These measurements use the fork copy-on-write parent at `7b287a1a7a`. Its successor at `bae33159fb` already includes an inline scalar access path. The outlined column below describes the earlier parent.

The grouped translator in `d77ffd29b6` resolves same-page i32 loads and stores in a Wasm wrapper. WordPress still uses the process startup path, PHP interpreter, VFS and SQLite alongside those operations. A third arm runs the same PHP executable in ordinary execution mode.

## WordPress CLI startup

Each launch loads WordPress 7.0 and runs a query through its SQLite integration. The guest checks that `wp_loaded` fired and the result of `SELECT 7` is 7. The host verifies the guest result file, exit status, diagnostics and selected execution backend. The packaged first-boot service provisions WordPress secrets before timing. Each fresh machine starts its timer just before spawning PHP and stops it on process exit. The measurements include process startup, Wasm compilation on the execution path and guest I/O.

The table uses medians of six timed launches per arm. For paired time saved, compute `1 − wrapper / outlined` within each round and take the median. The ordinary ratio uses the same pairing. One warm-up per arm is excluded. All six arm orders occur once in each engine. Multiple workers and unrelated builds shared this Apple M5 Max machine running macOS 27.2.1. The last column gives the range of one-minute host load averages across timed launches.

### Candidate kernel

| Engine | Ordinary (ms) | Grouped, outlined (ms) | Grouped, wrapper (ms) | Paired time saved | Faster rounds | Wrapper / ordinary | Host load range |
|---|---:|---:|---:|---:|---:|---:|---:|
| Firefox 159.0 | 2,048 | 5,870 | 5,671 | -6.0% | 3/6 | 3.00× | 32–43 |
| WebKit 27.2 | 1,382 | 3,092 | 2,315 | 24.9% | 6/6 | 1.67× | 36–43 |
| Chromium 159.0.8154.6 | 1,353 | 3,390 | 2,456 | 27.0% | 6/6 | 1.86× | 36–41 |
| Node.js v24.22.1 | 2,253 | 5,255 | 5,867 | 14.8% | 4/6 | 2.16× | 28–38 |

### Earlier safepoint kernel

This block preceded the candidate-kernel block and ran the engines in reverse order. Both blocks used the same application images and PHP binaries. Compare arms within a block. Host load varied between blocks and engines.

| Engine | Ordinary (ms) | Grouped, outlined (ms) | Grouped, wrapper (ms) | Paired time saved | Faster rounds | Wrapper / ordinary | Host load range |
|---|---:|---:|---:|---:|---:|---:|---:|
| Firefox 159.0 | 4,163 | 9,297 | 6,965 | 25.3% | 4/6 | 1.71× | 44–62 |
| WebKit 27.2 | 1,392 | 3,168 | 2,338 | 26.3% | 6/6 | 1.68× | 35–49 |
| Chromium 159.0.8154.6 | 1,329 | 3,335 | 2,456 | 26.9% | 6/6 | 1.85× | 33–40 |
| Node.js v24.22.1 | 3,289 | 7,248 | 6,158 | 12.3% | 4/6 | 1.96× | 27–36 |

The `candidate` and `timed` labels identify the two kernel builds in the sample file. Round −1 is the warm-up. [WordPress samples](2026-12-07-grouped-wordpress-samples.csv)

| Frozen input | SHA-256 |
|---|---|
| Candidate kernel | `d275894ae44fc768fa8394a7984a5616861cd8e6b10685ea5c28c9e4a16078ca` |
| Earlier kernel | `e72c8119efee77722e64795bc601e6133166b3ac514d6349fc533d88d1d03fee` |
| Packaged WordPress disk | `71a28959ebf99c267a1d396751166c32a5eecb71c4685ffd94a566d9bdd0d164` |
| Ordinary PHP | `d7e34abd632ec4257e3207e0de38e8a5f407cfa0719652285a0685b71f78b125` |
| Grouped PHP, outlined | `7cc57d141feb24333161e88b32b5f251fe6011dadec13dd97a029d15c524abc6` |
| Grouped PHP, wrapper | `4f81c39b67b034ae6f0a91f7aad846c5715a4183ba866499e7665c940aa676de` |

The two six-round Firefox blocks disagreed on the direction of the effect. A further 12 rounds on the candidate kernel measured medians of 2,815 ms ordinary, 6,767 ms grouped outlined and 5,375 ms grouped with the wrapper. The wrapper saved 22.0% in paired time and won 11 of 12 rounds. The raw samples use the `repeat` label for this block.

## MariaDB bootstrap

MariaDB 10.5.28 starts with its packaged Aria bootstrap SQL, creates a table and writes the sum of three inserted values to a guest file. Ordinary execution produced the expected value of 51 on all four engines. Both grouped variants exited with status 139 on Node.js, Chromium, Firefox and WebKit. Grouped execution on the published parent `7b287a1a7a` also failed on Node.js.

A diagnostic run on Node traced thread 103 unmapping 393,216 bytes starting at `0x09d40000`. The next failing four-byte store addressed `0x09d9fcdc` inside that range, 148 bytes below the thread's entry stack pointer. Its page-table entry was zero. In those guest binaries, musl called `munmap` on its own stack and then issued the exit syscall. Grouped execution enforced the unmap. After libc switched to a teardown stack and MariaDB was rebuilt, ordinary and grouped guests completed the same SQL on all four engines. [Follow-up validation and executable hashes](2026-12-07-stacked-safepoint-validation.md#mariadb-correctness)

## Gzip and fork

The earlier 12-round comparison used GNU gzip 1.13 on the same host. For 2 MiB of input the paired reductions in packaged grouped gzip time were 58.5% on Firefox, 48.0% on WebKit, 57.3% on Chromium and 52.9% on Node.js. With a 32 KiB input, reductions ranged from 5.5% to 11.5%. The packaged grouped module grew by 1,245 bytes (0.48%). The production wrapper emitted the exact gzip, fork, PHP, mariadbd and mysqltest binaries used to test the prototype. All three gzip arms verified decompressed contents. A separate fixture verified fork isolation after 0, 8 and 128 dirty pages on every engine.

The standard benchmark suites exercise ordinary execution. The grouped measurements above use explicit backend selection. These timings measure application execution and do not establish the cost of a signal poll in isolation.
