# KIFS saved Library journal qualification

The artifact filenames and commands in this report apply to the pinned
measurement revisions. Builds after the Kandelo disk rename publish
`.kandelo-disk` files.

The candidate is `3aed67482a7b5575be182d62b811f2eb919d9f53`.
The comparison and rollback readers use `develop` at
`90962ea67f49af763babb7e402f3943d9ba28db9`, including PR #1838.
The runs used macOS 27.2.1 (26B131) on Mac17,6 with Node 24.22.1 and
Playwright's Chromium 153.0.8010.12, Firefox 155.0 and WebKit 26.6. A Bash and Coreutils
partial shell drives the saved Library workload. Both images came through
the normal package and image builder in the same checkout. The reference
build applied the candidate's isolated SourceOnly cache recipe change
only while building the shell. The reference timing checkout added the
measurement harness without changing the kernel or host runtime.

## Saved-volume checks

| Evidence | Result |
| --- | --- |
| Native redo and positioned integration tests | 33 redo and 6 classic tests passed |
| Node saved Library first boot | 5 interruption points passed, followed by a successful sync and two restarts |
| Chromium, Firefox and WebKit saved Library first boot | Each engine passed 5 journaled and 7 classic interruption points |
| Saved Library rotation and reopen | Node and each browser passed the targeted suite |
| Chromium Library UI | New save contained the synced marker in redo revision 2. An existing v2 volume reopened as v2 and passed the separately requested staged classic upgrade. |
| Fresh older-reader rollback | Node and all three browsers refused the published journaled generation with intact controls and with one control damaged. Each saved file retained its original hash. A valid legacy precursor was present for every refusal test. |
| Existing `develop` media in the candidate | Fresh v2 and classic v3 saves reopened on all four hosts with the original contents, inode identities, hard links and filesystem geometry. Both kept their recorded format. |
| Checkpoint quota refusal after sync | On all four hosts, a successor checkpoint accepted a short prefix and returned `ENOSPC`. After abrupt owner loss, the old generation recovered the synced value. A fresh checkpoint attempt published the successor and the next reopen recovered the same value. |
| Packaged Node cut simulation | 255 cuts across classic root publication, staged upgrade and live compaction with unflushed writes discarded, kept or torn. All model checks passed. |
| Activation, storage and build checks | 12 native activation tests passed using exact rebuilt ABI-55 and ABI-56 fixtures. 234 host storage, authority and compaction checks, three real Chromium quota checks, and 54 rootfs package-manifest checks passed. |
| Full native runtime suite | 4,201 passed and two ignored under the repository's serial test configuration. |

The native model exercised discarded, complete and torn unflushed writes,
short writes, interrupted reads, and backing-store quota failures. After
a successful sync it interrupted checkpoint application and rechecked
contents, inode identities, hard links, namespace and space accounting
after reopening. It also verified retry after releasing space. The
packaged interruption tests covered checkpoint copy, redo flush, seal
verification and both activation-control flushes. See the
[host durability contract](../persistence-durability.md) for the limits of
those acknowledgements and the procedure for physical qualification.

## Isolated performance

The [benchmark archive](2026-12-02-kifs-library-release.json) records every
uninstrumented timing, each separate I/O profile, and the exact artifact hashes. Its SHA-256 is
`534c89de95fd0b274d0ce81d8c93055f219fdfb1c45ecb1e51993e65c15cedeb`. Each filesystem ran in its own process or profile.
Each timed phase reopens only the selected filesystem. The initial v3
installer stages a v2 root while preparing the first saved generation.
The candidate and shipped arm use the normal saved Library path. The
two cohorts reverse the launch order and use three guest samples per
cohort. Watch-enabled trials check the delivered events. The original
v2 column uses the faster of the two historical medians in each case
and retains both historical inputs in the archive. The fresh v2 column
uses the matching new cohort. Companion cases have no fixed original gate.

A case counts only when both rounds meet the threshold. The 32 repeated-write
cases all improved against shipped v3. All 12 creation, synced-stream and
directory-change comparisons also improved against shipped v3 in both rounds.

