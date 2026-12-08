# Runtime and grouped execution on the fork copy-on-write stack

This comparison uses the published fork parent `bae33159fb` and the safepoint implementation `698deea14f` with its wrapper commit `33222c8f59`. Both translators already inline grouped scalar accesses and guard copy-on-write stores. The earlier [outlined-wrapper experiment](2026-12-07-grouped-application-access.md) uses a different parent.

## WordPress startup

All four configurations run packaged WordPress 7.0 with SQLite. The guest loads `wp-load.php`, verifies the WordPress boot hook, executes `SELECT 7` and writes the result. The harness checks the exit status, result, diagnostics and execution backend. Each measurement covers PHP process spawn through exit. The WordPress first-boot service runs before timing. The ordinary PHP executable and filesystem image are identical across revisions. Each SDK translates the same PHP executable for its grouped arm.

| Engine | Parent ordinary (ms) | Parent grouped (ms) | Parent grouped / ordinary | PR ordinary (ms) | PR grouped (ms) | PR grouped / ordinary |
|---|---:|---:|---:|---:|---:|---:|
| Firefox | 2,277 | 4,222 | 1.73× | 4,170 | 9,630 | 2.37× |
| WebKit | 1,504 | 2,394 | 1.62× | 1,516 | 2,403 | 1.56× |
| Chromium | 1,301 | 2,261 | 1.74× | 1,350 | 2,493 | 1.91× |
| Node.js | 2,538 | 5,674 | 2.20× | 3,837 | 6,874 | 1.55× |

Each time is the median of four successful launches. Each multiplier is the median of four within-round grouped-to-ordinary ratios. Two blocks reverse the revision order, and guest order alternates. Warm-ups have round −1 in the [sample file](2026-12-07-stacked-wordpress-samples.csv). The shared machine's one-minute load ranged from 22 to 51 during the retained WordPress runs. An ordinary startup changing across blocks shows how much host conditions affected elapsed time.

### Firefox with one kernel

On the PR kernel and browser host, six additional timed rounds interleaved ordinary PHP, PHP translated by the parent and PHP translated by the PR. Each of the six possible orders ran once. Median startup was 2,123 ms ordinary, 3,636 ms parent-grouped and 4,345 ms PR-grouped. The median paired change in grouped time was +9.7% with individual changes from -19.5% to +38.7%. The PR translation was faster in 2/6 rounds. This comparison holds the runtime constant while changing the generated grouped module.

For reproduction, translate the original PHP executable in each checkout using `scripts/dev-shell.sh sdk/bin/wasm32posix-shared-memory INPUT.wasm -o OUTPUT.wasm`. Install ordinary PHP and the two outputs at distinct paths in copies of the same WordPress image. Run `/usr/sbin/kandelo-wordpress-secrets` through the packaged shell before starting the timer. Select `ordinary` or `memory-group` explicitly at spawn and wait for exit.

## Emitted size

| Grouped executable | Parent bytes | PR bytes | Change |
|---|---:|---:|---:|
| php | 40,018,353 | 40,441,453 | +1.06% |
| mariadbd | 27,018,868 | 27,356,239 | +1.25% |

## Standard workloads

The three-round Node.js and Chromium benchmark drivers ran all nine enabled suites on each revision with an ABI-56 guest corpus held fixed. The [full comparison](2026-12-07-stacked-standard-suites.csv) contains 48 Node.js and 43 Chromium metrics. Each value is the driver’s median. The percentage column is the change in the metric’s own units. Lower elapsed times and higher throughput indicate improvements. Shared-machine variation limits regression estimates from this run.

The local harness supplied each revision’s kernel and companion modules explicitly. It supplied the same WordPress, MariaDB and rootfs inputs on both sides and verified image hashes against the frozen package projection or MariaDB build receipts. The browser served the selected guest bytes through a loopback fixture. The standard suite workloads and timed operations were retained. These ordinary workloads measure runtime changes for existing programs. The grouped WordPress runs above select memory-group execution explicitly.

The first full Node.js block measured 137 ms parent and 615 ms PR for fork, and 599 ms parent and 2,597 ms PR for exec. A second run alternated the revision order in four single-round pairs using the same benchmark driver.

| Node.js operation | Parent median (ms) | PR median (ms) | Median paired change | Paired range |
|---|---:|---:|---:|---:|
| hello start | 407.3 | 440.5 | +4.0% | -5.7% to +10.5% |
| fork | 101.9 | 120.6 | +19.8% | -0.4% to +35.3% |
| exec | 485.7 | 501.9 | +4.2% | -3.6% to +410.8% |
| clone | 84.2 | 88.1 | +6.1% | -1.8% to +282.7% |

The repeat measures how reproducible the fork and exec differences were under the available load. [Paired Node.js samples](2026-12-07-stacked-node-lifecycle.csv)

## MariaDB correctness

On Node.js, Chromium, Firefox and WebKit, ordinary MariaDB on both revisions completed the Aria bootstrap and returned a sum of 51. Grouped MariaDB exited 139 on all eight engine/revision combinations. The [investigation](2026-12-07-grouped-application-access.md) traced a store to a detached pthread's just-unmapped stack. That comparison used guest binaries linked with the old libc.

Rebuilding MariaDB 10.5.28 with the detached-thread fix in `a954ba0e15` made the bootstrap pass in all eight follow-up runs. On Node.js, Chromium, Firefox and WebKit, both ordinary and grouped guests exited zero and wrote the expected sum of 51. The host verified the selected backend on every run. The PR kernel, base disk image, SQL, arguments and host settings matched the earlier failing run. Each configuration ran once to verify correctness.

| Rebuilt MariaDB executable | SHA-256 |
|---|---|
| Ordinary wasm32 | `3d7741a8d1fcc6b5aca13cd9d193ab528b0d9496d69cc7040081e78423c1328d` |
| Grouped wasm32 | `4cdc27f6b601505a6b4b0afa8cd51fcedd935789bf9d810864ffc11a22fc61d9` |

## Input identities

| Input | SHA-256 |
|---|---|
| Parent kernel | `86747cc981f0203ba813dc911905e56b3128593287a0bdff72801b880f67855a` |
| PR kernel | `cbd6f1fb921036f431a432e3bc95795edd7db98529354b59d7914fa127e83e6d` |
| WordPress image | `71a28959ebf99c267a1d396751166c32a5eecb71c4685ffd94a566d9bdd0d164` |
| Ordinary PHP | `d7e34abd632ec4257e3207e0de38e8a5f407cfa0719652285a0685b71f78b125` |
| Parent grouped PHP | `91cd09fee47a5c776a60d8c1d2f861ab5b55788a7f6ac19867f6d20f1da52b84` |
| PR grouped PHP | `890b0c7399bd9db9c02f8d00e91bc47809b54f1421620d1ab09401891d517106` |
