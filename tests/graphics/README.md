# Graphics conformance provenance

## Current upstream suite entry points

The `graphics-cts` package builds the original pinned upstream `deqp-egl`,
`deqp-gles2` and data through the SDK/package resolver, linked to the Rust
GL driver (`crates/kandelo-gl`) through the SDK sysroot's `libEGL` and
`libGLESv2` (see its [README](../../packages/registry/graphics-cts/README.md)).
The recorded executable inventories contain 4,117 EGL cases and 19,825 GLES2
cases. Enumeration is not assertion execution. The
[upstream coverage map](../../docs/graphics/cts-coverage-v1.md) links 92 case
families to baseline areas, preserves inventory hashes and keeps conditional
extension/configuration applicability distinct from missing work.

`scripts/run-graphics-cts.sh` (below) runs the complete suites, chunked, in
headless Chromium, Firefox and WebKit. Results are recorded in
[`docs/graphics/kgpu-conformance.md`](../../docs/graphics/kgpu-conformance.md).
Selected groups are not full graphics conformance or formal certification.

## Complete chunked upstream runs

`scripts/run-graphics-cts.sh` runs the complete upstream `deqp-gles2`
(19,825 cases) or `deqp-egl` (4,117 cases), or any part of it, in one
browser engine with one command. It only runs normally packaged artifacts
(`graphics-cts` package outputs, `kernel.wasm` and the GPU executor);
provision them first as for any suite. Each chunk boots a kgpu display
computer with a memory group and launches the package's grouped outputs;
Node has no WebGL 2 renderer for the driver, so it is not a CTS host.

```sh
# Complete suites, one command per suite and host
scripts/run-graphics-cts.sh gles2 chromium
scripts/run-graphics-cts.sh gles2 firefox
scripts/run-graphics-cts.sh gles2 webkit
scripts/run-graphics-cts.sh egl chromium
scripts/run-graphics-cts.sh egl firefox
scripts/run-graphics-cts.sh egl webkit

# Selectors and strict mode
scripts/run-graphics-cts.sh gles2 chromium functional.fbo --strict
scripts/run-graphics-cts.sh gles2 webkit functional.negative_api,info
scripts/run-graphics-cts.sh gles2 firefox negative-state      # earlier selectors still work
scripts/run-graphics-cts.sh egl chromium functional          # every functional family

# Rerun only named chunks of an earlier plan's selection
KANDELO_CTS_CHUNKS='dEQP-EGL.functional.sharing#004' scripts/run-graphics-cts.sh egl chromium functional.sharing
```

Selectors: `all` (default); a top-level group (`accuracy`, `capability`,
`functional`, `info`, `performance`, `stress`); any family of the
[coverage map](../../docs/graphics/cts-coverage-v1.md), with or without the
suite root (`functional.fbo`, `dEQP-EGL.functional.image`, `info.vendor`);
the earlier GLES2 selectors `negative-state`, `negative-api` and
`color-clear`; or a comma-separated union. The expected cases come from the
recorded executable inventories in `cts-inventory/`, verified against the
coverage map's SHA256 values, so a case the executable never runs is reported
as Missing instead of disappearing.

Chunks never cross a family and hold at most 100 GLES2 or 50 EGL cases
(`KANDELO_CTS_CHUNK_SIZE`). Each chunk is its own Playwright test and page,
and each attempt boots a fresh kernel from
the same image. The chunk's cases go to dEQP through
`--deqp-caselist-file`. Every run passes `--deqp-visibility=hidden`: a
`gbm_surface` is never on a screen, so the default `windowed` visibility would make every dEQP-EGL window case (and
the GLES2 render target) NotSupported. The attempt deadline follows dEQP's
own progress: upstream `tcuTestSessionExecutor.cpp` prints `Test case
'<path>'..` on stdout as it enters each case, and
[`cts-progress.mjs`](cts-progress.mjs) gives the guest
`KANDELO_CTS_ATTEMPT_BASE_MS` (default 60 s) to reach its first case and
`KANDELO_CTS_CASE_MS` (default 600 s) from each case line to the next. A
flat per-attempt budget (formerly 60 s + 10 s per case) charged every case
alike, so one legitimately slow case exhausted a chunk that was still
progressing. A case that exceeds the per-case limit, or a guest that never
reaches a case, still expires: a hang fails loudly. Some cases are slower
than the default limit: dEQP-EGL
`performance.gles2_shared_render.*_small_call` issues 1.2 million draw calls
per case, and `egl_image.1_thread_1_context_small_call` passed in 35.6
minutes in headless Chromium, so running that family to completion needs
`KANDELO_CTS_CASE_MS=2700000`. If the guest exits abnormally or that
deadline expires while a case's `#beginTestCaseResult` is open, that case is
Crash or Timeout, the attempt records the deadline evidence (cases entered,
last case, time since it began), and the chunk resumes after it in a fresh
kernel (`KANDELO_CTS_MAX_ATTEMPTS`, default 8). Without such an open case
nothing can be attributed. dEQP can still end a session early after
finishing a case: a ResourceError sets `terminateAfter`
(`tcuTestSessionExecutor.cpp`), and a failed threaded case can abort the
program from its deinit. An abnormal attempt that finished at least one case
resumes after the last finished case, as upstream harnesses relaunch dEQP;
the finished rows keep their verdicts and the chunk stays in
`crashedChunks`. An attempt that finished nothing leaves the remaining cases
Missing, since a retry would only repeat it. A lost page
or host loses only that chunk. Exit status 1 is not abnormal when dEQP's
own evidence explains it: upstream `tcuMain.cpp` exits with `EXIT_FAILURE`
after a completed session in which any case failed, so an attempt whose QPA
ends in `#endSession`, accounts every case with a complete record and
contains a failed status (anything but Pass, NotSupported, QualityWarning,
CompatibilityWarning, CapabilityWarning or Waiver) is a normal completion,
and its Fail rows already carry the verdict. Any other nonzero exit,
including exit 1 without that evidence, stays abnormal.