| Host | Faster than shipped v3 | ≤1.10× fresh v2 | ≤1.10× original v2 | ≤1.00× original v2 | ≤0.75× original v2 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Node | 8/8 | 7/8 | 7/8 | 7/8 | 4/8 |
| Chromium | 8/8 | 2/8 | 4/8 | 4/8 | 0/8 |
| Firefox | 8/8 | 5/8 | 4/8 | 2/8 | 0/8 |
| WebKit | 8/8 | 8/8 | 5/8 | 2/8 | 0/8 |

Watched appends exceeded 1.10× of the original v2 baseline on all four
hosts in at least one round. The most expensive relative case was
Chromium's watched overwrite at 1.70×. Other processes were active on
the test machine. The reversed launch order helps expose variability.

### Node

| Guest workload | v2 ms A / B | Shipped v3 ms A / B | Journal ms A / B | Journal / original v2 A / B |
| --- | ---: | ---: | ---: | ---: |
| Overwrite | 22.03 / 18.52 | 139.49 / 139.03 | 19.50 / 25.47 | 0.75× / 0.97× |
| Append | 21.13 / 17.57 | 131.01 / 138.14 | 20.26 / 16.66 | 0.86× / 0.71× |
| Fsync bursts | 106.39 / 83.02 | 142.40 / 147.07 | 55.08 / 48.49 | 0.57× / 0.50× |
| Spread | 125.17 / 123.76 | 138.60 / 169.73 | 47.41 / 45.80 | 0.34× / 0.33× |
| Overwrite, watched | 34.22 / 23.44 | 137.61 / 137.30 | 25.42 / 24.31 | 0.93× / 0.89× |
| Append, watched | 29.70 / 24.08 | 145.18 / 136.50 | 31.51 / 25.83 | 1.23× / 1.01× |
| Fsync bursts, watched | 118.66 / 109.27 | 151.33 / 140.14 | 64.05 / 70.69 | 0.47× / 0.51× |
| Spread, watched | 145.73 / 116.99 | 155.01 / 166.07 | 64.00 / 53.65 | 0.43× / 0.36× |
| File creation | 4066.66 / 3596.21 | 236.74 / 209.70 | 48.71 / 54.30 | — |
| Synced stream | 141.20 / 130.59 | 29.65 / 25.89 | 9.14 / 9.99 | — |
| Watched directory changes | 2116.06 / 2023.97 | 165.37 / 147.47 | 40.80 / 46.13 | — |

### Chromium

| Guest workload | v2 ms A / B | Shipped v3 ms A / B | Journal ms A / B | Journal / original v2 A / B |
| --- | ---: | ---: | ---: | ---: |
| Overwrite | 17.32 / 14.60 | 50.15 / 57.60 | 16.59 / 16.48 | 0.92× / 0.92× |
| Append | 16.59 / 12.45 | 52.84 / 46.48 | 15.47 / 15.46 | 0.99× / 0.98× |
| Fsync bursts | 30.82 / 24.27 | 55.59 / 49.13 | 26.08 / 29.73 | 1.08× / 1.23× |
| Spread | 60.26 / 43.62 | 76.40 / 75.31 | 45.35 / 44.83 | 0.82× / 0.81× |
| Overwrite, watched | 26.87 / 17.46 | 60.70 / 57.94 | 26.07 / 26.23 | 1.69× / 1.70× |
| Append, watched | 28.53 / 18.64 | 68.35 / 59.38 | 26.68 / 25.68 | 1.62× / 1.56× |
| Fsync bursts, watched | 42.28 / 28.56 | 64.84 / 57.78 | 36.27 / 38.12 | 1.12× / 1.17× |
| Spread, watched | 75.26 / 57.87 | 90.19 / 84.02 | 57.10 / 59.81 | 0.85× / 0.89× |
| File creation | 238.77 / 223.61 | 95.19 / 75.76 | 49.70 / 44.33 | — |
| Synced stream | 29.48 / 17.39 | 13.12 / 8.77 | 9.47 / 6.24 | — |
| Watched directory changes | 213.31 / 478.85 | 58.08 / 45.14 | 45.56 / 37.52 | — |

### Firefox

