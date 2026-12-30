# Landing the first Node core-compatibility iteration

This page tracks landing PR #1832 (`node/core-compatibility`) on
`develop` as one batch with a rebase merge. Update the status column as each
step finishes. Campaign evidence (receipts, ledgers, closure records) stays in
the maintainer's retained `.context/node-core-b6/` tree; this page records
only the identities needed to find it.

## What lands

- **Families gated on Chromium.** Streams: 380 clean passes and one matched
  upstream known issue of 381. Async: 302 clean passes and 16 approved
  dispositions of 318 (12 matched upstream WPT statuses, two V8-only timer
  deferrals, and the two Async Hooks stack-overflow catch originals accepted
  as a platform difference).
- **Platform fixes the port needed.** VFS watcher indexing, tmpfs hard
  links, timestamp targets, directory inodes, wide dense-file positions and
  directory permissions; positioned I/O validation on both the vector and
  guest channel paths; IPv6 loopback, interface flags and hardware addresses;
  host retirement of interrupted exec replacements and canceled pthread
  Workers; release of Chromium's Node launch delay after exact worker
  retirement; libuv wide timestamps; the Toywasm interpreter core.
- **Engine and bridge.** The maintained SpiderMonkey patches and Node bridge
  changes behind the families above, including the opt-in interpreter frame
  budget, indexed Promise combinator frames, stack-exhaustion formatting
  through Node's error hook, and typed legacy addon registration (patch 0023).
- **Build.** Node's bundled OpenSSL, ICU, c-ares, Brotli, nghttp2 and simdjson
  as separately cached packages (`node-openssl`, `node-icu`, `node-cares`,
  `node-brotli`, `node-nghttp2`, `node-simdjson`). An engine or bridge change
  recompiles 234 Node units instead of 2,026.
- **Tooling.** The upstream core-compatibility survey runner in
  `scripts/node-core-survey`.

## Decisions on record

- **Stack-overflow catch originals accepted (2026-12-05).** JIT-less
  SpiderMonkey keeps interpreter frames on a heap stack, so JavaScript
  re-entered from native code gets fresh headroom and Node's
  `kFatalRethrowStackOverflow` recovery cannot fire. Engine patch 0051, which
  charged native frames to the frame budget, was withdrawn: any
  bytes-per-frame ratio only re-tunes which frame overflows first.
- **Full Kandelo verification runs on `develop`.** The maintainer runs the
  canonical build and the conformance suites after this batch lands. The
  landing worktree runs only Node-specific checks: package builds, the
  crypto/ICU/DNS/compression smoke comparison and the family closing runs.
- **Gates are re-run on the rebased head.** Rebasing changes `node.wasm`, so
  closing receipts from an earlier head do not carry over. A header-only
  `node.h` patch (0023) already changed it once.

## Already on develop