Each run writes, under `KANDELO_CTS_OUT` (default
`.scratch/graphics-cts-runs/<suite>-<host>-<time>/`):

- `plan.json`: the selected cases and chunks;
- `<host>/<chunk>.json`: per-case rows, attempts, outcomes, crashed case,
  page/console/host diagnostics and artifact SHA256s;
- `<host>/qpa/<chunk>.attempt<N>.qpa`: the raw upstream log of each attempt;
- `summary.json`: Pass, Fail, NotSupported, QualityWarning,
  CompatibilityWarning, Crash, Timeout and Missing (plus any other upstream
  status verbatim) per engine and per family, every chunk with a crash,
  deadline or absent result (`crashedChunks`: chunk, attempt, case, reason),
  and accounting errors (unexpected, duplicate or mismatched cases);
- `cases.tsv`: engine, chunk, family, case, status, attempt and detail for
  every planned case.

Statuses are never upgraded: NotSupported, warnings and Missing stay as they
are. Without `--strict` (or `KANDELO_CTS_STRICT=1`) the exit status reports
only runner failures; a chunk without a result file counts as Missing. With
`--strict` the run also fails on any Fail, Crash, Timeout or Missing, on any
other non-passing upstream status (ResourceError, InternalError, ...) and on
any accounting error. NotSupported, QualityWarning, CompatibilityWarning and
CapabilityWarning do not fail strict mode; they remain visible per family.

`node --test tests/graphics/cts-plan.test.mjs tests/graphics/cts-accounting.test.mjs`
are the source-only checks of selection, chunking and accounting.

Exact case selectors use the same pinned inventory as family runs. Pass a full
case name (or omit `dEQP-GLES2.` / `dEQP-EGL.`), and combine names or families
with commas. Unknown names and partial leaf prefixes fail before a browser is
started. This supports focused failed-case checks without changing the complete
`all` inventory, verdict accounting or case deadlines.

## Native glue unit suites

One command runs all native tests of this directory (`run-*`), or those that
you name. It takes the tools and the sources of libdrm and Wayland from our
locked nixpkgs, and refuses them if our packages have other releases:

```bash
scripts/run-graphics-native-tests.sh
scripts/run-graphics-native-tests.sh gbm-unit wayland-window-unit
```

The targeted PR checks run it when these libraries or tests change. The
sections below say what the single scripts check, and how to run one with
sources of your own.

Native Wayland window descriptor ownership, resize rollback and final
buffer cleanup have a separate device/protocol-double regression:

```bash
scripts/dev-shell.sh bash tests/graphics/run-wayland-window-unit.sh /path/to/installed/wayland-protocols/stable/linux-dmabuf/linux-dmabuf-v1.xml
```

This check uses the provisioned SDK headers and dev-shell wayland-scanner.
The optional XML argument defaults to its installed path under sysroot.
Optional arguments 2 and 3 select private, verified Wayland and libdrm source
roots for headers when the SDK has not installed the Wayland headers yet.
It executes the actual native-window C source with UBSan; it does not run
Wayland peers, normal guest artifacts or a compositor.

The normal libwayland recipe appends a private connection/proxy lifetime
bridge to its pinned upstream client translation unit. Wayland identities
never wrap or repeat. Public disconnect revokes native admission immediately;
actual connection storage remains owned through native-window/EGL cleanup.
The native window holds its original surface proxy, independently of the
public proxy/window lifetime, and validates handles by registry membership
before accessing their storage. Resize rollback preserves the accepted
allocation without restoring a concurrently revoked public window.