| Guest workload | v2 ms A / B | Shipped v3 ms A / B | Journal ms A / B | Journal / original v2 A / B |
| --- | ---: | ---: | ---: | ---: |
| Overwrite | 27.98 / 24.52 | 85.96 / 68.20 | 31.46 / 30.00 | 1.21× / 1.15× |
| Append | 25.76 / 19.94 | 79.52 / 62.38 | 26.24 / 21.86 | 1.09× / 0.91× |
| Fsync bursts | 29.02 / 19.26 | 78.24 / 61.94 | 29.72 / 25.08 | 1.09× / 0.92× |
| Spread | 85.84 / 68.96 | 106.60 / 87.72 | 66.02 / 64.08 | 0.88× / 0.85× |
| Overwrite, watched | 40.80 / 39.66 | 134.84 / 83.76 | 40.44 / 36.76 | 1.24× / 1.13× |
| Append, watched | 60.36 / 29.98 | 178.96 / 75.92 | 42.98 / 34.62 | 1.47× / 1.18× |
| Fsync bursts, watched | 53.24 / 40.18 | 205.46 / 75.16 | 45.22 / 32.74 | 1.50× / 1.09× |
| Spread, watched | 100.52 / 89.36 | 147.72 / 93.88 | 85.84 / 66.16 | 0.93× / 0.72× |
| File creation | 234.98 / 143.06 | 128.80 / 99.20 | 65.44 / 56.72 | — |
| Synced stream | 19.58 / 15.06 | 9.72 / 7.96 | 7.72 / 5.10 | — |
| Watched directory changes | 130.48 / 90.54 | 66.64 / 49.60 | 51.82 / 44.54 | — |

### WebKit

| Guest workload | v2 ms A / B | Shipped v3 ms A / B | Journal ms A / B | Journal / original v2 A / B |
| --- | ---: | ---: | ---: | ---: |
| Overwrite | 25.36 / 25.46 | 43.36 / 49.06 | 24.36 / 26.96 | 0.99× / 1.10× |
| Append | 23.00 / 22.10 | 44.90 / 43.98 | 23.48 / 21.86 | 1.08× / 1.01× |
| Fsync bursts | 24.86 / 27.66 | 41.24 / 43.92 | 24.00 / 22.86 | 1.02× / 0.97× |
| Spread | 76.26 / 77.28 | 73.50 / 65.76 | 56.34 / 53.66 | 0.83× / 0.79× |
| Overwrite, watched | 35.30 / 39.74 | 55.48 / 57.58 | 36.42 / 34.22 | 1.11× / 1.04× |
| Append, watched | 36.96 / 38.96 | 62.96 / 60.88 | 36.64 / 37.02 | 1.23× / 1.25× |
| Fsync bursts, watched | 42.56 / 41.50 | 62.08 / 62.84 | 37.60 / 43.10 | 1.09× / 1.26× |
| Spread, watched | 88.04 / 86.26 | 87.32 / 81.98 | 70.44 / 66.16 | 0.88× / 0.83× |
| File creation | 114.78 / 90.58 | 78.52 / 75.16 | 48.90 / 61.94 | — |
| Synced stream | 17.06 / 16.40 | 6.58 / 6.14 | 4.00 / 4.80 | — |
| Watched directory changes | 86.48 / 51.58 | 48.90 / 53.70 | 43.36 / 41.30 | — |

## Host I/O and memory

The following instrumented observations cover the eight timed write phases
and exclude the seed, verification, shutdown, and generation-control I/O.
The counters observe writes and flushes on the backing volume and redo files.
Resident memory is Node's process high-water
mark or the browser process tree's sampled sum. Browser RSS can count shared
pages more than once. Saved bytes are logical backing file lengths at
shutdown, including the controls. They do not measure physical disk blocks.

