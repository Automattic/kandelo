# Repository Organization

For everyday build and test commands, start with [Contributing](../CONTRIBUTING.md).

Kandelo is organized as a kernel-first monorepo. The kernel and host runtimes are the primary product surface; ported software packages, browser apps, VFS images, and automation are kept in separate trees so ownership and CI relevance are easy to reason about.

## Top-Level Ownership

| Path | Owns | Does not own |
|------|------|--------------|
| `crates/runtime-core/` | Engine-independent POSIX subsystems: syscalls, process table, fd tables, filesystems, signals, sockets, PTY, devices | Worker lifecycle, browser APIs, package builds |
| `crates/kernel/` | Wasm exports and host-import adapter around runtime-core | Independent POSIX implementations, package builds |
| `crates/host-native/` | Wasmtime runner for kernel smoke tests and short single-process build commands | General-purpose native hosting |
| `crates/process-runtime/` | State and steps of `fork` on the side of one guest thread: saved frames, their order, records of globals and tables | Calls into the engine, making the child process |
| `crates/program-abi/` | Program ABI version and artifact declarations consumed by the fork instrumenter | Kernel-host-only metadata |
| `crates/shared/` | Platform contracts and re-exports of program ABI declarations | Fork instrumentation implementation |
| `host/src/` | TypeScript host runtime shared by Node.js and browser environments | Code only one host uses, browser demo UI |
| `host/node/` | The `@kandelo/node` npm package: Node.js-only host code in `src/`, its Vite build and manifest | Code the browser host uses |
| `host/web/` | The `@kandelo/web` npm package: browser-only host code in `src/`, its Vite build and manifest | Code the Node.js host uses |
| `apps/browser-demos/` | Vite app, demo pages, Kandelo web UI, app-local helpers | Core browser host runtime |
| `apps/signalling/` | Portable PHP piplet, Spacefast database-backed signalling, and server tests | Guest socket semantics, RTC data transport |
| `apps/spacefast-cors-proxy/` | Optional Spacefast proxy, quota-session service, and combined-site packager | Default browser hosting, guest networking semantics |
| `web-libs/` | Browser-independent reusable UI/session contracts | App-specific page code |
| `packages/registry/<name>/` | One ported package: manifest, build script, patches, port documentation, package-owned demos, package-owned tests | Kernel/host behavior tests |
| `packages/sets/` | Named product or CI package sets | Package implementation details |
| `tests/` | External conformance suites, package-system tooling tests, and shared host/kernel test artifact manifests | Package-owned integration tests |
| `images/` | Rootfs sources and VFS/archive build scripts | Package source builds |
| `images/vfs/products/` | Canonical VFS product manifests and generated catalog | Pages/test placement and software recipe facts |
| `apps/browser-demos/pages/kandelo/kernel-host/pages-vfs-products.toml` | Pages-owned VFS product selection | VFS product definitions |
| `tests/vfs-products.toml` | Test-owned VFS product selection and applicability | VFS product definitions |
| `tools/` | Repo automation such as `xtask` | Product runtime code |
| `sdk/` | Cross-compilation wrapper CLI and SDK support code | Runtime host implementation |
| `libc/` | musl submodule, musl overlay, syscall glue | General package registry |
| `changelog.d/` | Pending reader-facing change fragments | Commit history or release artifacts |
| `changelog/updates/` | Canonical dated updates; generates `CHANGELOG.md` | ABI and package version policy |

## Host Runtime Layout

Node.js and browser hosts are peers. Code that one host alone uses lives in `host/node/src/` or `host/web/src/`; code both use lives in `host/src/`:

| Concern | Node.js | Browser | Shared |
|---------|---------|---------|--------|
| Main-thread host proxy | `host/node/src/node-kernel-host.ts` | `host/web/src/browser-kernel-host.ts` | |
| Main/kernel-worker protocol | `host/node/src/node-kernel-protocol.ts` | `host/src/browser-kernel-protocol.ts` | |
| Dedicated kernel-worker entry | `host/node/src/node-kernel-worker-entry.ts` | `host/web/src/browser-kernel-worker-entry.ts` | |
| Process-worker entry | `host/node/src/worker-entry.ts` | `host/web/src/worker-entry-browser.ts` | `host/src/worker-main.ts` |
| Worker adapter | `host/node/src/worker-adapter-node.ts` | `host/web/src/worker-adapter-browser.ts` | `host/src/worker-adapter.ts` (interfaces and test doubles) |
| Runtime services | | | `host/src/vfs/`, `host/src/networking/`, `host/src/framebuffer/` |