`run-wayland-client-unit.sh` checks the real upstream client, closure and
socket code plus that bridge. Supply the normal resolver's immutable
Wayland source archive; the runner rechecks its manifest SHA-256 before
private extraction:

```bash
scripts/dev-shell.sh bash tests/graphics/run-wayland-client-unit.sh /path/to/resolver/source-archive/payload
```

Its real socket-pair case validates attach/damage/commit encoding, both
surface-destroy/disconnect orders, deferred descriptor cleanup, invalid
pointers, stale identities and identity exhaustion. The window-double case
also rejects buffer-params proxy allocation failure during creation and
resize, checks exported descriptor cleanup, and destroys the public window
during successful and failed retargeting.

The separate actual-GBM source fixture resolves current public DRM headers
through the normal source-only libdrm package and uses a DRM allocation
double. It does not require a legacy libdrm install in the SDK sysroot.
It verifies live metadata, format/usage,
foreign/protected-page pointers, unchanged output on rejection, retirement
and cleanup after partial constructor failure. It also checks device-file
retention through public device destruction, with UndefinedBehaviorSanitizer
by default. Set `MallocScribble=1` for the allocator-poisoning control on
macOS. An optional Git reference builds that historical GBM source against
the same current harness; the native process has a 30-second deadline:

```
scripts/dev-shell.sh bash tests/graphics/run-gbm-unit.sh
```

`run-gbm-unit.sh` compiles actual GBM source with a native DRM allocation
double under UBSan. It checks live native handles, allocation rollback,
modifier pointer/count validation, layout rejection before allocation,
linear plane-count queries, fourcc names and legacy name aliases. It also
compares all 38 public header functions against the compiled object's
external definitions. The normal resolver provisions its public DRM headers
from the current libdrm package; it never reads a stale sysroot dependency.
This is source/API evidence, not SDK guest execution, rendered GBM
front/back storage or complete GBM compatibility.

The same runner then executes `gbm-mesa-semantics.c`, one process per
case, against Mesa libgbm's public contract: user data is only stored by
`gbm_bo_set_user_data` and destroyed once by `gbm_bo_destroy`; FD and
single-plane linear FD_MODIFIER imports are bounded by the real dma-buf
size, honor the plane offset, mark GPU-tier objects and release a
rejected GEM name only without a live peer; legacy `GBM_BO_FORMAT_*`
values become fourccs everywhere; unsupported usages fail; and absent
planes return Mesa's sentinels with `EINVAL`. Its DRM
double models a PRIME descriptor as a temporary file whose size is the
dma-buf size (what Kandelo's PRIME `lseek(SEEK_END)` reports) and a
GPU-tier BO as a handle whose `MAP_DUMB` fails with `EINVAL`.
`KANDELO_GBM_CASES` selects cases. `KANDELO_GBM_LIBDRM_PREFIX` may name an
already-resolved libdrm package prefix when the worktree has no sysroot
for the resolver; only its public headers are read.

The GBM native control also maps real temporary-file storage behind its
DRM double. It checks CPU rectangle addresses, independently retained
views, stale/foreign release tokens, failed final unmap retry and writes
with and without public views. `gbm-map-double.h` redirects only the GBM
object's munmap call to inject that one failure; ordinary mapping and all
other unmaps use the native system. Kernel/guest coherence still needs
the separate SDK probes.

The GBM native harness also models PRIME reimport returning a cached GEM
name: removing one public BO must not close the name owned by its two
surviving peers. `host/test/gbm-import-lifetime.test.ts` and the browser
probe exercise the normal SDK and real DRM kernel path for that lifetime.

The normal SDK GBM device-retirement guest closes and reuses the caller's
DRM descriptor after destroying the public device. Buffer export/write
and surface cleanup must keep using the original file; final cleanup must
close its private alias without touching the replacement fd. The host
`gbm-device-retirement.test.ts` and browser
`gbm-device-retirement.spec.ts` execute it for both wasm32 and wasm64. These
are bounded file/ownership and provisioning checks; rendered GBM front/back
storage and full graphics conformance remain separate requirements.

The `gbm-rendered-ring` guest verifies produced-front state, retained
pixels in locked red/green/blue buffers, bounded exhaustion, recovery to
the yellow back, and window/device retirement. The browser test runs it
grouped on a kgpu display computer (wasm32, the driver's only width) in all
three engines. The normal `gbm_surface_smoke`
program now checks the valid pre-render contract: a window has available
storage but no lockable produced front. Its previous count-valued two-BO
locking oracle did not represent rendered GBM behavior.