| Host | Arm | Writes | Bytes written | Flushes | Flush ms | Kernel MiB | Peak RSS MiB | Checkpoint B | Redo B | Saved B |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Node | v2 | 64 | 3,864,932 | 96 | 293.75 | 18.88 | 477.0 | — | — | 32,427,311 |
| Node | shipped | 4,316 | 17,983,136 | 198 | 744.37 | 16.06 | 519.2 | 10,960,896 | 0 | 10,961,288 |
| Node | journal | 36 | 3,978 | 18 | 66.46 | 32.12 | 584.0 | 4,756,480 | 2,412,559 | 7,169,431 |
| Chromium | v2 | 64 | 3,864,932 | 96 | 31.15 | 19.25 | 2549.1 | — | — | 32,437,025 |
| Chromium | shipped | 4,316 | 17,984,160 | 198 | 123.48 | 16.06 | 2117.0 | 7,266,304 | 0 | 7,266,696 |
| Chromium | journal | 36 | 3,978 | 18 | 26.95 | 28.81 | 2725.1 | 4,759,552 | 2,416,792 | 7,176,736 |
| Firefox | v2 | 64 | 3,864,932 | 96 | 8.58 | 19.25 | 2903.9 | — | — | 32,437,025 |
| Firefox | shipped | 4,315 | 18,015,904 | 198 | 23.18 | 16.06 | 2535.4 | 20,203,520 | 0 | 20,203,912 |
| Firefox | journal | 38 | 19,057 | 19 | 3.12 | 28.81 | 3009.3 | 4,759,552 | 2,416,840 | 7,176,784 |
| WebKit | v2 | 64 | 3,864,932 | 96 | 4.64 | 19.25 | 1294.2 | — | — | 32,437,025 |
| WebKit | shipped | 4,316 | 17,984,160 | 198 | 7.96 | 16.06 | 1371.3 | 7,258,112 | 0 | 7,258,504 |
| WebKit | journal | 36 | 3,978 | 18 | 1.66 | 28.81 | 1375.8 | 4,759,552 | 2,416,792 | 7,176,736 |

The system power log covered all 36 launch windows without a recorded sleep overlap.

## Application benchmarks

All nine standard Node suites and all nine Chromium suites completed on
both revisions, with three rounds per suite and both launch orders.
The [reference-first archive](2026-12-03-kifs-application-results.json)
contains the timings, exact artifact hashes, and repository-relative
paths. That run extracted the package-pinned MariaDB bootstrap source
into the checkout's isolated cache.

| Application metric | Candidate-first change | Reference-first change |
| --- | ---: | ---: |
| Node file-write throughput | −15.8% | +4.2% |
| Node `getpid` latency | +11.5% | +6.1% |
| Node ready `epoll` latency | +6.4% | +7.2% |
| Node multi-file lock acquisition latency | +7.7% | +5.5% |
| Chromium repeated large spawn latency | +7.4% | +7.0% |

The Node file-write result reversed with launch order. The latency
increases shown above repeated. The application runs do not isolate
the cause of those increases. Use the isolated saved-filesystem matrix
for claims about the journal on new Library computers.

The application comparison used the supported partial WordPress image
with Bash and Coreutils. It used fresh package outputs for the kernel,
platform rootfs, PHP and both MariaDB image architectures.

## Canonical images

The first full build stopped at `std::nothrow` in LÖVE 11.5. Git had
found the Kandelo repository above the unpacked source and skipped
the existing patch that includes `<new>`. The recipe used the shared
archive patch helper on the retry. A fresh SourceOnly LÖVE build and
the normal canonical product build both passed. The canonical shell's
Chromium reboot check recovered its synced file and discarded its
scratch file. It exposed a separate cold-mount bug that left the fresh
`/run` directory tree without the image's permissions. The shared
mount path now seeds those permissions for classic and journaled v3.

The final canonical build at `7404e8ff4d47dc5779d2a30f3c1add309366e822`
completed all 311 nodes using package outputs built in this checkout.
The exact kernel passed the ABI snapshot and program baseline checks.
Node started ordinary and grouped commands from the canonical shell.
Chromium opened a saved Library shell, wrote and synced a persistent
marker, then passed the contents, scratch cleanup and permission
assertions after reload. The serial native suite passed 4,202 unit
tests with two ignored, six positioned tests and 33 journal tests.
The paired application timings above describe the earlier partial
images. The runtime-directory fix runs during mount.

The Chromium graphical desktop check still timed out waiting for the
Sway canvas on the final canonical image. The terminal reported
`Cannot release SDK image target (errno 22)`. A separate diagnostic
reproduced the underlying first-read `EINVAL` on classic and journaled
v3 using the first canonical build at `64316dcc975bb9bf859c198b2d280fa6b4f85e70`.
It verified that the classic control had zero redo files and the
journaled run had a redo file. This comparison used a test-only host
option override to select classic and a diagnostic message to preserve
the read error.

