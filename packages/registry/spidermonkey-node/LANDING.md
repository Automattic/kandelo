# Landing the first Node core-compatibility iteration

This page tracks landing draft PR #1832 (`node/core-compatibility`) on
`develop` as one batch with a rebase merge. Update the status column as each
step finishes. Campaign evidence (receipts, ledgers, closure records) stays in
the maintainer's retained `.context/node-core-b6/` tree; this page records
only the identities needed to find it.

## What lands

- **Families gated on Chromium.** Streams: 380 clean passes and one matched
  upstream known issue of 381. Async: 301 clean passes and 17 approved
  dispositions of 318 (12 matched upstream WPT statuses, two V8-only timer
  deferrals, one RSS deferral, and the two Async Hooks stack-overflow catch
  originals accepted as a platform difference).
- **Platform fixes the port needed.** SDK driver stamp independent of locale;
  semaphore deadline clock; VFS watcher delivery, tmpfs hard links, timestamp
  targets, directory inodes, wide dense-file positions and directory
  permissions; positioned I/O offset validation; one-shot signal dispositions
  (`SA_RESETHAND`); host retirement of exec replacements and canceled pthread
  Workers; fork resume table growth.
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

## Steps

| # | Step | Status |
|---|---|---|
| 1 | Record this plan on the PR branch | Done 2026-12-05 |
| 2 | Rebase onto `develop`: drop merge commits, drop commits `develop` already carries (#1802), squash follow-up fixes into the commits they fix, give every subject an `Area: Purpose` title, resolve the conflicts (13 files, including `crates/runtime-core/src/syscalls.rs` and the host fork catalog) | In progress |
| 3 | Check the rebased tree against the PR head file by file; explain every difference as a `develop` change | Pending |
| 4 | Node-specific checks on the rebased head: partial shell with `node-browser-bundle`, smoke comparison, export list | Pending |
| 5 | Re-run the Streams and Async Chromium closing runs on the rebased head; `test-stream-readable-to-web` should pass with `develop`'s guest RSS | Pending |
| 6 | Decide how #1825, #1827 and #1831 (folded into this PR, still open) close | Pending |
| 7 | Replace the PR head with the curated branch after maintainer review, keeping the old head on a backup branch | Pending |
| 8 | Rewrite the PR description to Purpose / Approach / Validation, linking the closure records | Pending |
| 9 | Maintainer runs full verification on `develop` after the rebase merge | Maintainer |

## Known follow-ups

- `scripts/node-core-survey/shards` and `supplemental` commit 367 generated
  selection files. Decide whether to derive them at use time.
- Firefox, WebKit and Node-host family gates exist only for earlier
  revisions; the closing gate is Chromium.
- Next family after landing: Values (`node:path`, `node:buffer`, `node:url`,
  `node:util`).