`apps/browser-demos/` imports the browser host runtime; it does not maintain it. Demo-only clients, terminal widgets, service-worker setup helpers, and UI components stay in the app tree.

Reusable browser peer connection setup lives in
`web-libs/kandelo-session/src/peer-connection.ts`: purpose-checked signal
codes, declared channels, ICE and connection lifecycle. Consumers declare
their channels beside their app code. The purpose-independent rendezvous
client is
`apps/browser-demos/lib/peer-signalling.ts`; its PHP server and server tests
are under `apps/signalling/`.

## Package Layout

Each package is self-contained under `packages/registry/<name>/`:

```
packages/registry/<name>/
  README.md          Port usage, build notes, patches, workarounds, and limits
  SECURITY.md        Security protections weakened by the port, when applicable
  package.toml       Package metadata consumed by release/build automation
  build*.sh          Package build scripts
  patches/           Package-specific source patches
  demo/              Package-owned launchers, service configs, sample assets
  test/              Package-owned tests, fixtures, and browser specs
```

Link package security compromises from the README to `SECURITY.md`. Keep other
port-specific documentation beside the package definition in `README.md`.
Use `docs/` for shared platform contracts and guides, linking to a package's
README when an example needs package-specific detail. Keep investigation logs
and agent handoffs in `.context/` rather than adding a general docs page for
each port.

Package behavior tests live with the package so future CI can map changes to relevant package tests. For example, a Doom package change can trigger `packages/registry/fbdoom/test/` and browser-interface checks without running unrelated host/kernel tests.

## Test Boundaries

| Path | Test scope |
|------|------------|
| `host/test/` | Host/kernel runtime behavior that uses shared host code or both hosts: process lifecycle, VFS semantics, syscalls, worker behavior, host parity. Also holds the helpers and fixtures of all host tests |
| `host/node/test/` | The same scope, for tests that use only the Node.js host code in `host/node/src/` |
| `host/web/test/` | The same scope, for tests that use only the browser host code in `host/web/src/` |
| `packages/registry/<name>/test/` | Behavior of a specific ported package |
| `tests/package-system/` | Package registry and binary-fetching automation |
| `tests/agent-integration/` | Reviewed-patch tooling, evidence imports and recovery in isolated Git repositories |
| `tests/test-artifacts/` | Shared host/kernel test artifact ownership manifests |
| `tests/baselines/` | Failure/anomaly evidence and provenance; not test expectations |
| `tests/libc/`, `tests/posix/`, `tests/sortix/` | External conformance suites and overlays |
| `apps/browser-demos/test/` | Browser app and demo-page integration behavior |

The host test directories should not be a catch-all for anything launched by the host. If a test primarily proves package behavior, it belongs with that package.

## Worktree Local Storage

| Path | Contents and lifetime |
|------|-----------------------|
| `.context/` | Retained notes, checkpoints, attachments, integration records, and the small validation ownership marker. A workspace manager may preserve this directory when archiving a workspace. |
| `.scratch/` | Disposable bulk data: job logs/scratch, Playwright temporary profiles and storage, temporary worktrees, source/build experiments, fuzz results, and deployment bundles. Removed with the workspace; never preserved as archived context. |
| `test-results/<run-id>/` | Playwright screenshots, traces, attachments, and reports, beside each suite's config. Removed with the workspace; explicit output/reporter overrides remain caller-owned. |
| `test-runs/` | Ignored raw SQLite runner databases, logs and per-run summaries. Select evidence for retention explicitly; do not commit this output tree. |

Use a unique directory per run under `.scratch/`, or the job-provided
`$KANDELO_AGENT_SCRATCH_DIR`. Never nest scratch checkouts or bulk generated
output in `.context/`. Copy a concise result and any selected evidence that
must survive archival into `.context/` or another durable destination.

An archive follows the same rule as its contents: a compressed sysroot,
build tree, browser profile, or job payload still belongs in `.scratch/`.
For handoffs, retain decisions, source patches, result summaries, artifact
hashes and selected compressed logs. Do not copy every build artifact into
retained storage as a precaution, including an external handoff directory.
Before archiving a workspace, check `.context/` with `du -sh .context` and
review its largest entries. If bulk data has accumulated, extract any unique
source changes and useful failure evidence, verify the smaller replacement,
then remove the disposable payloads and redundant backup copies. Preserve
registered validation evidence through the ownership-aware cleanup below.