On 2026-12-03, the unchanged graphical smoke test also failed on a fresh
stock `develop` build at `90e595f2589ccf990b369e1003710571a7d14c89`.
Chromium 153.0.8010.12 timed out after 180 seconds waiting for the Sway
canvas. Its terminal screenshot showed the same
`Cannot release SDK image target (errno 22)` error. The intermediate
prepared-image read error above was observed in the separate candidate
diagnostics. The graphical startup test remains failing.

The stock build used the six products and the Chromium command below,
from the same checkout switched to the pinned stock revision. The stock
rootfs recipe requires resolver work and output directories outside the
source tree, so the successful retry used a private temporary resolver
cache. It reused packages built from the pinned source during the first
attempt and published the products into a fresh checkout-local projection.
All 311 build nodes succeeded and both ABI checks passed.

| Stock develop artifact | SHA-256 |
| --- | --- |
| `kernel.wasm` | `a3125fa28e503f0a3cc289661756e48b41586bb5698c3bc7782b1d7c52eec30e` |
| `programs/wasm32/rootfs.vfs.zst` | `de47fde1c3dff1a019ae4d48ff9f2eee42f89552120c447df935141d28ba7096` |
| `programs/wasm32/shell.vfs.zst` | `cbe6b68e98f363329423a89b1c77d692b432053b7edeb4978f78a0371baed5b8` |
| `.kandelo/source-only-program-projection-v1.json` | `db7121673d0aee79ab24f21e520d47343dc27a96938b97d5b9c206cf05287981` |
| `host/dist/node-kernel-worker-entry.js` | `6b493c4752077956e7d93888c53b116e9e72db4071697ced754d127610008ae2` |

| Canonical build output | SHA-256 |
| --- | --- |
| `kernel.wasm` | `71441ede287b612dff7651db5aeae5ce7517600aa5a2123db4f40f9e428666ac` |
| `programs/wasm32/rootfs.vfs.zst` | `74d7cd5fc3d9c76491f9520e206858a0ae649f2e2684e904672166075845eebe` |
| `programs/wasm32/shell.vfs.zst` | `83067b1353f91e77ddac28bd3b183584925e200f26314e1583863080e56d6d5b` |
| `programs/wasm32/wordpress.vfs.zst` | `620abf2492fb14b86c5f17d1860c5b1cd073d1f350ff80593768cb0d5a753156` |
| `programs/wasm32/mariadb-vfs.vfs.zst` | `8b2491e011b00e3641ee88eb5b0ca0a3bd2a01faf1e6494e1cea78f4cecc03a9` |
| `programs/wasm64/mariadb-vfs.vfs.zst` | `e7ab5622645f5b8c00fc59b32bac453be3c4dc425f6a9d3aeee5e738e04fbd5b` |
| `.kandelo/source-only-program-projection-v1.json` | `c195cdfa3abb2cafdb10bdeab71eb615c8098649dc1d44632c52e3dd98d24f80` |
| `love.wasm` from the standalone SourceOnly build | `e1f78d61ea81be2a14e32c5732cc8571e3138d271b87b949345771cb016de487` |
| `host/dist/node-kernel-worker-entry.js` from the fresh host build | `f4ff36e89e1089eef4debd2ef25dd634d1968629681a08b195e7a3fd9d73ae54` |

The integration merge `312ee59137b896ec1d94318ab13acc227468cecd`
preserves executable cache identity across unchanged KIFS opens and
retires it before ordinary or journal-buffered content mutations.
The serial runtime suite passed 4,214 unit tests with two ignored,
six positioned tests, and 33 journal tests. The rebuilt Wasm kernel
passed the ABI snapshot and supported-program baseline checks. The
host build, type check and 13 Wasm module cache tests passed.
The canonical image results above refer to their earlier pinned builds.

| Integration artifact | SHA-256 |
| --- | --- |
| `kernel.wasm` | `44561c0e8bb2f7d1fdeb838d210f295d95bf8adf8adcf1c4804bca1d597369b1` |
| `host/dist/node-kernel-worker-entry.js` | `9285221f7ca305b351f0c048aa38994c4c04a0f4439cad7ebca6f082d1192ad1` |

