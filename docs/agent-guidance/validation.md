# Validation Contract

For a shorter contributor introduction, see
[Contributing](../../CONTRIBUTING.md#prepare-to-run-tests). This guide carries
the detailed evidence and agent workflow requirements.

Validation is evidence for a specific claim. Do not say "tests pass", "the
branch is complete", "the browser works", "ABI is fine", or "performance
improved" unless the evidence for that exact claim has been run and reported.

Use precise language:

- "I ran `X`; it passed."
- "I did not run `Y`."
- "This change is docs-only; I did not run runtime tests."
- "This is not fully merge-validated because `Z` remains unrun."

## Keep browser tests quiet

Automated browser tests must leave the speakers of the host system silent. Import
`test` from `apps/browser-demos/playwright-test.ts`, including in private
diagnostic specs. Its default worker policy silences the final Web Audio
output in test-owned pages and contexts, while guest PCM, worklets, analysers
and autoplay behavior remain available for testing. Do not mute the whole
computer or disable guest audio: either can disrupt a call or invalidate an
audio test. The policy also covers public HTML fixtures, persistent test
profiles, reused development servers and production previews.

Standalone package suites use `tests/playwright-test.ts`. Both entry points
share the same policy while using their runner's own Playwright installation.

Audible playback is an explicit opt-in with
`KANDELO_PLAYWRIGHT_AUDIBLE_AUDIO=1` inside the dev shell. Use it only when the
user explicitly wants speaker playback; sampling audio does not require it.

## Test fixtures must observe the actual contract

Wait for the operation's completion event or promise rather than a fixed
number of event-loop turns. For example, compiling a child Wasm module can
finish later under full-suite load; a spawn assertion should observe the
channel completion before checking its result. Keep a timeout so a missing
completion remains a visible failure. If there is nothing to wait for, the
system may lack an event it should have; see
[Wait for a fact, not for a time](debugging-and-posix.md#wait-for-a-fact-not-for-a-time).

The browser suites load Kandelo from Vite's development server, which serves
each module unbundled. They cannot show what a production bundle changes,
such as code the bundler removes. Test behavior that depends on object
lifetime or on a side effect nothing reads against a production build, as
`bundled-process-churn.spec.ts` does.

Select the intended terminal and observe its visible repaint before reading
rendered output. A hidden xterm can parse new output while its DOM still
shows old rows. For graphical Quit checks, verify automatic terminal
handoff, the launching foreground job's exit status, and process cleanup;
a prompt alone does not establish that contract.

Read terminal history through the terminal's actual scrolling UI. With
xterm 6, the retained `.xterm-viewport` element has no scrolling range;
assigning its `scrollTop` does not move the rendered rows. The browser
fixtures use Shift+PageUp/Down, observe each repaint and restore the live
bottom. Preserve missing-marker and no-guest-input controls when changing
that history reader.

A fixture that tests a particular resolution policy must select that policy
explicitly and restore every changed environment setting in `finally`.
Run it under the normal suite environment as well as in isolation. A legacy
mirror fixture and a source-only fixture intentionally admit different
files; inherited settings must not change which contract a test exercises.

SourceOnly admits only its selected package projection. Standalone local
fixtures such as `fbtest.wasm` and `epoll-pwait-sigmask.wasm` can therefore
be present on disk yet unavailable through `tryResolveBinary` under that
policy. Run the broad host inventory with its normal resolver environment,
and run SourceOnly consumer checks separately. If a targeted SourceOnly run
skips a local fixture, rerun it under the normal policy; the skip is not
evidence for the fixture's runtime behavior.

Also check the canonical image when switching back to the ordinary Node
runner. `resolveRootfsArtifact()` tries the `programs/rootfs.kandelo-disk`
package request first and falls back to `rootfs.kandelo-disk`, so an older
`host/wasm/rootfs.kandelo-disk` is used only when no package rootfs resolves.
Refresh it with `scripts/dev-shell.sh bash scripts/build-rootfs.sh` before
the broad host run. For a lazy artifact size mismatch, check the selected image and
executable identities and repair stale inputs. Do not relax size checks
or substitute unrelated executable bytes.

Conformance wrappers check their selected inventories, source checkouts,
sysroot and runtime artifacts before compiling or launching cases. A failed
preflight exits with a SETUP ERROR and no case totals. Node runtime suites
also validate the rootfs's deferred files. The browser wrappers validate the
image and tools their test page loads. Sortix's compile-only include suite
requires the source checkout and toolchain. A prerequisite lost during a run
is recorded as SETUP for affected cases. Run
`bash scripts/test-conformance-preflight.sh` to exercise these checks without
building products.
Browser exec fixtures must use Bash for `/bin/sh`, matching the normal Node
rootfs. Required-tool HTTP or body failures must stop fixture readiness;
missing tools are not a partially working conformance environment.
Retain host diagnostics separately from guest stdout/stderr in runner output.
Probe failing development modules on an isolated server: Vite can broadcast
an import-error overlay into every connected preview page.
Playwright gives its own Vite server time to close on SIGTERM so Vite can
release the verified asset snapshots it owns. The runner can force termination
if server shutdown exceeds that deadline.

A spec must not skip because a binary or image the supported build produces
is missing. Missing supported output is a build defect: fail with the reason,
as `gotoComputerOrSkip` and `gotoApp` in
`apps/browser-demos/test/support/kandelo-computer.ts` do. Keep skips for
documented optional content, such as network-fetched data or a product
outside `packages/sets/local-supported.toml`.

To run such specs against a partial image (`./run.sh partial`), set
`KANDELO_TEST_PARTIAL_IMAGE=1`. Then, and only then, a computer that image
lacks is skipped. A spec must not switch to the partial image, or skip,
because it noticed which images are built.

The kernel-memory ownership audit excludes the fork instrumenter's offline
JavaScript fixtures and `scripts/check-fork-memory-artifact.ts`: they create
private synthetic module memories, never views into a live kernel. Production
host sources, other scripts, and browser runtime fixtures remain in scope.
The import-free GLib/GTK callback source fixtures remain audited with exact
private-memory origin classifications. A direct awaited instantiate result
may bind only one static `instance` property (optionally renamed); unknown
or unstable bindings must still fail rather than lose authority tracking.

Keep authored-source audits separate from generated reports and private
worktrees. Exclude those evidence directories explicitly while retaining
production source. Report authorized deferred tests and unsupported cases
separately from failures; never silently narrow the enabled inventory to
make a suite pass. See [the validation reflection](../architecture-reflections.md#make-validation-observe-real-completion-and-policy).

Check HTTP requests where they reach Fetch. A wrapper that attaches a
proxy session can copy the browser's `Headers` object. Check final URLs,
header values, credentials, and referrer policy; copies do not replay a
test subclass's `append` calls. Preserve checks for dropped fields and
the order of repeated values.

Do not start or remove a Playwright route (`page.route`, `context.route`,
`unroute`) while a guest is running. In Chromium, turning request
interception on or off waits for every attached Worker to answer a
DevTools command. A guest process Worker blocked in `Atomics.wait` for a
syscall never answers, so the call never returns. Routes also miss the
service worker's own fetches: Chromium page routes do, and so does every
route in Firefox and WebKit. To make a computer's source image unavailable,
serve the page through `startPersistentImageSource`
(`apps/browser-demos/test/support/persistent-image-source.ts`) and call
`disableImage()`. To check that something is not downloaded again, count
it with a `request` listener on the browser context.

## Recorded failures and anomalies

`tests/baselines/` keeps failure evidence, not test allowances. See its
[recording workflow](../../tests/baselines/README.md). Record failures,
expected failures, unexpected passes, skips, timeouts, runner errors and
intermittent results; omit ordinary passes and success counters. Keep one
record per suite, host and selection. A newer main run with the same name
replaces it, and a PR that fixes every case in a record deletes it; never
replace a record with a different selection or shard. Existing conformance
expectation lists still own accepted failures and reasons.

Consult recorded failures before repeating an expensive main run. Compare
names, reasons, host, command and recorded commit; a known name alone does
not establish the same defect. If the evidence is insufficient, rerun only
the relevant failures on main through the normal build path. Historical
results must be described as historical. Records never turn a failed run
green, and there is no freshness check or merge requirement.

Use `KANDELO_TEST_REPORT_DIR` inside the dev shell to record JSON and
console output from each normal Vitest/browser suite process. Keep the
recorded exit code: JSON alone can omit Vitest unhandled errors.
Keep raw logs and record provenance: commit, date, selection/command,
host/runtime versions and load when available. Do not fill unknown historical
fields from today's environment. Treat load-related failures as anomalies
to investigate. Preserve observed retry outcomes and report mixed outcomes
as intermittent; do not select a favorable retry and call it a pass.

## Validation scope and suite selection

Do not use a narrow check to support a broad claim. A passing unit test does
not prove POSIX behavior. A passing Node/Vitest path does not prove browser
behavior. A passing browser demo does not prove ABI compatibility. A
micro-benchmark does not prove application performance.

### Browser engine coverage for shared runtime changes

For a shared kernel, VFS, ABI, or host-runtime change that affects browser
guests, run a focused browser test on Chromium, Firefox, and WebKit before
handing off the change. Choose a test that exercises the changed behavior in
a real guest on each engine. For an engine-specific path, include the
affected engine and exercise the shared path on the other engines as applicable.

For a Playwright spec, select `--project=chromium --project=firefox
--project=webkit`. For `xtask perf-program`, run the workload once per engine
with `--host browser --browser-runtime <engine>` for correctness coverage.
The Chromium app and conformance commands below keep their existing scope.
Use the focused three-engine check alongside the applicable suite.

Report the outcome for each engine, including skipped cases and the specific
reason an engine or guest configuration could not run. Identify the engines
used for performance measurements and limit performance claims to those runs.

Core validation surface:

| Suite | Command | Primary evidence for |
|---|---|---|
| Workspace Rust tests | `cargo test --workspace --exclude xtask --target <host-target>` | Any change under `crates/`: kernel, fork-instrument, shared, wasm-local-root-spill, and future workspace crates. `--target` is required because the default wasm32 target has no host runner; xtask has its own always-run suite. |
| Package-system automation tests | `cargo test -p xtask --target <host-target>` | `tools/xtask/**` changes: package resolver, binaries-dir placement, cache/output artifact validation, archive staging + canonical filename. The process import audit tests need both musl sysroots (`scripts/build-musl.sh`, also with `--arch wasm64posix`); the CI-shaped suite builds them first. |
| Runtime workaround repros | `scripts/dev-shell.sh bash scripts/ci-run-test-suite.sh runtime-workarounds` | Whether each confirmed outside defect still reproduces (registry: `tests/runtime-workarounds/`). Run it in the dev shell: the Bun repros judge the dev shell's pinned Bun version. |
| Host integration tests | `cd host && npx vitest run` | Host/runtime behavior |
| Browser app/runtime tests | `cd apps/browser-demos && npx playwright test --grep-invert "@slow" --project=chromium` | Browser host, UI, demo, service worker, VFS image behavior |
| Browser native filesystem contracts | `cd apps/browser-demos && npx playwright test test/native-rootfs-lazy.spec.ts test/rootfs-inspection.spec.ts --project=chromium --project=firefox --project=webkit` | Native lazy fetch/read/exec and live filesystem inspection, including Safari/WebKit |
| Browser asset check | `bash scripts/ci-check-browser-assets.sh` | Browser asset/import changes |
| musl libc-test | `scripts/run-libc-tests.sh` | libc, syscall, and kernel semantic changes |
| Open POSIX Test Suite | `scripts/run-posix-tests.sh` | POSIX API behavior |
| Sortix os-test | `scripts/run-sortix-tests.sh --all` | Broad POSIX/kernel regression coverage |
| Browser conformance | `scripts/run-browser-libc-tests.sh`, `scripts/run-browser-posix-tests.sh`, `scripts/run-browser-sortix-tests.sh --all` | The same suites through the browser host (Chromium) |
| ABI snapshot | `bash scripts/check-abi-version.sh` | ABI-adjacent changes |

The browser conformance wrappers start their own Vite server on a free
loopback port each run, so concurrent worktrees do not collide; set
`KANDELO_BROWSER_TEST_RUNNER_PORT` only to pin one (a pinned port that is
taken fails the run), inside `scripts/dev-shell.sh bash -c '...'`, since the
dev shell does not pass it through. A section whose browser runner cannot start counts
every test in it as an ERROR and fails the run;
`scripts/test-browser-runner-accounting.sh` checks that for all three
wrappers. The Node and browser Sortix runners share their expected
failures, failure reasons and expectation lookup through
`scripts/sortix-expectations.sh`, so an XPASS or a test that fails on one
host only is a host divergence to explain, not a list to edit.

For CI-shaped local runs, prefer:

```bash
bash scripts/dev-shell.sh bash scripts/ci-run-test-suite.sh <cargo-workspace|cargo-xtask|runtime-workarounds|vitest|browser|libc|posix|sortix> [group]
```

When adding, deleting, or renaming a Vitest file, update
`scripts/ci-vitest-evidence-classes.tsv` in the same change: add a row, delete
the row, or move the row to the new path and keep its class. Rows stay in byte
order (`LC_ALL=C sort`). Mark tests that need built package programs or images
as `prepared-product`; use `source-only` only when source and the current ABI
test fixtures are sufficient. A `source-only` test must not import
`host/src/shared/binary-resolver.ts` or a `prepared-product` test, even indirectly.
This keeps a passing source check from being mistaken for validation of an
older package binary.

`bash scripts/check-vitest-evidence-classes.sh` checks the registry in both
directions: every row names an existing test file, and every file a
CI-shaped Vitest run collects has exactly one row. Each failure names the file
and says whether to delete, move, or add a row. Every `ci-run-test-suite.sh
vitest` group runs this check before any test, and
`tests/package-system/vitest-evidence-classes.test.ts` runs it inside a plain
`npx vitest run`. Pull requests run it too: the targeted `test-classes` check
is selected whenever a test file, the registry, the check or
`host/vitest.config.ts` changes, because most Vitest files are not part of
per-PR CI.

Pull requests run the `source-only` files (`source-tests`), whatever they change
outside the documentation. Many of these tests read the source as text, or keep
lists of places in it that somebody has reviewed. A change that only moves lines
breaks them, and a search for callers does not find them. Run them before you
push; they need no kernel, package or image:

```bash
scripts/dev-shell.sh bash scripts/ci-pr-check.sh source-tests
```

The optional group reproduces CI's deterministic suite partitions. Vitest
accepts `1/2`, `2/2`, or `resource-isolated`; libc accepts
`functional-regression` or `math`; and Sortix accepts `include`, `basic`, or
`runtime`. Omitting the group runs the complete suite, including Vitest's full
test inventory and `--all` for Sortix. Vitest's complete run excludes each
file declared in `scripts/ci-vitest-resource-isolated-cases.tsv` from its main
worker and then runs every declared case in a fresh worker process. Each row
names a regex-safe identifier that occurs in exactly one test. Before excluding
a file, the runner checks its required prepared artifacts and requires the
identifiers to map one-to-one onto its full machine-readable
`vitest list --json` inventory. The inventory config leaves fixture compilation
to the run itself.

For direct Cargo commands, compute `<host-target>` with:

```bash
rustc -vV | awk '/^host/ {print $2}'
```

`scripts/ci-run-test-suite.sh` does not currently expose an `abi` suite; run
`bash scripts/check-abi-version.sh` separately for ABI-adjacent changes.

## Wasmtime smoke

Run `./run.sh build kernel` and ensure the wasm32 SDK sysroot with
`scripts/dev-shell.sh bash scripts/build-musl.sh --ensure`. In the dev shell,
run the smoke check with the kernel from that build:

```bash
bash scripts/test-wasmtime-smoke.sh "$(bash scripts/resolve-binary.sh kernel.wasm)"
```

The runner loads the production wasm32 kernel and a minimal VFS image with
Wasmtime. The SDK-built test program opens and reads the image, sleeps through
the kernel's parked-wait protocol, compares its thread and process CPU clocks,
and exits through the guest syscall channel. A second program starts, joins and
runs out of threads, which the native host starts with the same kernel calls as
the JavaScript hosts. A third uses a directory of the building machine, mounted
with `--mount`, through the same file imports as `extraMounts` on Node.
The host also plays its user: it pastes text, which the
test program takes from the clipboard device, and presses a key and a mouse
button, which it reads from the input devices.
The native adapter validates the ABI's read and write access directions and
the requested range in the guest's shared linear memory.
Missing imports trap when used. This is third-engine evidence for the tested
path. Keep it in candidate validation alongside Node and browser tests.

## Browser memory regression gate

Run `./run.sh test browser-memory` after changing shared-memory ownership,
memory ceilings, audio, framebuffer/graphics lifecycle, image composition,
or computer teardown. This standalone suite enters the declared dev shell,
prepares current browser products through the normal source build graph,
builds the host, and runs:

- Source-only browser protocol and message-probe checks, including negative
  cases for whole Wasm memories and tiny views into shared backing storage.
- The host memory-authority audit, memory budgets, bounded device buffers,
  futex retirement, exit-trap, generation, and teardown regressions;
  blocked-worker/pthread lifecycle checks on Node/V8 and Bun/JavaScriptCore.
- Four Doom → Quake → Freeciv → LÖVE → Cage → Sway → Sway/SFWBar → tmux + DOS → WordPress
  cycles in each of
  Chromium, Firefox, and WebKit, in one page per engine with the constrained
  memory profile. Games must render and reach running audio through trusted
  activation. Tmux must run two pane shells and leave a detached server
  alive alongside DOSBox playing Keen shareware for computer teardown.
  WordPress must serve Hello world. Reloads,
  runtime errors, forced teardown, unreviewed shared worker messages, and main-thread
  shared Wasm allocations fail the test.
- Process-memory churn in each engine: 600 short-lived constrained-profile
  memories, 20 at a time, through the browser kernel's allocator. On WebKit,
  ballast first leaves only an iOS-sized slice of the reservation pool free,
  so the engine refuses while retired memories await collection; every
  process must still get its memory, and the test fails if WebKit never
  refused.
- A check that each engine's answer to Playwright's `worker.evaluate()` in a
  Worker that has not yet yielded still matches the GPU-worker probe's
  `realmsInstrumented`. It fails when a Playwright upgrade's Firefox stops
  crashing there, so the probe can instrument Firefox again.

This gate owns its browser server on an automatically selected free port;
`KANDELO_PLAYWRIGHT_PORT` can pin one explicitly. Missing products or the
Quake archive fail the required run instead of becoming skipped coverage. Initial source builds can
take longer than ten minutes: use `scripts/agent-job` for the complete gate
when inputs are not already built. Later runs reuse the normal build cache.
The command is independent of whether GitHub Actions is enabled. The CI
browser unit tests run the protocol/probe checks, the shared source-only
host selection checks ownership and lifecycle, and the routine three-engine
smoke list includes the fast guest exit-trap regression.

Keep every cycle in the same persistent page and audio realm. Do not use
fresh contexts, page reloads, forced GC, or a new OS process between cycles:
those can erase the leak being measured. Declared shared-memory reservation
and live owners matter; low RSS alone does not establish reclamation. The
protocol type audit covers declared payloads; the runtime probe covers
actual messages, including dynamically typed RPC results. Neither replaces
tests that prove device storage is independent of guest memory.

Use a trusted keyboard gesture followed by an audio-state assertion for
switching fixtures. The production shell handles trusted keydown as well as
pointerdown. Awaiting a click on its transient Enable toast can instead wait
for a button that the pointerdown activation has already removed. Preserve
the running-state assertion, unchanged deadlines and actual audio consumers;
do not substitute an autoplay override or a direct page-side resume call.


Playwright WebKit is useful coverage, but is not native iOS Safari evidence.
For browser memory/lifecycle changes, also repeat the switching sequence in
native Safari when the user explicitly requests native desktop testing.
Computer-control permission and an installed browser alone do not authorize
agents to operate the user's desktop alongside them. Prefer the headless
Playwright gate by default; it requires no desktop-control permission. If
native testing is not requested, report that follow-up as not completed,
without treating desktop access as a merge prerequisite. For a native run,
enable audio through real user activation and report the OS/device or
simulator plus the exact cycles completed. If a graphics branch is
integrated afterward, rebuild and rerun against that
combined tree. Do not carry forward another branch's results as combined
validation. Extend the repeated sequence to launch any newly introduced
device consumer: a new KMS application needs a KMS launch in the cycle
alongside the existing framebuffer and web cases. These checks supplement
relevant POSIX/conformance suites.

## Local browser peer connections

The Chromium loopback WebRTC fixture needs both its launch flags and a
test-only microphone permission grant in every browser context. Include
the default page's context and each context created for an invitation.
The flag permits loopback candidates, while Chromium's permission filter
determines whether it exposes that interface. No media capture is needed.
Before changing signalling or guest sockets after a connection failure,
inspect the exchanged candidates and check the fixture's permissions.
Keep this grant in the local tests. Loopback checks prove local transport
and guest behavior; cross-computer and NAT routing need separate evidence.

## Node process-memory reclamation measurements

Resident set size (RSS) measures the whole Node process, including its
workers, compiled code, and allocator pages. A short rising window alone
does not identify a retained guest memory. For a reclamation failure, keep
the original samples and continue the workload in the same host. Compare
that trend with exact ownership and weak finalization records. Do not
clear a failure by restarting the host, forcing garbage collection, or
retrying until green. Check
that a deliberately retained-memory control still fails before changing
the measurement window or limits. The Node spawn-churn test uses 256
children with unchanged 2 MiB-per-child and 64 MiB late-growth limits.
See [the window calibration](../measurements/2026-10-20-process-memory-rss-window.md).

## Native build tools copied between checkouts

A copied `xtask` retains its compile-time repository root. Its authenticated
program-index source-context commands accept `--source-repo-root` and are
portable; ordinary package resolve/path/output-path and bootstrap commands
still use the compiled root. Before those build operations, compile the
current checkout's release tool with `cargo build --release -p xtask --target
<host-target>`, or use `run.sh`'s normal tool-freshening path. If native Cargo
target artifacts were copied too, first run `cargo clean --release -p xtask
--target <host-target>` in the destination checkout: Cargo can report that
copied executable as fresh while it still embeds the previous manifest root.
Verify the resolved package identity against the intended source before
bootstrapping. Merely setting `WASM_POSIX_XTASK_BIN` to a copied binary does
not select the current checkout.

Vitest fixture setup and SDK-fixture stamping honor the runner's prepared
`WASM_POSIX_XTASK_BIN` for index generation and ABI-contract stamping. Prepare
that tool through the current checkout's normal Cargo path before setting it.
An explicitly configured missing tool fails; it does not silently rebuild or
fall back to another executable. Without the override, fixture setup retains
its ordinary host-target Cargo invocation.
Prepare that tool before a browser test's clock starts. Preserve the SDK's
`sdk/.build` cache together with its copied sysroots, then run the normal SDK
ensures; otherwise preparing a new tool can re-key or replace core outputs.

## Playwright storage on macOS

The browser-demos Playwright configuration gives WebKit a
run-owned CoreFoundation home. WebKit's OPFS data can otherwise land in
`~/Library/WebKit/org.webkit.Playwright/WebsiteData`, outside the temporary
profile passed to `launchPersistentContext`. Removing that profile alone
does not reclaim those bytes. The run-owned home stays stable across browser
restarts in the same run and is removed after normal suite teardown.
Use owned persistent contexts for OPFS tests and inherit the project's launch
environment, as the existing persistence suites do. Computer boot also opens
the OPFS-backed computer library: use `test/support/persistent-page.ts`
for those page fixtures, preserving resolved viewport, density and launch
options. An ephemeral storage failure is not evidence about guest graphics. In the pinned macOS
WebKit runner, a new nonpersistent context can reject even
`navigator.storage.getDirectory()` with an `UnknownError`; a subsequent
cleanup request can then stall. Diagnose the fixture's storage access before
attributing that failure to filesystem recovery or masking it with retries.
Firefox and Chromium launch with the user's real home directory.
Playwright 1.65 and later bundle Firefox 159, which no longer needs a
substitute home to start on macOS 27 without Full Disk Access
([microsoft/playwright#42768](https://github.com/microsoft/playwright/issues/42768)).

WebKit also creates `FileSystemWritableStream*` staging copies in the macOS
temporary directory's
`com.apple.WebKit.Networking+org.webkit.Playwright` subdirectory. These are
file contents, not diagnostic logs. Changing `TMPDIR` does not redirect this
Darwin-managed directory; see
[WebKit's temporary-file implementation](https://github.com/WebKit/WebKit/blob/main/Source/WTF/wtf/cocoa/FileSystemCocoa.mm).
Teardown removes only matching regular,
single-linked, current-user files absent from the pre-run inventory. It
refuses cleanup while a Playwright WebKit process is running, checks open
descriptors with the macOS system `lsof`, and rechecks file identity before
unlinking. Inspection failures leave the files untouched and emit a warning.
It never sweeps the whole shared directory or the existing global data store.

Set `KANDELO_PLAYWRIGHT_KEEP_STORAGE=1` inside the dev shell to retain a run
for diagnosis. For a one-shot command, pass it after the environment boundary:
`scripts/dev-shell.sh env KANDELO_PLAYWRIGHT_KEEP_STORAGE=1 ...`.
Do not change the shared dev-shell keep-list just for this browser-runner
option: that script is a declared toolchain input to every package cache key.
A killed
runner cannot execute teardown, and concurrent WebKit runs may defer cleanup;
retained roots and preexisting shared-directory files need separate, explicit
inspection before removal. Do not delete an active browser's profile or OPFS
store to reclaim test space. This housekeeping does not change Kandelo's
persistence, durability or crash-recovery semantics.

Run-owned homes and browser temporary profiles now live below
`.scratch/validation-scratch/<run-uuid>/tmp` in the Git worktree. A runner
changes only its own `TMPDIR`. Retained local roots can be explicitly
released with `scripts/agent-job release <run-uuid>` after the runner exits;
removing the worktree removes these roots even if teardown was skipped.
A workspace manager may preserve `.context/` on archive, so browser storage
belongs in `.scratch/`. Existing registered roots under `.context/` remain releasable.
This does not redirect Darwin-managed staging files described above.

`rm -rf .scratch` must always work. macOS adds a `group:everyone deny delete`
access control entry to each standard directory it creates in a home, such as
`Documents`, `Downloads` and `Library`, and `rm -rf` then reports
`Permission denied` on directories you own. A run-owned home creates those
directories itself, because macOS leaves an existing directory unchanged. Do
the same for any new home placed under `.scratch/`. A root from an older run
can still hold the entry; clear it first:
`chmod -R -N .scratch && rm -rf .scratch`.

`npm run test:unit` includes the cleanup safety tests. On macOS, run
`npx playwright test test/playwright-storage.spec.ts --project=webkit` to
check real OPFS writes and strict reopen in the isolated home. That regression
is explicitly macOS/WebKit-only; other platforms and engines skip it.

## Waiting on long builds and suites

`./run.sh setup`, `local-build`, `build-musl.sh`, `build-programs.sh`, and
`xtask bootstrap` can run for more than 10 minutes, as can full Vitest,
Playwright, dEQP/graphics CTS, POSIX/libc-test/Sortix suites and benchmarks.
The same waiting rules apply to a peer workspace's build.
Full builds include compilation, fork
instrumentation, and artifact verification; their duration depends on
package cache reuse. In August and September 2026, agents spent about 12%
of their input tokens on poll turns and on cache rewrites after long blocking
calls. They also waited on `pgrep -f` patterns that matched the waiting shell
itself and never returned, and started second runs that broke the first.
`scripts/agent-job` removes those choices:

A run that fits in one Bash call, under the tool's 10-minute limit, needs
none of this. Run it in the foreground with output to a log file
(`cmd > .scratch/x.log 2>&1; echo exit=$?`): that is one call and no waiting
turns. For anything longer:

```bash
scripts/agent-job start -- ./run.sh setup   # prints a job id (run.sh enters the dev shell itself)
scripts/agent-job wait <id>      # up to 9 min; repeat only on the still-running wait-window notice
scripts/agent-job status [<id>]  # elapsed vs usual duration, local-build progress, live processes
scripts/agent-job result <id>    # exit status, [suite-health] lines, log tail
```

The command after `--` can take either of two forms, and both run exactly
as written:

```bash
# Several words: an argv, re-quoted so each word reaches bash unchanged.
scripts/agent-job start -- scripts/dev-shell.sh bash -c 'cd host && npx vitest run test/foo.test.ts'
# One quoted word: a shell string, run verbatim by bash -c.
scripts/agent-job start -- "scripts/dev-shell.sh bash -c 'cd host && npx vitest run test/foo.test.ts'"
```

Before 2026-10-02, the several-words form joined the words with plain
spaces and lost their quoting. The inner `bash -c` then received only `cd`,
and the rest ran outside the dev shell from the repo root. If a vitest job
log's ` RUN  v… <path>` line names the repo root instead of `.../host`, the
run used the wrong config and toolchain, and its results are invalid.

- **Interactive main sessions** start one `scripts/agent-job wait <id> --timeout 0`
  with Bash's `run_in_background: true` and `timeout: 7200000`. The
  7,000 s window leaves 200 s of margin below the 7,200,000 ms Bash
  background cap. Set `KANDELO_AGENT_WAIT_WINDOW_SECONDS` to an integer
  from 1 to 7000 to shorten the window. On a still-running notification,
  execute the printed `re-arm:` command exactly once with the printed
  Bash settings, then wait for the next notification. Use notifications
  alone, without manual polls or foreground wait loops.
- **Headless main sessions** repeat foreground `agent-job wait <id>`
  (540 s default). A subagent waiting on targeted work uses foreground
  `agent-job wait <id> --timeout 240`, one wait per Bash call, until the
  job finishes. Keep the explicit timeout on retries, including waits by
  peer id. Repeat only on the `agent-job: still running` wait-window
  notice. Keep the turn open while waiting. If an agent client yields a
  running terminal session, resume that session to collect the result.
  Use `agent-job wait` in place of Monitor, `until`, or `sleep` loops
  over status files or `agent-job list`.
- **Subagents** must not wait on whole-tree builds or full suites. A
  subagent's prompt cache was observed to expire after about 5 minutes,
  so long blocking calls can rewrite its whole context. Return other known
  long test and benchmark jobs to the parent too: report an existing job's
  id and command rather than starting a duplicate. Build what a subagent
  needs before dispatching it. A subagent that discovers it needs one reports the command
  back instead of running it. For targeted work it must finish itself,
  keep each blocking call below that cache boundary; a foreground command
  expected to exceed four minutes should use a job with 240 s waits.
- **Progress:** for `./run.sh setup`, `local-build`, and `build <target>`,
  `agent-job status` shows nodes done out of the total. Start them as
  `./run.sh …`, not under `scripts/dev-shell.sh`, which drops the events
  variable. `./run.sh local-build --plan` previews a build (cache hits,
  nodes to build, estimated time) before you start it.
  Use `status` for a specific progress question, not as a periodic waiter.
- **Locked runs:** `agent-job start` refuses a second locked run (vitest,
  prepare-browser, `run.sh test`, `ci-run-test-suite.sh`, `npm ci`, setup,
  local-build) in the same worktree while one is running. In particular,
  Vitest and prepare-browser race on program-index generation; serialize
  them and respect the refusal.
- **Stable inputs:** never mutate a tree while a job validates it. Mixed
  inputs invalidate evidence and can break program-index publication.
  Finish or stop the job before editing, then validate the final tree.
- **Browser server and evidence:** repository Playwright configs select a
  free loopback port per run and never reuse an existing server. Pin
  `KANDELO_PLAYWRIGHT_PORT` only when needed; an occupied explicit port
  fails loudly. Vite retains `--strictPort`, so losing the free-port probe's
  bind race also fails rather than moving silently to a different origin.
  The browser test server disables Vite's dev socket and dependency
  rediscovery so test pages keep their document state across host activity.
  Each run owns `test-results/<run-id>/artifacts` and default HTML, blob,
  JSON and JUnit reports beside it. CI uploads the enclosing `test-results`
  directory. Explicit `--output`, reporter options or reporter environment
  paths remain caller-owned: allocate a fresh directory for every process,
  including base/after runs. A unique worktree alone does not isolate two
  runs in that worktree. For `--last-failed`, explicitly select that run's
  artifact directory with `--output`; there is no shared last-run file.
- **Logs and scratch:** a job exports its private, retained
  `KANDELO_AGENT_SCRATCH_DIR` through the dev shell. For example, redirect
  inside the job with `> "$KANDELO_AGENT_SCRATCH_DIR/integ.log" 2>&1`.
  Every nested `agent-job start` gets a new directory, even if it inherits
  its parent's scratch variable. For short foreground runs, first allocate
  a fresh directory under `.scratch/` with `mktemp -d` and keep the returned
  path when reading the results. Never use fixed host paths such as `/tmp/integ.log`, or a
  shared `.scratch/check.log`, for concurrent runs. The job's own stdout
  and stderr are already retained in its `output.log`.
- **Evidence lifecycle:** keep evidence until it has been reviewed, then use
  `scripts/agent-job release <job-id|playwright-run-uuid>`. Bulk job output
  lives in `.scratch/agent-jobs/<job-id>`; Playwright scratch and reports also
  stay in the worktree. For a routine job whose entire success log and scratch
  are disposable, `start --discard-on-success` opts into automatic retirement
  on a later start or `tidy`, after all writers exit. Failed and unmarked runs
  remain; do not opt in for required qualification logs or source experiments.
  Exit status and bounded summaries remain after retirement.
  `cleanup` closes the current tree to new runs and
  refuses active writers. Use `reopen` if work will continue after cleanup.
  `gc --dry-run` previews reconciliation of removed worktrees and recovery
  of interrupted releases. UUID ownership prevents a reused worktree path
  from claiming old evidence; shared caches are outside this cleanup.
  These commands work independently of any editor or workspace manager.
  See [contributor cleanup commands](../../CONTRIBUTING.md#retain-and-clean-validation-evidence).
- **Suite environment:** `scripts/dev-shell.sh` clears outer variables
  outside its keep-list. Export suite variables inside `bash -c` when
  they must reach a test. `KANDELO_PLAYWRIGHT_PORT` is explicitly kept;
  exporting it inside is also safe:

  ```bash
  scripts/agent-job start -- scripts/dev-shell.sh bash -c 'export KANDELO_PLAYWRIGHT_PORT=5197; cd apps/browser-demos && npx playwright test'
  ```

  Omit the export for automatic selection; 5197 is only a pinned example.
- **Another workspace's build:** waiting on a build that another worktree
  is running is supported, and `agent-job` is
  the tool for it. Do not hand-roll a `kill -0 <pid>`, `pgrep`, or `sleep`
  loop on its process. Job records are computer-wide, so every command
  accepts a peer's job id:

  ```bash
  scripts/agent-job list --all               # every worktree's jobs: state, worktree, commit, relation to your HEAD
  scripts/agent-job status <id>              # its progress, worktree, and commit
  scripts/agent-job wait <id>                # same 540 s / exit-124 contract as for your own jobs
  scripts/agent-job wait --peer prepare-browser   # the one running job whose command contains the text
  ```

  - **Check the commit before relying on the build.** `list --all` shows
    each job's `HEAD`, with `*` when its tree had uncommitted tracked
    changes at start, and how that commit relates to yours: `same`,
    `N behind` (it built an ancestor of your `HEAD`), `N ahead` (a
    descendant), `diverged`, or `unrelated`; `-` means the job was
    started before commits were recorded. `status` and `wait` spell the
    same out, and list the uncommitted paths. Untracked files are not
    counted. Worktrees share the build cache, and its entries are keyed
    on build inputs. Once a peer's build finishes, your own run reuses
    whatever it built from the same inputs, so the closer its commit is
    to yours, the more your run can reuse.
    A peer's result alone does not validate your tree; run your own build
    or suite through the normal path after it finishes.
  - **`--peer <text>` never guesses.** When no running job's command
    contains `<text>`, or more than one does, it lists the candidates on
    stderr and exits 2; then wait on one by id. A job that itself exits
    2 also makes `wait` exit 2, so read the output.
  - **Pin retries to the resolved job id.** If a selector wait times out,
    use the id printed in `waiting on <id>` or run the `re-arm:` command.
    Never repeat `--peer`: the original can finish before the next call,
    so the selector can match a replacement job or miss the original's
    recorded result. Wait by id to retain that job's outcome.
  - The locked-run check is per worktree: a peer's `local-build` does not
    stop yours from starting. Choosing to wait on it is the agent's call.
- **Before a suite**, `cargo xtask check-artifact-closures` reports
  any program package whose artifact closure would fail to resolve with
  "Package artifact closure is incomplete". It takes a few seconds, and
  saves the minutes a suite would spend reaching the same error.
- **Results:** both `agent-job wait <id>` and `agent-job result <id>`
  report a completed job's exit status, log tail and `[suite-health]`
  lines. CLI exit 124 is reserved for a still-running job. When the job
  itself exits 124, both commands print `FAILED (exit 124)` and return
  CLI exit 1. A LOST result means the run failed to record completion.
  Search the saved log around relevant errors to diagnose a failure.
- **Every Vitest run** ends with a `[suite-health]` line. When many files
  fail to load, it groups them by the missing thing, so one line replaces
  scrolling hundreds of failure blocks. `WARN` means part of the suite did
  not run (a load error, unfinished worker, or zero tests). Unhandled errors
  and unfinished selected files make its verdict failed even if Vitest's
  callback reason says passed. Completed test and skip counts stay separate
  from pending work; intentional cancellation remains interrupted. Check
  discovered/run/skipped counts: zero tests or load failures cannot support
  a passing-suite claim.
- **Optional guard hook:** `.claude/hooks/wait-guard.py` denies the costly
  patterns as they happen. It blocks `sleep`-then-`tail` poll turns,
  `pgrep -f` waiters, and subagents running whole-tree builds or full
  suites. Subagent `agent-job wait` calls require an explicit positive
  literal timeout, at most 270 s total per Bash call; wait loops are denied.
  Use 240 s for scheduling margin, or return the long job to the parent.
  Main-session wait windows are unchanged. Every denial says what to do
  instead. It is opt-in.
  - **Install or update** with
    `python3 .claude/hooks/install-hooks.py --user` (all your sessions) or
    `--project-local` (this checkout only). It edits only its own entry,
    keeps a `.bak` of the settings file, and changes nothing when run again.
  - **Check for a stale copy** with `--check`, which exits 1 when the
    installed hook is out of date. `--uninstall` removes it. The installed
    hook also tells you itself, once per session, when the checkout you
    work in has a newer `HOOK_VERSION`.
  - **Automatic maintenance after opting in:** main agents fetch
    `origin main` and run
    `python3 .claude/hooks/install-hooks.py --user --update-from-main`
    at task start and after merging a hook change. Do this directly,
    without handing the command back to the user. It skips absent
    installations, never downgrades, serializes concurrent agent updates,
    and takes both the hook and installer from fetched `origin/main`.
    It never promotes feature-branch code into the user hook. Existing
    unversioned copies predate v3 and are eligible for an update.
    Project-local installations already follow their checkout.
  - **Changing the hook:** bump `HOOK_VERSION` in `wait-guard.py` with any
    change to a rule or message. The merging agent refreshes an existing
    user installation from main and verifies it with `--user --check`
    from the merged revision. Initial installation remains opt-in.
  - **Scope:** the hook acts only in checkouts that contain
    `scripts/agent-job`.

Whether each of these helps is measured, with a rule for keeping or removing
it, in `evals/build-waiting/README.md`.

## Preparing a fresh checkout or worktree to run the suites

The Vitest, browser, libc, posix, and sortix suites need built artifacts and
submodules that a fresh checkout — and every new `git worktree` — does **not**
inherit. This project builds everything locally; no CI status check
pre-materializes these artifacts for you. Missing artifacts surface as `Binary
not found: …/kernel.wasm` (or a program `.wasm`), `sysroot not found`, or
`libc/musl/src: No such file`. These are not "cannot validate" conditions, and
they are not a reason to stop short of a goal (running a suite, reproducing a
failure, or validating a branch before a merge). Building what a task needs is
part of the task. Build what is missing:

1. **Submodules** (musl, Rust libc, libc-test, os-test) — worktrees do not check them out:
   ```bash
   git submodule update --init --recursive
   ```
   If `libc/musl` exists but is not a valid checkout (a stray dir from a partial
   build blocks the clone), reset it: `rm -rf libc/musl && git submodule update
   --init libc/musl`.
2. **Kernel wasm + host + rootfs + musl sysroot** — `./run.sh setup --all`
   checks both musl sysroots, rebuilding missing, stale, or altered core
   outputs and refreshing the graphics archives, then builds the
   kernel, every supported package, and the rootfs, producing
   `local-binaries/source-only-v1/kernel.wasm` (the binary resolver prefers
   the published tree over `binaries/`) and `host/wasm/rootfs.kandelo-disk`.
   The default rootfs records lazy-file sizes from that same published
   tree, including the programs' ABI-contract stamps:
   ```bash
   scripts/dev-shell.sh ./run.sh setup --all
   ```
   Without `--all`, setup builds only what the VFS products and the browser
   app demand, which is enough for `./run.sh browser` but leaves out the
   test-only packages the suites load (wasm64 libraries, the libevent and
   MariaDB test programs, `dash`, ...). `./run.sh test` builds `--all` itself.
   **Before a full test run that does not start with `./run.sh test`, run
   `./run.sh setup --all` or `./run.sh local-build --all`.** Many tests skip
   when their program is missing, so an incomplete build looks clean.
   `--all` leaves out the packages under `[[exclusions]]` in
   `packages/sets/local-supported.toml`. Three of them have tests that
   otherwise skip: dbus, quickshell and `kandelo-rust-sdk`. Add each with
   `cargo xtask build-deps --binaries-dir "$PWD/binaries" resolve <name>`.
   This uses another cache than `local-build`, so the Rust SDK builds LLVM and
   rustc again there, which takes hours.
   To check just the wasm32 core SDK after editing libc inputs:
   ```bash
   scripts/dev-shell.sh bash scripts/build-musl.sh --ensure --core-only
   ```
3. **Node dependencies** — `node_modules` are per-checkout, and both the repo
   root (the conformance runners load `tsx` from root) and `host/` are needed.
   `./run.sh setup` and `./run.sh local-build` already run the root `npm ci`
   when root `node_modules/` is missing or out of sync with
   `package-lock.json` (sealed package builds such as rootfs and shell run
   `node_modules/tsx` but never install it themselves); `host/` is separate:
   ```bash
   npm ci            # root — provides tsx used by run-sortix/posix/libc-tests.sh
   (cd host && npm ci)
   ```
4. **Package artifacts the suites load** — program `.wasm` files and VFS
   images. `setup --all` source-builds the supported graph declared in
   `packages/sets/local-supported.toml` into `local-binaries/source-only-v1/`.
   It does not build excluded packages or dormant standalone images such as
   `mariadb-vfs`. If a selected test loads one, resolve that
   recipe through the normal package resolver for its declared architecture.
   There is no separate fetch step. (`scripts/fetch-binaries.sh` was deleted when binary resolution became
   local-first; do not look for it. A single package can be resolved on demand
   with `cargo xtask build-deps resolve <name>`, which prefers the per-user
   cache and falls back to a source build.)
5. **Program and test-fixture binaries** under `local-binaries/programs/` and
   `local-binaries/test-fixtures/` — `scripts/build-programs.sh` emits these,
   and several Vitest cases load them directly. The `exact-abi-source` suite,
   for one, reads these program fixtures:
   `local-binaries/programs/wasm32/{exec-child,vfork-lifecycle}.wasm` and
   `local-binaries/test-fixtures/wasm32/login.wasm`. Without them
   `exec-state-tracking`, `spawn-*`, `vfork-production-mechanism`, and
   `demo-login-image` fail with `ENOENT`/`existsSync === false` that has nothing
   to do with your change. The same script builds `hello64.wasm`, the LP64
   program the `wasm64` cases need and that `./run.sh setup` does not build:
   ```bash
   scripts/dev-shell.sh bash scripts/build-programs.sh
   ```
   `./run.sh setup` already builds the wasm64 sysroot (its bootstrap step plan
   runs `sysroot64` unconditionally, alongside the wasm32 `sysroot`). If the
   wasm64 sysroot needs checking separately from setup:
   ```bash
   scripts/dev-shell.sh bash scripts/build-musl.sh --ensure --core-only --arch wasm64posix
   ```

**Iterating on a few packages first (the default for package work).** Steps
2, 4 and 5 build the whole supported graph. When the task is porting or
iterating on one or a few packages, compose a
[partial image](../package-management.md#partial-images) carrying the rootfs
base and only those packages instead, and tell the user you are doing so
(see [Partial images are development builds](packages-and-builds.md#partial-images-are-development-builds)):
```bash
scripts/dev-shell.sh ./run.sh partial shell <pkg> [<pkg>...] [--with-tests]
./run.sh browser --partial
```
That builds the kernel, the SDK, the rootfs closure and the named packages,
and skips the test fixtures of step 5. It supports claims about the named
packages on the base image only: "the shell works", "the browser works" or
"the suites pass" still need the full build above and the suites run
against it. Name the partial image in the report when it is the evidence.

After that the full suites run. Do **not** report "I can't run Vitest / the
conformance suites / the browser" because a fresh worktree lacks artifacts —
build them with the steps above, then run the suite and report the real
result. If a suite genuinely cannot run (no network for a package source
download, no display for browser tests, etc.), name the exact step that failed
and why; that is different from validation being impossible.

Sortix's upstream suite contains filenames that differ only by case, such
as `PRIX16.c` and `PRIx16.c`. On a case-insensitive filesystem, a checkout
can overwrite one with the other and appear dirty immediately. Use a
pristine checkout at the pinned submodule commit on a case-sensitive
volume, and run the normal suite with that source root:

```bash
scripts/dev-shell.sh env KANDELO_SORTIX_SOURCE_ROOT=/absolute/os-test \
  bash scripts/ci-run-test-suite.sh sortix
```

The runner keeps its build directory below the selected source root;
SDK, kernel, overrides, and runtime still come from the current worktree.
The browser wrapper uses the same override:

```bash
scripts/dev-shell.sh env KANDELO_SORTIX_SOURCE_ROOT=/absolute/os-test \
  bash scripts/run-browser-sortix-tests.sh --all
```

Both wrappers fail when a requested suite discovers no tests. After changing
source selection or accounting, run:

```bash
scripts/dev-shell.sh bash scripts/test-sortix-source-root.sh
```

It exercises both real wrappers with the current SDK, a source path containing
spaces, a refused compilation, and empty include/runtime suites. These controls
do not replace upstream conformance.

Before blaming a suite failure on your change, confirm it actually is your
change: a few package/demo tests (e.g. the Erlang `ring` benchmark) can fail for
environment or artifact reasons unrelated to a given diff. Reproduce the failure
on a pristine `origin/main` build of the same artifact before attributing it,
for example in a second worktree at `origin/main` provisioned with its own
artifacts, and re-run the one test there. Report a pre-existing failure as
pre-existing, not as your regression.

After editing kernel Rust, rebuild the kernel before the Vitest/conformance
suites. They resolve `kernel.wasm` through the binary resolver, whose first
tier is the SourceOnly projection, `local-binaries/source-only-v1/kernel.wasm`
(not `local-binaries/kernel.wasm`), so a stale projection silently runs your
OLD kernel code. The supported paths:

- `./run.sh setup` rebuilds everything the change makes stale. This is the
  path for a merge-candidate tree.
- `./run.sh build kernel` rebuilds only the kernel package and re-pins it in
  the projection (about four minutes). Kernel cache keys feed other packages'
  keys, so it also drops every product built against the previous kernel
  from the projection (`rootfs`, `shell`, the desktop and SDK images, and
  the images built inside a Kandelo computer such as `nethack`, `lamp` and
  `wordpress`; it lists each "dropping ... from the published projection").
  Node Vitest and the conformance runners, which need only the kernel,
  programs, test fixtures and `host/wasm/rootfs.kandelo-disk`, run immediately;
  browser specs and demos need `./run.sh prepare-browser` (or setup) first.
  Pass `KANDELO_CACHE_GC_AUTO=0` if the shared cache must not be collected
  during the build. If its musl freshness check rebuilds a sysroot, rerun
  `scripts/build-dri-stubs.sh` (and with `--arch wasm64posix`) so `-lgbm`
  and `-ldrm` resolve again.

Copying a `cargo build` output over the projection's `kernel.wasm` does not
re-pin it. Under `WASM_POSIX_RESOLUTION_POLICY=source-only-v1` (the browser
and SourceOnly runs) the projection authority's size and digest check
rejects the swapped file. The default Node policy resolves it without that
check, which is enough for a diagnostic kernel (for example one built with a
cargo feature) in a Node-only experiment; restore the pinned bytes
afterwards and never use such a run as evidence for the browser or for the
shipped kernel. Setup also checks musl freshness;
after editing libc inputs, rebuild linked programs and fixtures through the
normal setup/program paths. (`bash build.sh` still works as a deprecated
delegator to `./run.sh setup`.)

The table names primary evidence, not a universal checklist. Choose the suites
that support the claim you will make, broaden coverage when a change crosses
contract boundaries, and report anything relevant that was not run.

Runtime/kernel changes are not fully validated until the relevant conformance
suites have been considered. If a change touches syscall behavior, process
lifecycle, memory layout, fd semantics, VFS semantics, signals, libc glue, or
ABI-adjacent code, do not stop at unit tests and Vitest.

Browser-facing fixes are not complete from code reasoning alone. Use browser
tests where possible and manually verify user-visible browser demo fixes with:

```bash
./run.sh browser
```

## Preserve compiler APIs during tooling upgrades

Some source audits inspect syntax trees through TypeScript's JavaScript API.
A working command-line compiler does not prove that API is available.
Before a major compiler or parser upgrade, check the upstream migration guide
and run the source audits as well as type checks and browser builds. Use the
upstream compatibility package when an API consumer still needs it. Select
parser language options from each file's extension: a `.ts` generic function
is not JSX, while `.tsx` admits JSX. Never skip source files that fail to parse
just to make an upgrade pass.

Run the upgraded compiler on each project's real configuration to catch
removed options. After changing a path setting, verify that its explicit
aliases still resolve. When a project already has type errors, compare
diagnostic locations and codes with the old compiler and original
configuration. Report the remaining errors separately from new ones.

When a test inventory proves exact case coverage, collect the tests at
runtime. Vitest 5's static listing can omit titles built from imported
constants and cases generated by `test.each`. Use `vitest list
--no-static-parse` for case inventories and retain the one-to-one comparison
with the enabled cases. Listing filenames statically is still suitable when
only the file inventory is being checked.
