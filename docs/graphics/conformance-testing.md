# Graphics conformance consumers

The pinned upstream `graphics-cts` package supplies `deqp-egl`,
`deqp-gles2`, `deqp-gles3` and their original data, linked against the Rust GL driver
(`crates/kandelo-gl`) through the SDK sysroot's `libEGL.a` and
`libGLESv2.a`. Build it through the normal SDK and package resolver. See the
[package README](../../packages/registry/graphics-cts/README.md) for its
upstream pin, enabled modules and patches. Missing artifacts must be
provisioned; they are not reasons to skip tests.

One command runs a suite in one engine, chunked, with complete per-case
accounting:

```sh
scripts/dev-shell.sh bash scripts/run-graphics-cts.sh gles2 chromium functional.fbo
scripts/dev-shell.sh bash scripts/run-graphics-cts.sh egl webkit all
scripts/dev-shell.sh bash scripts/run-graphics-cts.sh gles3 firefox info
```

The selector is `all` (the default), a top-level group, a family, a group
below a family, an exact case name or a comma-separated union; the names
`negative-state`, `negative-api` and `color-clear` select the earlier
bounded GLES2 groups. Each chunk boots a kgpu display machine with a memory
group, and the runner launches the package's grouped executable (its
`shared_memory_from` output) on the memory-group backend; a launch that is
not a group participant fails the run. Each GLES suite renders into hidden 512x512
GBM windows (`KANDELO_CTS_KGPU_SURFACE=pbuffer` selects surfaceless
pbuffers, for comparison with Rust GPU slice 5). The runner runs in
Firefox, WebKit and Chromium only: Node has no WebGL 2 renderer for the
driver. `--strict` makes any Fail, Crash, Timeout or Missing case fail the
run; NotSupported and Missing are never counted as Pass. The script's
header lists the environment variables.

Inventory enumeration is separate from test execution. Keep complete upstream
case lists, raw QPA and source/artifact identities for broader runs. Results
are recorded in [the kgpu conformance record](kgpu-conformance.md). Do not
infer conformance from a successful build, an inventory or a demo.

The GLES3 inventory comes from the pinned upstream module's native executable
in `--deqp-runmode=txt-caselist` with the upstream null GL context. The fixture
contains each `TEST: ` path in executable order, one per line including the
final newline. Its uncompressed SHA256 is
`11ffa20e3d9d1b6cbdc7538ac3faaefc19c850ad2e0374ea42c78b2c39abd248`.
Compare the packaged guest's enumeration against this list when the driver
can create an ES3 context. The browser runner always uses the packaged
executable and the real kgpu renderer.

The Rust GPU switch deleted the old stack's dEQP builds and their bounded
Playwright consumer (`scripts/test-graphics-cts.sh`), the runner's
`--stack` switch and its Node host. The old stack's results stay in
[the compatibility record](compatibility-v1.md).

## Chunked browser runner liveness

`scripts/run-graphics-cts.sh` keeps the guest's progress-based case deadline
separate from page/transport liveness. A responsive page can run a long chunk
as long as each case makes progress within its existing limit. The Node
runner probes page responsiveness once per second, with at most one probe
outstanding and a 30-second host timer. Setup, QPA reads and kernel teardown
also have host-side guards; page timers cannot enforce these bounds when
the page itself is wedged.

An unresponsive page is a runner failure, not an inferred guest Timeout or
Pass. Its chunk, planned cases, artifact hashes, browser version, failed
phase and cleanup failures are written under `<engine>/runner-errors/`.
The absent chunk record remains Missing in the normal summary and the
runner exits unsuccessfully. Closing an unresponsive context is bounded;
if it fails, the runner attempts bounded retirement of its own browser.
This changes no upstream assertion, case budget or accepted outcome.

Ordinary attempt records retain a bounded stdout/stderr prefix (up to
65,536 characters) and a copied progress snapshot, including the last case
entered. A fatal kernel error can prevent reading QPA while the page still
has this diagnostic evidence. These fields do not create case verdicts:
cases without authoritative results keep their normal Missing status.

The chunked runner keeps Playwright artifacts under
`$KANDELO_CTS_OUT/<engine>/playwright`, beside that engine's chunk records.
It does not clean the application's default `test-results` directory or
another suite's output. Concurrent source servers also need separate
worktrees and ports so their Vite dependency caches remain independent.
The output-isolation probe passes 19 strict GLES2 color-clear and five
strict EGL info cases on each engine while preserving both default-output
and previous-suite control files; see
`.context/cts-output-isolation-probe-r2/`.