Build the canonical products from the repository root through
`scripts/dev-shell.sh bash`. For the stock `develop` revision, set
`cache_root` to a new private directory from `mktemp -d` before exporting
the cache variables. Keep `product_root` in the checkout.

```bash
host_target=$(rustc -vV | sed -n 's/^host: //p')
cargo build --locked -p xtask --target "$host_target"
xtask="target/$host_target/debug/xtask"
cache_root="$PWD/.scratch/kifs-canonical/cache"
product_root="$PWD/.scratch/kifs-canonical/products"
export KANDELO_SOURCE_CACHE_ROOT="$cache_root"
export WASM_POSIX_SOURCE_ONLY_CACHE_ROOT="$cache_root"
export XDG_CACHE_HOME="$PWD/.scratch/kifs-canonical/source-cache"
bash scripts/build-musl.sh --ensure
bash scripts/build-musl.sh --arch wasm64posix --ensure
"$xtask" local-build run --set packages/sets/local-supported.toml \
  --product kernel --product platform-rootfs \
  --product browser-main-shell --product browser-wordpress \
  --product mariadb-vfs --product mariadb-vfs64 \
  --source-cache-root "$cache_root" --output-root "$product_root" --jobs 12
"$xtask" dump-abi --check --kernel-wasm "$product_root/kernel.wasm"
"$xtask" check-program-baseline
npm --prefix host run build
export WASM_POSIX_RESOLUTION_POLICY=source-only-v1
export WASM_POSIX_SOURCE_ONLY_BINARY_ROOT="$product_root"
(cd host && npx vitest run test/shared-desktop-image.test.ts --maxWorkers=1)
(cd apps/browser-demos && npx playwright test test/filesystem-layout.spec.ts \
  -g 'the main shell uses FHS' --project=chromium --workers=1)
(cd apps/browser-demos && npx playwright test test/shared-desktop-startup.spec.ts \
  --project=chromium --workers=1)
```

## Reproduction

Use the commands from the repository root through
`scripts/dev-shell.sh bash`. Use a new output and source cache inside the
checkout. The official partial-image command publishes its products into
`local-binaries`. Save that projection before building the other revision
in the same checkout.

```bash
host_target=$(rustc -vV | sed -n 's/^host: //p')
cargo build --locked -p xtask --target "$host_target"
xtask="target/$host_target/debug/xtask"
export KANDELO_SOURCE_CACHE_ROOT="$PWD/.scratch/kifs-release/cache"
export WASM_POSIX_SOURCE_ONLY_CACHE_ROOT="$KANDELO_SOURCE_CACHE_ROOT"
"$xtask" local-build run --set packages/sets/local-supported.toml \
  --source-cache-root "$KANDELO_SOURCE_CACHE_ROOT" \
  --output-root "$PWD/.scratch/kifs-release/products" --product kernel --jobs 1
"$xtask" dump-abi --check --kernel-wasm .scratch/kifs-release/products/kernel.wasm
"$xtask" check-program-baseline
"$xtask" partial-image shell bash coreutils --jobs 3
npm --prefix host run build
sdk/bin/wasm32posix-cc -O2 programs/kifs-capacity.c -o .scratch/kifs-release/guest.raw.wasm
scripts/run-wasm-fork-instrument.sh .scratch/kifs-release/guest.raw.wasm \
  -o .scratch/kifs-release/guest.wasm
"$xtask" stamp-abi-contract .scratch/kifs-release/guest.wasm
cargo test --locked -p runtime-core --target "$host_target" \
  --test kifs_redo_journal --test kifs_positioned
```

For the legacy and shipped reference arms, generate the same fixture-only
patch and the isolated cache recipe patch from these pinned revisions.
Apply the cache recipe while building the reference shell, then reverse
it. Apply the fixture patch after building the exact reference kernel and
host. Build the guest with the reference SDK. Use the candidate source,
projection and guest for the journaled arm.