The rebase dropped the branch's versions of changes `develop` landed
independently: the SDK driver stamp locale fix, `SA_RESETHAND` and
`SA_NODEFER` (#1869), the shared fork function catalog, one-step fork resume
slot reservation, the semaphore deadline clock, #1802's watcher delivery and
the lazy-rootfs, SDK, file and DOS launcher fixture paths.

## Found while rebasing

- The Streams gate had passed on a candidate carrying two host commits that
  never reached #1832: releasing Chromium's two-second Node launch delay after
  exact worker retirement. Without them the spawnSync option validation
  original forks Node about a hundred times and overruns its deadline. The
  rebased series adds them as one host commit.
- `develop`'s #1849 ships the lazy Node bundle as a Zstandard frame plus
  `node-native.zip`. The survey runner now reads the payload identities from
  those assets.
- `develop`'s guest RSS turns `test-stream-readable-to-web` from an approved
  deferral into a pass.
- `develop` moved four commits while the gates ran (to `9c1c94398f`), so the
  series was rebased again. #1896 conflicted twice in
  `host/src/program/main.ts`: its import-failure guard and this series'
  startup permit are independent, so the resolution keeps both. #1897 changed
  libc, which rebuilt every package, so the gates ran again on the new head.
- `develop` then gained 29 commits (to `76333cff38`), including the Rust GPU
  stack, flat `MANIFEST` images, buffered stdio reads, the Kandelo configure
  host and deferred resources. The series rebased onto them without textual
  conflicts. The new package recipes already use the Kandelo CMake platform
  and toolchain. One collision git could not see: `develop`'s
  `/proc/PID/comm` and this series' `/proc/net/if_inet6` both took procfs
  entry type 26, so the two files shared an inode and a regular-file object
  identity. `if_inet6` now uses 27, and a runtime-core test checks that every
  listed procfs entry has its own inode and that readdir and stat agree.
- `develop` then gained 89 more commits (to `466083358d`), including #1817,
  which now carries only the `SECURITY.md` rule. `posix-status.md` conflicted
  on the `fstat()` row: the resolution keeps `develop`'s preferred I/O size
  and block wording from #1958 and appends this series' sentence about open
  directory descriptors. `develop` had also made the allocation diagnostics
  test supply the TLS reader, so that series commit was dropped and the
  series is 14 commits.

## Steps

| # | Step | Status |
|---|---|---|
| 1 | Record this plan on the PR branch | Done 2026-12-05 |
| 2 | Rebase onto `develop` as area commits on `node/core-compatibility-iteration-1`: merge the PR head into `develop` once, resolve the 13 conflicts, and split the result by area | Done 2026-12-05 as 14 commits; rebased again onto `9c1c94398f` on 2026-12-06 onto `76333cff38` on 2026-12-07, and onto `466083358d` on 2026-12-12 as 14 commits |
| 3 | Check the rebased tree against the PR head file by file; explain every difference as a `develop` change | Done 2026-12-05: 517 of 552 PR files match the PR head. The other 35 are three-way merges with `develop` changes, the dropped duplicates above, and two combined resolutions: vectored positioned I/O keeps the PR form, which covers the guest channel path as well as the vector path, and `posix-status.md` keeps `develop`'s rows plus the dense tmpfs limits |
| 4 | Node-specific checks on the rebased head: partial shell with `node-browser-bundle`, smoke comparison, export list | Done 2026-12-06: all 26 crypto, ICU, DNS, compression, HTTP/2 and `package.json` checks match a develop build except the expected `process.config` flags; exports only gain `develop`'s stack-guard symbols |
| 5 | Re-run the Streams and Async Chromium closing runs on the rebased head; `test-stream-readable-to-web` should pass with `develop`'s guest RSS | Done 2026-12-07 on `b2ac378829` (Chromium 159.0.8154.6, Node `215a7038`): Streams 380 clean passes and the matched known issue of 381; Async 302 clean passes and 16 approved dispositions of 318. All 98 Streams and 85 Async shard attempts finished cleanly. The same totals held on the earlier head `045e02a2e0` (Node `cd9a17b5`). The rebased build's 27 smoke results match the split build's. The later rebases onto `76333cff38` and `466083358d` change libc and the SDK, which rebuild every package; those `develop` changes and the procfs id fix are covered by the maintainer's verification on `develop` (step 9), not by these runs. |
| 6 | Decide how #1825, #1827 and #1831 (folded into this PR, still open) close | Done 2026-12-06: closed, each with a comment naming the series commit that carries it |
| 7 | Replace the PR head with the curated branch after maintainer review, keeping the old head on a backup branch | Done 2026-12-07: the old head `c7cd3f01d5` is kept on `backup/node-core-compatibility-c7cd3f01d5` |
| 8 | Rewrite the PR description to Purpose / Approach / Validation, naming the closure records | Done 2026-12-07 |
| 9 | Maintainer runs full verification on `develop` after the rebase merge | Maintainer |

## Known follow-ups

- Two builds of the same Node sources produced different `node.wasm`
  bytes (`0a33e3aa` and `cd9a17b5`). Find the non-reproducible input
  before relying on byte identity across rebuilds.
- #1872 was closed as superseded: this series accepts
  `--no-concurrent-array-buffer-sweeping`, and option names are normalized
  from underscores to hyphens, so the underscore spelling matches too. Its
  standalone option test was not carried; the flag is covered only by the
  upstream originals in the closing runs.

- Port `dea1017a33` (exact retirement during cold Worker preparation) from
  the Streams candidate. It is written against a different startup-admission
  interface than this branch's canceled-Worker retirement; the gates pass
  without it.

- `scripts/node-core-survey/shards` and `supplemental` commit 367 generated
  selection files. Decide whether to derive them at use time.
- Firefox, WebKit and Node-host family gates exist only for earlier
  revisions; the closing gate is Chromium.
- Next family after landing: Values (`node:path`, `node:buffer`, `node:url`,
  `node:util`).