`python3 scripts/retained_context.py` checks the retained directory before a
handoff; `scripts/agent-job cleanup` runs the same check after releasing its
owned payloads. The defaults are advisory warnings at 250 MiB total, 100 MiB
per file and 20,000 files; `--strict` opts into failure on size. The check
never moves or deletes content. Its output is bounded to a summary and the
ten largest entries, including with `--json`. An explicit directory
argument can audit an archived context or external handoff. See the
[contributor workflow](../CONTRIBUTING.md#retain-and-clean-validation-evidence)
for reviewed overrides and workspace-manager archive-hook setup.

Jobs explicitly started with `--discard-on-success` can have their entire
successful payload retired by the next job start or `agent-job tidy` once
their writers exit. Summaries remain in the registry. This provides ongoing
cleanup in `.scratch/` without guessing which source or evidence is useful;
failed and unmarked runs remain until reviewed. Never mark required outputs
or unique source experiments disposable.

Keep private agent progress ledgers and handoffs in `.context/`, not in
tracked tool-specific directories. Keep reusable design rationale in `docs/`
and current behavior in its authoritative reference. Before removing old plans
or bulk output, preserve useful decisions and failure analyses in
[historical reference material](history/README.md). A lack of inbound links
alone does not establish that a record is obsolete. Dated measurements and
`tests/baselines/` remain evidence, not current readiness claims.

Registered validation evidence remains until reviewed and explicitly
released, or the workspace is removed. Use the
[contributor cleanup commands](../CONTRIBUTING.md#retain-and-clean-validation-evidence)
to check for active writers before release. They also support older runs
whose registered payloads are under `.context/`; no existing payloads are
moved automatically. Arbitrary scratch checkouts and build experiments are
caller-owned and are not swept by these commands. Shared build caches have
their own lifecycle.

## Reviewed Integration Tooling

[`scripts/agent-integrate`](agent-integration.md) owns optional reviewed-patch
preflight, application, evidence bookkeeping and checkpointing. Its Python
implementation and versioned schemas live in `scripts/agent_integration/`.
Task ledgers and linked local evidence live under the ignored
`.context/agent-integrations/` directory. Validation command execution stays
separate; this tool imports reviewed results rather than scheduling checks.

[`scripts/agent-checkpoint`](agent-guidance/campaigns.md) stores immutable
campaign handoff notes in `.context/agent-checkpoints/`. Its standalone
implementation is `.claude/hooks/context-checkpoint.py`, which also supplies
the optional Claude Code context reminder. Neither operation rotates workers
or validates the claims written in a note.

## CI Path Categories

See the [develop CI transition review](ci-transition-review.md) for the
legacy-workflow inventory, disabled execution state, and daily-gate adaptation
decisions. Path categories below help select local/PR checks; they must not
narrow the full daily promotion gate.

The layout is designed so later CI path filters can make conservative, explainable decisions:

| Changed path | Likely relevant checks |
|--------------|------------------------|
| `crates/runtime-core/**`, `crates/kernel/**`, `libc/glue/**`, `host/src/kernel*.ts`, `host/src/worker*.ts` | Kernel/host build, host vitest, conformance smoke tests, affected browser checks |
| `host/node/**` | Node host checks and host parity tests |
| `host/web/**`, `host/src/browser-*.ts` | Browser host checks, browser UI/tests, host parity tests |
| `host/src/vfs/**`, `host/src/networking/**`, `host/src/framebuffer/**` | Shared host/runtime checks plus affected package/browser checks |
| `packages/registry/<name>/**` | That package build and `packages/registry/<name>/test/**` |
| `packages/sets/**`, `tools/xtask/**`, `docs/package-management*.md` | Package-system automation checks, including the `cargo test -p xtask` (`cargo-xtask`) unit-test suite |
| `apps/browser-demos/**`, `web-libs/**` | Browser app build/tests and relevant package browser specs |
| `images/**` | Rootfs/VFS image checks and consumers of those images |

## GitHub Pages Publication

There is no active GitHub Pages publisher in this checkout. The browser app
and documentation are built and checked by
`.github/workflows/browser-demos-ci.yml`; those checks do not publish a site.
Package-candidate activation does not dispatch a browser deployment.

The VFS product catalog and consumer registries remain inputs to local builds
and validation. Their presence does not establish hosted publication. Older
hosted content and retired workflow implementations in Git history are
historical, not authenticated views of the current source. Restoring hosted
publication requires a reviewed implementation and current package-backed
deployment evidence.