```bash
reference=90962ea67f49af763babb7e402f3943d9ba28db9
git diff "$reference" 0adb58aa22 -- packages/registry/rootfs/build-rootfs-package.sh \
  > .scratch/kifs-release/reference-build.diff
git diff "$reference" e80ce7f19e -- \
  apps/browser-demos/test/fixtures/kifs-io-profile-worker.ts \
  apps/browser-demos/test/kifs-v3-guest.spec.ts \
  benchmarks/kifs-io-node-preload.mjs benchmarks/kifs-io-observer.mjs \
  benchmarks/kifs-process-rss.py host/test/fixtures/kifs-saved-shell-workload.ts \
  host/test/fixtures/kifs-v3-guest.ts host/test/fixtures/kifs-v3-shell.ts \
  host/test/kifs-v3-guest.test.ts programs/kifs-capacity.c \
  > .scratch/kifs-release/reference-timing.diff
```

The build patch SHA-256 is
`8da03c2eb5f27750ab5909aea271b3dea2a86f8d5fbaeb0e7ebc4066c9643a51`.
The timing patch SHA-256 is
`ff1d9059f31e35a0fa82cdc740dcf152f430c337b7205e8405650a5afa28b72e`.

```bash
export WASM_POSIX_RESOLUTION_POLICY=source-only-v1
export WASM_POSIX_SOURCE_ONLY_BINARY_ROOT="$PWD/local-binaries/source-only-v1"
export KANDELO_KIFS_BENCH_KERNEL="$PWD/.scratch/kifs-release/products/kernel.wasm"
export KANDELO_KIFS_KERNEL_SHA256=$(sha256sum "$KANDELO_KIFS_BENCH_KERNEL" | cut -d ' ' -f 1)
export KANDELO_KIFS_BENCH_GUEST="$PWD/.scratch/kifs-release/guest.wasm"
export KANDELO_KIFS_BENCH_PARTIAL="$PWD/local-binaries/partial"
export KANDELO_KIFS_BENCH_IMAGE_MODULE="$PWD/.scratch/kifs-release/products/kandelo_image_module_positioned32.wasm"
export KANDELO_KIFS_COMPARE=1 KANDELO_KIFS_COMPARE_WATCHES=all KANDELO_KIFS_V3_FIRST=0
# Choose exactly one arm in each launch.
export KANDELO_KIFS_COMPARE_ONLY=legacy
unset KANDELO_KIFS_BENCH_LIBRARY_FORMAT
# Shipped v3 uses COMPARE_ONLY=v3 and BENCH_LIBRARY_FORMAT=classic.
# Journaled v3 uses COMPARE_ONLY=v3 and BENCH_LIBRARY_FORMAT=journaled.
(cd host && npx vitest run test/kifs-v3-guest.test.ts \
  -t 'compares a saved package shell' --maxWorkers=1)
# Repeat for chromium, firefox and webkit. Close the profile between launches.
(cd apps/browser-demos && npx playwright test test/kifs-v3-guest.spec.ts \
  -g 'compares a saved package shell' --project=chromium --workers=1)
```

For the I/O cohort set `KANDELO_KIFS_IO_PROFILE=1` and
`KANDELO_KIFS_PROFILE_READS=1`. Preload
`../benchmarks/kifs-io-node-preload.mjs` through `NODE_OPTIONS=--import=…`
in the Node runner. The browser suite selects its I/O-observer worker
from the profiling flag. On macOS wrap the browser runner with
`benchmarks/kifs-process-rss.py --label <host-arm> --output <path> --`
to record aggregate descendant peak RSS. Keep the observer off for both
timing cohorts. Use the guest's `repeat-verify` results to check watch
delivery and contents. The timed bursts include their guest fsync calls.

Run the saved-media interruption, checkpoint retry and rollover checks
with the same freshly built artifacts. Run the OPFS checks once per engine.

```bash
(cd host && npx vitest run test/persistent-image-writer.test.ts \
  -t 'journaled Library|replays power cuts during|after worker termination' --maxWorkers=1)
for engine in chromium firefox webkit; do
  (cd apps/browser-demos && npx playwright test test/persistent-image-writer.spec.ts \
    -g 'OPFS recovers each interrupted|OPFS initializes and reopens' \
    --project="$engine" --workers=1)
done
```

The application comparison used the dev shell and these package and
image commands for each pinned revision. The output directory and image
manifest must come from the same revision as the running host code. Copy
the fixture patch to `.scratch/kifs-release/application-fixtures.diff`
before switching to `develop`.

