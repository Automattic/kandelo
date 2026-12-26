# Package And Build Contract

Keep port-specific usage, build notes, patches, workarounds, and limits in
`packages/registry/<name>/README.md`. Follow the
[package documentation convention](../repository-organization.md#package-layout)
for the boundary between package notes, shared platform guides, and local
investigation records.

When a port drops or weakens an upstream security protection, document the
compromise in `packages/registry/<name>/SECURITY.md` in the same change.
Link it from the package README. Include compromises inherited through bundled
dependencies when they affect the installed package. Describe the protection
users lose, which builds or options are affected, why the port needs the
fallback, and what users can do if they require the protection. Point to the
recipe or patch and a check that distinguishes the fallback from the protected
behavior. Update the entry when the tradeoff changes or the protection returns.

Packages are consumers of the platform and distribution units for reproducible
artifacts. A package build should exercise the SDK, libc, resolver, sysroot,
VFS image tooling, fork instrumentation, and kernel assumptions through the
normal path. Do not make a package succeed by bypassing the SDK, libc,
resolver, VFS image, syscall, host, or kernel behavior that user software
normally relies on.

Package failures are platform feedback. Before patching upstream source or
adding package-specific build flags, ask whether Kandelo is missing a syscall,
libc behavior, SDK flag, VFS file, device, configure cache answer, fork
instrumentation step, or host parity behavior. Do not use package patches to
compensate for ordinary Kandelo POSIX gaps. If Kandelo has a documented
limitation because today's WebAssembly runtimes make the POSIX behavior
infeasible to implement faithfully, a package patch may adapt at that boundary.
Document the limitation, keep the patch scoped to that boundary, and do not let
it hide a fixable Kandelo defect. Package-local patches are appropriate for
upstream portability issues; they are suspect when they hide a Kandelo defect.

Each package has two distinct sources of truth:

| File | Owns |
|---|---|
| `package.toml` | Portable recipe contract: package identity, upstream source, license, direct deps, target arches, ABI expectation, declared outputs, and default source-build hook |
| `build.toml` | Kandelo project build/publish state: selected script path, source provenance, publish revision, cache invalidation, and binary index location |

`package.toml` describes what the package is and what a valid build must
produce. `build.toml` describes how this Kandelo project currently builds,
caches, and publishes that recipe. `build.toml.script_path` usually mirrors
`package.toml`'s `[build].script_path`, but may override it for this project.

Archive URLs belong in the per-release `index.toml` ledger, not in package
manifests. Never hand-edit `index.toml`; publish or recover it through the
supported scripts.

Build scripts must honor the resolver contract. They install only into
`WASM_POSIX_DEP_OUT_DIR`, verify downloaded source hashes, consume direct deps
through `WASM_POSIX_DEP_<NAME>_DIR`, declare every dep they use, and produce
the outputs declared in package metadata. Nested resolvers must honor the
resolver-supplied `WASM_POSIX_BINARY_CACHE_ROOT`; it identifies the same cache
that owns those direct dependencies, including an archive-stage override. A
build script that relies on ambient host tools, global SDK links, undeclared
transitive deps, or files outside its contract is not cache-safe.

Build scripts configure, fetch, patch, generate, and compile only under
`WASM_POSIX_DEP_WORK_DIR`, and install only into `WASM_POSIX_DEP_OUT_DIR`.
The checkout is reviewed input, not scratch. Two resolves of one recipe in
one worktree do run at once: two Vitest files that miss the same cache, a
`local-build` beside a test, or the wasm32 and wasm64 builds of one recipe.
A build tree at a fixed checkout path such as `$SCRIPT_DIR/<name>-build` is
shared between them, and one build's `rm -rf` deletes the other's tree
mid-build. Fixed `/tmp/<name>-<version>.tar.*` download paths collide the
same way. Derive every write path from `kandelo_package_prepare_build_roots`
(`$KANDELO_PACKAGE_WORK_DIR`) or `"${WASM_POSIX_DEP_WORK_DIR:-$SCRIPT_DIR}"`,
read primary identity with `kandelo_package_load_source_metadata` and stage
sources with the shared verified-source helpers, and export
`WASM_POSIX_INSTALL_LOCAL_MIRROR=0` before `install_local_binary` when the
resolver owns the roots. Standalone runs may keep package-local defaults.
The resolver enforces the recipe-directory part of this rule: it records the
package directory and the build script's directory before the script runs,
and fails the build, publishing nothing, if anything in them changed.

The persistent SourceOnly build cache lives at
`$HOME/.cache/kandelo/source-only` and is **shared across every worktree on
the machine** by default. This is deliberate: the cache is content-addressed,
so identical inputs are built once and reused everywhere, which is what keeps a
fresh `git worktree` fast instead of a from-scratch rebuild. Set
`KANDELO_SOURCE_CACHE_ROOT` to an absolute path to give a worktree its own
isolated cache instead; leave it unset to share. `./run.sh setup` and
`./run.sh local-build` both build through `xtask bootstrap`, which reads it
through `default_source_cache_root` in `tools/xtask/src/local_build.rs`;
`./run.sh local-build --plan` passes the same default. Reach for isolation only when an in-progress
change alters the *bytes* a cache key maps to — e.g. a change to the
build-stamp or artifact format — so that a worktree on the new format does not
contend with worktrees on the old one at the same content-addressed key.
Concurrency itself is safe: each build compiles in its own resolver work
root (see the build-script rule above), and the store stages into a per-pid
temp directory and publishes with an atomic, non-replacing `rename(2)`. A
build also holds an exclusive `flock(2)` on its key's lock file from before
it compiles until it publishes, so a second build of the same key, in any
worktree, prints one line naming the key, waits, and then reuses what the
first published instead of compiling it again (see
[Concurrent builds of one cache key](../package-management.md#concurrent-builds-of-one-cache-key)).
The shared default therefore never risks corruption or duplicate compiles;
the override is about avoiding churn, not preventing races. Do not reach for
it as a routine default — a per-worktree cache discards the cross-worktree
reuse the shared cache exists to provide.

The lock removes duplicate compiles, not the wait: a worktree that needs a
key another worktree is building blocks until that build finishes. Build only
the packages the task needs (`./run.sh partial <image> <pkg>...` or
`./run.sh build <target>`). After a change that re-keys most of the world,
such as an ABI or SDK change, let one worktree fill the cache before others
run `prepare-browser`, `setup` or `local-build`.

Because the cache is shared, per-checkout maintenance must stay scoped to the
checkout's own keys. `xtask clean <target>` (behind `./run.sh clean` and
`./run.sh rebuild`) removes only the generation stored under the cache key
this checkout's inputs currently resolve to, for the target and its
reverse-dependency cascade, plus this checkout's mirrored outputs under
`local-binaries/source-only-v1`. Generations of the same package under other
keys were built from other inputs, usually another worktree's, and are left
in place; deleting them would silently force that worktree to rebuild the
package and everything built on it.

Stale generations are reclaimed only by cache garbage collection, never by a
per-checkout command: `./run.sh cache-gc` (a dry run unless `--apply`) and
the automatic collection a successful local build runs at most once a day.
It removes a generation only when no live checkout root names its key and it
has gone unused past the age limit (or, with `--below-abi N`, was built for an
ABI below `N`, or above `N` with `--above-abi N`), and it skips while any
build holds the cache lock. Do not hand-delete cache entries or add another
sweeper: every build that uses the cache must hold `cache_gc::CacheUseLock`
for as long as it
can read a generation, or collection can remove an entry underneath it. Run
destructive collection against the shared cache only when the user asks;
test it against a scratch `KANDELO_SOURCE_CACHE_ROOT`, and set
`KANDELO_CACHE_GC_AUTO=0` when a build must not collect. See
[Cache garbage collection](../package-management.md#cache-garbage-collection).

## Patch documentation

Kandelo aims to build upstream software unpatched. Carrying a patch is a
last resort.

Before patching, look for a fix through the platform (libc, SDK, kernel,
host), an upstream configure option or build flag, or a newer upstream
release. When a patch is still needed, keep it as small as the problem.
Where possible, gate it on the missing capability, so the code behaves as
upstream does wherever that capability exists, and mark it
`# @suggest-upstream` when upstream could take it (see below).

Every patch the repository carries against third-party source documents
itself. That covers package patches, SDK and toolchain patches under `sdk/`,
and any `.patch` or `.diff` a build script applies. A reader must be able to
tell from the patch file alone why it exists. Test fixtures whose patch
content is the input under test are exempt.

Open each patch with a comment header before the first diff header. GNU
`patch` and `git apply` skip text before the first diff. In a `git
format-patch` file, the commit message is the header. The header states:

- **Purpose:** what the patch changes, grouped by file or hunk when it
  touches several areas.
- **Reason:** the failure or boundary that makes Kandelo need it. Give the
  observed error, measurement or missing interface, not just "needed for
  Kandelo".
- **Justification:** why a patch is the right fix rather than a change to
  Kandelo. Name the boundary it belongs to (upstream portability, a
  WebAssembly or browser limit, a documented platform gap with its
  follow-up), and the test or evidence that covers it.
- **Exit:** the condition for dropping the patch, such as an upstream
  release, a Kandelo feature landing, or a measurement that no longer holds.

When the reason for an individual hunk is not obvious from the header, put a
comment at that site in the patched source too. Explain the Kandelo reason
there, not just the mechanics.

Write header lines as `#` comments. Never start one with `--- `, `+++ `,
`*** `, `@@`, `diff ` or `Index:`, because patch tools read those as diff
syntax. Keep the header current when hunks change. When a patch you edit
has no header, add one in the same change. The script that applies a
patch needs only a short pointer comment; the patch is the authority, and
package READMEs or `docs/package-management.md` summarize and link to it.
After editing a patch, check that it still applies with
`patch --fuzz=0` to the pinned source.

## Work that must be replaced

Mark work the maintainer tolerates for now but does not accept as the
design with this tag, so nobody mistakes it for the intended solution or
builds on it:

```text
[KANDELO-MUST-REPLACE]
```

Put it in a comment at every site, in that site's comment syntax: a
patch header line (`# [KANDELO-MUST-REPLACE] ...`), a code or test comment,
or a docs checklist item. In the same comment, say why the work is
tolerated, who decided that and where, and what should replace it. In a
patch, the Exit line names the replacement. Track the replacement in the
owning package README or the relevant reference doc.

The tag marks a known design debt to migrate away from, not a temporary
workaround for an outside defect (use `[RUNTIME-WORKAROUND: <ID>]` for
those) and not an upstream candidate (`# @suggest-upstream`). List every
site with:

```sh
rg -n '\[KANDELO-MUST-REPLACE\]'
```

Remove the tag together with the work it marks.

## Upstream submission candidates

Mark a package patch that may be suitable for upstream review with this
standalone line in its leading explanatory text, before the first diff header:

```text
# @suggest-upstream
```

Keep the marker outside the diff hunks so it changes no patched source. Explain
why the change belongs upstream in the preamble or package README, with the
reproduction/evidence, any review limits, and the condition for dropping it.
The marker means "review this candidate", not approval or permission to submit.

Find candidates for a batch review with:

```sh
rg -l '^# @suggest-upstream$' packages/registry -g '*.patch' -g '*.diff'
```

After submission, record the upstream URL in the package README or patch
preamble and remove the marker from the review queue. Keep the carried patch
until the packaged upstream release includes the fix.

## Static or shared by default

A library port can offer a shared library. Programs link against it when they
find it, unless the port makes static its default
([programs that share libraries](../sdk-guide.md#programs-that-share-libraries)).
Packages that use it follow that default and can override it, so choosing it
well once helps everyone. Consider it for a new library port, and for an
existing one when you work on it.

These are hints. Use your judgment, and do not record who uses a library: that
is a clue for you, not something the library should know.

- **Lean towards shared** for a large library that several programs are likely
  to run with at the same time. Each program then costs much less memory, and
  every program after the first starts faster. In our measurements sharing
  broke even at about 10,000 functions and clearly paid off at 90,000.
- **Lean towards static** for a small library, or one that usually has a single
  running user. Loading costs every process a few milliseconds.
- **Look closer** when programs that use it start or fork very often, or make
  very many tiny calls into it. Each fork loads the libraries again, and a call
  into a library costs one to two nanoseconds more.
- **When it is close,** measure both with `benchmarks/shared-libraries` or a real
  program, or offer only the static library.

Ship the static library too, and write a short reason next to the setting.

A package that also builds for wasm64 cannot offer its shared library to images
yet: `[[side_modules]]` needs a translation for memory groups, which only
wasm32 has.

## Man pages for ports

When upstream provides man pages (including its normally generated pages),
aim to include lazy references for them where possible. The shell's existing
pattern is a separate `<program>-docs` ZIP package mounted at `/usr/`, with
pages under `/usr/share/man`; an existing lazy runtime bundle can also carry
them. Software without man pages needs none invented for now; say why a
command has no page in a `README.md` in the package that installs it. Follow
[Shipping man pages](../porting-guide.md#shipping-man-pages) for the package,
image registration and validation details.

## Line editing for REPL CLIs

A command-line program with an interactive REPL — a read-eval-print loop that
reads lines from a TTY, such as `sqlite3` or a language shell — should link a
line-editing library so users get history, cursor movement, and the REPL's own
Ctrl-D/EOF handling, unless the upstream maintainer explicitly omits it. A bare
`fgets`/`getline` reader is the fallback, not the default.

Choose the editor by the *consuming program's* license, because the standard
choice — GNU `readline` — is GPL-3.0-or-later, and linking it makes the
resulting **binary** a GPL aggregate. That aggregate is scoped to that one
binary; it does not relicense other libraries the binary also links (e.g.
`libsqlite3` stays public domain).

- Public-domain / MIT / BSD / Apache-2.0 / otherwise GPL-compatible program:
  GNU `readline` is the default — the `readline` package linked against
  `ncurses`' `libtinfow` (define `-DHAVE_READLINE=1`, link
  `-lreadline -lhistory -ltinfow`). Note in the package that the binary is a
  GPL aggregate.
- GPL-incompatible program (proprietary, GPLv2-only, or one that must stay
  under a permissive license): do NOT link GPL `readline`. Use a BSD line
  editor (libedit) or the program's built-in editor instead.

Record which shipped binaries link GPL `readline` so each binary's aggregate
license is known.

Builds that use the SDK must use the worktree-local SDK. Source
`sdk/activate.sh` from those package scripts; do not rely on `npm link` or a
globally installed wrapper. When adding or revising a recipe, review its
script and sourced helpers. If they never use the SDK or sysroot, declare
`[build].toolchain = "none"`; this retains packaging and declared
inputs while removing SDK paths from the recipe environment. It is a
reviewed input assertion with a PATH check, not a sandbox. See the
[recipe contract](../package-management.md#cache-key-hashing). If a build
only works because the host PATH leaks a tool, fix `flake.nix` or the build
inputs, not the user's shell.

Cross-compilation probes are part of the platform contract. Configure scripts
must be told the wasm target truth. If upstream `configure` detects host-only
functions, override the relevant `ac_cv_*` values. Do not let host feature
detection define what the wasm sysroot claims to support.

## Platform identity: Kandelo is not Linux

Kandelo's compiler describes the target as WebAssembly with a Unix source
environment (`__wasm__`, `__unix__`). It does not define `__linux__`, and it
must not. Kandelo is a POSIX platform whose libc is musl. It implements some
interfaces that originated on Linux (`epoll`, `eventfd`, `/proc`), but it has
no Linux compatibility target. Defining `__linux__` in the SDK would tell
every package, and every agent reading the build, that it does.

Write about Kandelo the same way. Docs, comments, changelog entries and PR
descriptions describe Kandelo on its own terms. When a comparison helps,
compare with several systems (macOS, Linux, the BSDs), not Linux alone:
comparing only with Linux reads as though Kandelo were a Linux variant
measured against its parent. Name Linux alone only for an interface that
came from it, as that interface's origin: "Linux's `epoll`", not "as on
Linux".

Portable code often selects its musl or glibc path with `__linux__` (gnulib's
locale-name lookup, LLVM's choice of `<endian.h>`, Linux UAPI headers), and
without it falls into a BSD branch or an `#error`. When a package hits that:

1. **Never define `__linux__` in the SDK**, its compiler or linker flags,
   `sdk/config.site`, or the sysroot.
2. **Ask: is there another way than defining `__linux__`?** Look in this
   order:
   - A feature macro or configure cache variable the upstream code already
     consults. For example, LLVM's `llvm/ADT/bit.h` includes the BSD
     `<machine/endian.h>` only when `BYTE_ORDER` is undefined, so
     pre-including musl's `<endian.h>` answers it truthfully.
   - The capability the branch actually needs, expressed as a feature test.
     For example, gnulib's musl locale-name code is guarded by
     `defined __linux__ && defined NL_LOCALE_NAME`, where `NL_LOCALE_NAME`
     alone is the capability. Report that upstream, and carry the proposed or
     accepted upstream change as a documented package patch meanwhile.
   - A package-local patch or define that selects the portable path by
     feature, documented in the package.
3. **Only if none of these works**, a per-package `-D__linux__` in that
   package's build script is a last resort, and only after a conversation
   with the maintainer. Put a comment beside it that says it is a last
   resort, names what the upstream keys on, explains why each alternative
   above did not work, and states that it does not make Kandelo a Linux
   target.

When a build compiles helper programs and runs them to generate code or data,
cross-compiling runs those helpers on the build machine, so their output
describes the build machine instead of the wasm32 target. Before adding a
patch that compensates for that, consider building the package inside Kandelo
with `scripts/guest-build.sh`. See "Building inside Kandelo" in
`docs/package-management.md` for the recipe contract.

Fork-using packages must run `scripts/run-wasm-fork-instrument.sh` on
linked Wasm. Preserve linked code, names and call-type sections when the
recipe relies on compiler facts. A recipe that checks for usable facts
should check both the `source facts` line and a positive `bound` count in
`--sink-report`. Nothing may rewrite the module after instrumentation: its
fork resume map names exact code offsets. If a recipe optimizes before
instrumentation, document the package-specific reason and validate the resulting fork behavior.
See [optimization around instrumentation](../fork-instrumentation.md#optimization-around-instrumentation).
Missing `wpk_fork_*` exports are a build/runtime error. Legacy Asyncify
artifacts are stale and must be rebuilt, not supported.

For an executable that can `dlopen`, the instrumented set also depends on
what it assumes about loaded libraries (`--side-modules`). Before accepting
a large instrumented set, read
[which analysis runs](../fork-instrumentation.md#fork-sinks-and-compiler-facts)
and check `--sink-report`'s `source` line. A program that can `dlopen` but
never forks (for example a compiler that launches tools with `posix_spawn`)
reports `no-fork-entry` and needs no instrumented functions.

When investigating or changing fork optimization order, use
`xtask audit-fork-optimization` to compare the current recipe and candidate
orders from the same linked Wasm and toolchain. Compare whether compiler
facts were used, how many functions received fork support, final Wasm size,
and runtime on a representative workload. Treat function counts as a
diagnostic and use workload timings to judge runtime. Choose settings per
executable and record the reason for any change. See the
[audit instructions](../fork-instrumentation.md#optimization-around-instrumentation)
and [manifest settings](../package-management.md#fork-optimization-profiles).

When you have a reusable workload, consider declaring it in
`benchmarks.toml` so the audit can run it. Use `xtask perf-program` for a
one-off guest command or to run a declared workload on its own. Use the
same fixture image and workload for each candidate, check the guest result,
and report which hosts and browser runtimes ran or were skipped. See
[program workloads](../profiling.md#program-workloads).

Package revisions are cache invalidation, not progress markers. Bump
`build.toml.revision` only when output bytes legitimately change: source,
patches, build flags, SDK/sysroot/glue inputs, VFS image builder inputs, or
instrumentation changes. Do not bump revisions for docs-only changes or to
force stale local state to disappear.

Binary materialization is not package rebuilding. Fetching, verifying,
overlaying, or symlinking existing archives should be tested as materialization
behavior. Rebuild package archives only when package archive inputs changed.

Current `main` is the only authority that may admit package archives into
production or mutate a durable generation, index, or
release. Recheck its exact lowercase commit SHA immediately before each
mutation. Normally the archives are rebuilt after their source changes land
and record that exact `main` SHA.

The ordinary versioned compatibility path may preserve archives from a
distinct immutable producer commit `S`: `kandelo-package-generation-v2` records
`validated_against_main` commit `M` using `identical-git-tree-v1`. The trusted
current-`main` implementation must independently bind the source release's
direct tag anchor `R`, require every selected archive to identify the same
producer `S`, and freshly prove `S^{tree} == M^{tree}`. It binds the release
and direct tag at `R`, producer and main commits and trees, the ABI snapshot,
release assets, selected projection, expected ledger, and archive bytes into
`generation.json`, then targets the durable release at `M`. The tag is an
independently rechecked asset-container locator, not archive provenance, so its
tree need not equal either `S` or `M`. Archives truthfully retain
`[build].commit = S`; do not rewrite their provenance. The producer checkout
is inert data and must never supply executable workflow authority. Ancestry,
reachability, a tag, a merge method, or equality of only selected files is not
this proof. Existing v1 generations remain readable, but new preparation uses
v2.

The bounded `identical-package-cache-projection-v1` method may admit distinct
trees only from a public, application-sealed preserved closure. Existing v1
preservation records one PR-staging run and keeps its direct tag at producer
`S`. V2 preservation records one completed, successful canonical
`force-rebuild.yml` run, requires `S` to be an ancestor of current authority
`M`, and targets its preservation release and tag at `M`. The seal binds the
observed source release and direct tag, run ID and attempt, event, workflow,
exact head, the unique successful selected-root job and its log, every selected
same-run artifact, and equality between workflow-artifact and release-archive
bytes. A preserved release must declare `admission = "none"`; it is evidence,
never a resolver input.

At admission, trusted current-main code must revalidate that public seal and
derive byte-identical selected projections, expected ledgers, and canonical
selected build-input component closures from inert `S` and `M`. That closure
binds every selected manifest, parsed recipe, declared and Git input, direct
dependency identity, global toolchain input, fork-instrument input when used,
architecture, and ABI. A difference in any bound input fails closed. Complete,
non-truncated Git tree IDs and the exact regular-file identities of both
validator sources are recorded for audit; unrelated leaves may differ because
they cannot affect the selected closure. Global program-index consumers and
deployment still validate the complete index rather than this selected subset.
For v2 canonical evidence, both admission jobs also prove that `S` is an
ancestor of preservation authority `M0` and that `M0` is an ancestor of the
current publishing `M`; the writer repeats that chain before every mutation.

The selected-input comparison proves package-input equivalence. It does not
prove whole-tree equality, ancestry, or reproducible payload bytes at `M`.
`identical-git-tree-v1` remains the preferred ordinary route. V1 preservation
remains valid only with its immutable PR semantics and cannot be reinterpreted
as canonical Force evidence. V2 canonical preservation avoids GitHub's
historical-workflow write restriction without changing the producer recorded
in its seal. All selected archives must still identify one coherent `S`;
mixed producers remain invalid.

For a normal exact-main rebuild under the active v2 method, the selected
archive's transitive buildable dependencies
must come from the same producer closure: partition it into topological levels,
consume only same-run artifacts across dependency edges, and fail rather than
falling back to an older cache-equivalent archive. Resolve those overlays
through an empty job-local cache so prior runner state cannot satisfy an edge.
Ordinary resolver/cache reuse outside this production path retains its existing
semantics.

Multi-output paths are resolver-owned. Do not hardcode
`binaries/programs/<arch>/...`; ask
`cargo xtask build-deps output-path <pkg> <wasm-basename>` or use the existing
helper in `run.sh`.

## Image recipes outside the default build

Image layout and installed guest paths follow
[the image contract](images.md) and [FHS placement policy](../filesystem-layout.md).

The default local-build set and browser deployment projection do not exercise
every registered image recipe. When changing shared SDK, ABI, resolver or image
builder contracts, identify affected recipes outside that set and validate them
through the normal package resolver for their declared architectures. A passing
default build does not establish that those recipes still work. Dormant status
controls product exposure; retain it while checking build compatibility. Do not
add a dormant product to the shipped projection just to validate its recipe.

## Partial images are development builds

`./run.sh partial <image> <pkg>...` composes an image from the rootfs base and
only the named packages ([Partial images](../package-management.md#partial-images)).

**It is the default way to port and iterate.** When you port a package, or
iterate on one or a few packages that the shell (or an image built on it)
carries, build and test against a partial image instead of the full shell:
`./run.sh partial shell <pkg>...`, or `./run.sh partial <image> <pkg>...` for
an image such as `lamp`. Use the full build instead when:

- the user asked for it, or for a canonical image by name;
- the claim you need is about the canonical shell, a canonical image, the
  browser as a whole, or the test suites; or
- the change is to shared platform code (kernel, libc, SDK, host runtime,
  image builders) rather than to the packages you would name.

**Say so to the user, before you build.** One plain sentence naming the
image and the packages, that it leaves the rest of the shell out, and that
they can ask for the full build instead. For example: "I'll test this on a
partial shell (the rootfs base plus tmux and libevent) rather than building
the whole shell; say if you want the full build." Do not switch silently,
and do not ask permission first: announce and proceed, so the user can
redirect you.

**Name it in the final report.** Say which partial image the evidence came
from (image, packages, the `sha256` in `local-binaries/partial/partial.json`),
which activities it left out, and that the canonical images were or were not
built. A port is not finished until the canonical products have been built
once (`./run.sh local-build`) before the PR, or the report says plainly that
they were not.

Keep three rules:

- A package enters a partial image only the way it enters the canonical
  shell. Declare its entries with `package=` in the shell manifest
  and lock its dependency in the shell recipe.
- The shell composer's partial mode is a selection, not a relaxation. Every
  installation step it guards must name the package that owns it, and the
  canonical shell (no selection) must keep every completeness check.
- A partial image is evidence for its named packages on the base image only.
  It is never cached, published or a substitute for building the canonical
  products before a PR.

## Homebrew and published packages live in kandelo-dev

Everything Homebrew- and packaging-related that is published outside this
repository lives in the `kandelo-dev` GitHub organization, not in
`Automattic`: the `kandelo-dev/brew` fork, the `kandelo-dev/homebrew-core`
tap, its bottles in GitHub Packages, and container images such as the CI
image (`docs/plans/2026-12-10-kandelo-ci-container-design.md`). The work is
experimental, and its packages and images should not fill the Automattic
organization. The code that builds an image may live here; the image is
published to `ghcr.io/kandelo-dev/...`.

Do not create repositories, packages or images for this work in
`Automattic`. If Kandelo's Homebrew support works well, other people are
expected to publish their own taps and packages from their own
organizations, as `kandelo-dev` does. This decision can be revisited; until
then, ask before publishing anywhere else.