```bash
app_root=.scratch/kifs-release/application
"$xtask" local-build run --set packages/sets/local-supported.toml \
  --product kernel --product platform-rootfs --product php \
  --product mariadb-vfs --product mariadb-vfs64 \
  --source-cache-root "$KANDELO_SOURCE_CACHE_ROOT" \
  --output-root "$PWD/$app_root" --jobs 8
"$xtask" partial-image wordpress bash coreutils --jobs 8
npm --prefix host run build
bash packages/registry/wordpress/setup.sh
cp "$app_root/kandelo_image_module32.wasm" local-binaries/

mkdir -p benchmarks/wasm .scratch/kifs-release/microprograms
outputs=()
for source in benchmarks/programs/*.c; do
  name=$(basename "$source" .c)
  sdk/bin/wasm32posix-cc -O2 -I"$PWD/sysroot/include/libdrm" \
    -I"$PWD/sysroot/include/drm" "$source" \
    -o ".scratch/kifs-release/microprograms/$name.raw.wasm"
  scripts/run-wasm-fork-instrument.sh \
    ".scratch/kifs-release/microprograms/$name.raw.wasm" -o "benchmarks/wasm/$name.wasm"
  outputs+=("benchmarks/wasm/$name.wasm")
done
"$xtask" stamp-abi-contract "${outputs[@]}"

git apply .scratch/kifs-release/application-fixtures.diff
export WASM_POSIX_RESOLUTION_POLICY=source-only-v1
export WASM_POSIX_SOURCE_ONLY_BINARY_ROOT="$PWD/$app_root"
export KANDELO_BENCH_WORDPRESS_PARTIAL_MANIFEST="$PWD/local-binaries/partial/partial.json"
env XDG_CACHE_HOME="$PWD/.scratch/kifs-release/app-source-cache" \
  npx tsx benchmarks/run.ts --host=node --rounds=3
npx tsx benchmarks/run.ts --host=browser --rounds=3
git apply -R .scratch/kifs-release/application-fixtures.diff
```

Keep the package build patch above scoped to the reference build. The
application fixture validates the partial image manifest and serves the
recorded image bytes to the existing browser benchmark entry points.
The [published fixture patch](2026-12-03-kifs-application-fixtures.diff) has SHA-256
`1647fa8b511f2c579d595d264fc0aab18b1b12e4a8c2e2d1bfa1bf913448c50a`.
The archived patch used during measurement has the same changes and a
space on otherwise empty context lines.

## Kandelo disk integration

The integration at `b075357b9279` removed the disposable journal option
and the abandoned single-flush benchmark code. The saved Library tests
now exercise checkpoint quota refusal, an interrupted activation write,
and a lost activation acknowledgement. They verify the predecessor redo
bytes, reopen the expected generation, and retry checkpointing.

The canonical `kernel` and `platform-rootfs` products were built with
`xtask local-build run` and a private resolver cache outside the
checkout. The ABI snapshot and supported-program baseline passed.
The serial runtime suite passed 4,215 unit, six positioned, and
33 journal tests with two unit tests ignored. The rebuilt host passed
type checking.

Eleven Node cases passed using `test/persistent-image-writer.test.ts`
and `test/kifs-v3-guest.test.ts` filtered by
`journaled Library|boots a Kandelo disk`. Both a positioned classic
volume and a journaled Library computer exported a bootable Kandelo disk.
The latter preserved the value visible at export after the source changed.
Six OPFS cases passed across Chromium, Firefox, and WebKit using the
saved-media commands above.

| Integration artifact | SHA-256 |
| --- | --- |
| `kernel.wasm` | `86f649e86e9614ae4ef7be5d4359d12fcc2fb1857b74a34cbf4cf10977946184` |
| `programs/wasm32/rootfs.kandelo-disk` | `82b729d36244d5c9f9a53679fb39c2e24835d0a99a55952e935ddf7a2fc8b64f` |
| `kifs-capacity.wasm` | `7d99f28c2926bdba30d9ff116ed393153003bde6025700af182c53b92f76c942` |
| `host/dist/node-kernel-worker-entry.js` | `1c2449c3798f5bfb576a19b74c9d0641864be92977c5c942b3f96572bfaa8849` |
