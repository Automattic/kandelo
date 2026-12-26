# Package management (Wasm packages)

## Executable build identity

An executable's `kandelo.build.key` records its original producer for build
diagnostics. Userspace packages may re-export an already-built executable;
publication preserves that executable's stamp rather than requiring it to
match the wrapper package's cache key. This identity is not a signature or
a filesystem integrity check. Userspace cache admission does not enforce
embedded build-key ownership.

Publication still rejects an existing incompatible `kandelo.abi.contract`;
it never relabels a binary to make it compatible. Package cache receipts,
content hashes, dependency selection, and filesystem/journal checks remain
in effect. Kernel build-key freshness checking remains enabled so tests
cannot silently run a kernel from an older source tree.

## Overview

How we declare, build, cache, and publish the artifacts the project
produces — static libraries (zlib, ncurses, openssl, libcurl,
libxml2, libpng, sqlite, libcxx, …), ported programs (vim, git, php, …),
source trees that consumer builds reach into (PCRE2 for MariaDB,
…), and the host-tool requirements that gate them all.

**Goal**: every artifact is reproducible from a manifest and cached by
content hash on the local machine. Package resolution is local-first:
every package is always source-built through the SDK/libc/resolver and
cached locally. There is no remote prebuilt-binary channel. The same
machinery serves two audiences:

- A developer running `./run.sh setup` or `./run.sh local-build` whose
  local edits invalidate the affected cache keys and trigger a source
  rebuild of exactly the changed packages.
- A developer overriding an artifact by hand via `local-libs/` or
  `local-binaries/`, which the resolver prefers over the cache.

**Scope**: static-library artifacts (`.a` + headers + pkgconfig),
ported program binaries (`.wasm`), composite VFS images (`.kandelo-disk`),
and source-tree extracts. Programs continue to statically link;
this work caches the build outputs, not the linker step. Runtime
`.so` loading is out of scope (see "Out of scope" below).

## Quick reference (jump-table)

Most readers want one of these. Detailed sections follow further down.

| I want to…                                    | Look at                                                                                                                                                                                                                                                            |
| --------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Add a new package to the registry             | [Schema: `package.toml`](#schema-packagetoml) + [docs/porting-guide.md](porting-guide.md#adding-a-new-package-to-the-registry) for the end-to-end workflow.                                                                                                        |
| Try a package in a machine without building the whole shell | [Partial images](#partial-images) — `./run.sh partial shell <pkg>...` composes the rootfs base plus only the named packages. |
| Add an optional compiler to the full shell    | [Optional shell packages](#optional-shell-packages) — `./run.sh local-build --with-package-group compilers-extra` (or `--with-package <name>`) builds the standard shell plus the named bundles. |
| Resolve one package on demand                 | `cargo xtask build-deps resolve <name>` — source-builds if needed, populates the local cache.                                                                                                                                                                      |
| Build every local VFS product                 | [Local DAG build](#local-dag-build) — one parallel, resumable command for all seven products and their package dependencies.                                                                                                                                       |
| Find where an output lands                    | `cargo xtask build-deps output-path <name> <declared-artifact>` — single source of truth for the layout convention (flat for a one-member output/runtime closure, nested under `<pkg>/` for two or more members). A basename is accepted only when unique.         |
| Migrate a build script to consume cached deps | [Migrating a consumer to the cache](#migrating-a-consumer-to-the-cache) — the `WASM_POSIX_DEP_*_DIR` contract + CPPFLAGS/LDFLAGS pattern.                                                                                                                          |
| Override an artifact locally                   | Drop the file at `local-binaries/programs/<arch>/<rel>` or `local-libs/<pkg>/build/`. The resolver prefers these over the cache.                                                                                                                                   |
| Bump a package's revision number              | Edit `revision = N` in its `build.toml` (NOT `package.toml` — `revision` lives in the project-view file). Invalidates the local cache for that package. Only bump when output bytes legitimately change.                                                            |
| Isolate a worktree's build cache              | Set `KANDELO_SOURCE_CACHE_ROOT=<absolute path>` before `./run.sh local-build` / `setup` / `bootstrap`. The SourceOnly cache is shared across every worktree on the machine by default (content-addressed, so identical inputs build once and are reused everywhere — this is what keeps a fresh worktree fast); the override gives this worktree its own cache. Useful when an in-progress change alters cached artifact bytes and you don't want it churning the shared cache. Leave unset to share.                     |
| Reclaim disk from the build cache             | `./run.sh cache-gc` (dry run) then `./run.sh cache-gc --apply` — see [Cache garbage collection](#cache-garbage-collection). A successful local build also collects automatically, at most once a day; `KANDELO_CACHE_GC_AUTO=0` disables that. |
| Publish package recipes from another repository | [docs/package-sources.md](package-sources.md) — package-source layout for source-built recipes consumed via `WASM_POSIX_DEPS_REGISTRY`.                                                                                                                          |
| Trace an ABI mismatch                         | [docs/abi-versioning.md](abi-versioning.md).                                                                                                                                                                                                                       |
| See what's missing                            | [docs/package-management-future-work.md](package-management-future-work.md).                                                                                                                                                                                       |

The rest of this doc is the reference manual: schema details, cache-key
hashing, resolver ordering, the consumer-side migration pattern, and
release semantics.

## Why

The previous state: each program's `build-<prog>.sh` called its
prerequisite lib build scripts explicitly, everything installed into
`sysroot/`, and rebuilding one program re-ran every dep from source.
That worked when we had two or three libs. Now that 8+ libs (including
the libcxx package, which builds libc++/libc++abi and statically bundles
LLVM libunwind so C++ programs can throw exceptions) back 20+
programs, we need:

- rebuilding one program not to rebuild its deps from source;
- explicit dep ordering, not convention-by-script;
- third parties bringing their own packages without patching this
  repo;
- lib artifacts shipped alongside programs in the binaries release
  and unpacked into a shared cache on fetch;
- rebuild-in-progress in one worktree not to corrupt a sibling
  worktree's read of the same cached lib.

## Local DAG build

Default builds select the packages consumed by both hosts. Browser imports
and image dependency declarations are joined with the Node runner's literal
`optionalBinary` declarations in `examples/run-example.ts`. Each alternative
is selected because the runner resolves every declared path at startup; a
local-file fallback declared with `snapshotOptionalBinaryWithFallback` stays
a developer fixture rather than becoming a package demand. The supply check
also verifies those package members are published in the authoritative
projection. Artifact admission rules remain the same for both hosts.

From the repository root, build what the supported products demand with:

```bash
./run.sh local-build         # what the VFS products and the browser app need
./run.sh local-build --all   # every package the supported set declares
```

`./run.sh build rootfs` (or `xtask bootstrap rootfs`) first selects the
registered rootfs package and its dependencies, then composes the canonical
`host/wasm/rootfs.kandelo-disk` image from the published artifacts. An existing
published tree may contain only an earlier narrow package selection; its
presence does not establish that the rootfs dependencies are available.
The image generator continues to reject missing selected artifacts rather
than falling back to another cache or local override.

By default the build selects the closure of every active product in
`packages/sets/local-supported.toml`, plus the packages that own the browser
app's own `@binaries` imports (the `demanded` selection). Packages that only
tests use, such as wasm64 libraries and the libevent and MariaDB test
programs, are left out. `--all` builds every declared package; `./run.sh
test` does that itself before running suites, and a direct Vitest or
conformance run needs `./run.sh local-build --all` (or `./run.sh setup
--all`) first. A default build after an `--all` build keeps the extra
packages published while they are still current.

The wrapper enters the repository dev shell, uses 16 concurrent jobs, stores
verified sources below `$HOME/.cache/kandelo/source-only`, and publishes the
validated projection to `local-binaries/source-only-v1`.

Before planning, the engine (every `local-build run` and `xtask bootstrap`,
so `./run.sh setup` too) checks the repository's root `node_modules/`
against `package-lock.json` and runs `npm ci` when it is missing or any
non-optional locked package is absent or at a different version. Sealed
package builds (rootfs, shell, coreutils-docs, and others) execute
`node_modules/tsx` from the checkout but must not install it themselves, so
the caller provisions the locked tree. A tree that already matches, such as
one CI installed, is left untouched.

The setup runner compiles the native `xtask` orchestrator with Cargo's
release profile, matching build planning and the other `run.sh` entry points.
Program, SDK and kernel build profiles continue to come from their declared
build steps. Cache validation and package selection use the same engine.

`./run.sh setup` builds this same graph. `./run.sh local-build` runs `xtask
bootstrap packages`, the SDK prerequisites and the same engine step setup's
`xtask bootstrap` runs, and both take their selection from one function
(`supported_tree_products`), so setup publishes every node local-build would
for the same checkout; `--all` works the same way for both. Neither notices a
later checkout change: after switching branches or pulling, the published
projection still reflects the tree it was built from, so run `./run.sh
local-build` (or `./run.sh local-build --plan` to see what is stale) again.

A supported-tree build also checks the binaries its consumers name, which
`scripts/check-browser-binary-supply.ts` finds. Right after planning, before any
node builds, every binary the browser app imports must be an output of a
package the supported set builds; what images need is their products'
dependency closure, which the planner already enforces. After publication,
each browser import, the kernel, rootfs and image-writer artifacts the
browser loads through virtual modules, and every lazy body each active
product's published image references must be a regular file of the
declared size in `local-binaries/source-only-v1`. Either failure ends the
run, naming the path and what needs it. Narrower selections and custom
output roots skip both checks. Vite and browser conformance preflight resolve
the wasm32 rootfs through the package resolver. Without a configured
SourceOnly projection, older checkout rootfs paths are a fallback.

The default output ends with a concise node, cache, build, and product
summary. Pass `--json` to print the canonical machine-readable result instead:

```bash
./run.sh local-build --json
```

For custom product selections or paths, invoke the xtask `local-build run`
command directly. `--product all` selects every active product; omitting
`--product` has the same effect. Multiple `--product <id>` options select only
those products and their transitive package dependencies. `--jobs` bounds
concurrently running nodes; ready nodes start as soon as their own dependencies
finish.

A narrower selection, including the kernel-only build that `./run.sh build
<pkg>` performs first, adds to the published projection instead of replacing
it. Packages the projection already records stay published when every compiled
package in their dependency closure still matches its cache receipt under the
current cache keys. Packages that no longer match are dropped with a
`dropping <pkg> from the published projection` message, so the projection never
names an output that is not current. A later full `./run.sh local-build`
restores them.

A node is reported cached without launching its build child only when its cache
entry and receipt are present and every output it projects into
`local-binaries/source-only-v1` hashes to the receipt's SHA-256. Size alone is
not enough: artifacts embed their fixed-length cache key, so an output left by
an earlier cache key usually has the same size. The finalizer then leaves the
published projection untouched only when it already records this run's exact
package set, cache keys, and receipts.

When it does publish, the finalizer derives the program index and checks every
package's receipt against its current cache key. Within that pass each
package's own inputs are read again at every check, but the keys of its
dependencies are derived once and shared, because a key covers the package's
whole dependency closure and deriving every closure from scratch repeated the
same hashing for each package. Before the new projection goes live, every key is
derived once more from scratch; if any package's inputs changed while the
finalizer ran, publication fails instead of recording a key that no longer
matches.

The machine-readable result contains every selected node and whether it was
newly published or reused from cache. If a node fails, independent work drains
and the command exits nonzero after printing failed and blocked counts. Fix the
failure and run the same command again: successful content-addressed nodes are
reused, while the missing failed node runs again. `--rebuild` deliberately
forces the selected nodes and is not needed for ordinary recovery.

Retrying a failed node while the original aggregate process remains active is
not supported today; that additive workflow is recorded in
[package-management future work](package-management-future-work.md#retry-a-failed-node-during-an-active-aggregate).

### Progress, timing history, and `plan --status`

A full build runs for tens of minutes. The engine therefore makes its progress
and history readable by other tools, so nobody has to inspect processes or
tail logs to guess how far along a build is or how long it will take.

**Progress events.** When `KANDELO_LOCAL_BUILD_EVENTS` names a file,
`local-build run` appends one JSON object per line to it. `xtask bootstrap`,
and therefore `./run.sh setup`, does the same. The writer creates the file if
needed and flushes every line. The first line is
`{"event":"plan","nodes":<n>,"at":<unix seconds>}`. After the up-front cache
check comes `{"event":"cached-check","cached":<n>,"at":...}`. Each scheduler
event follows as `{"event":"<kind>","node":"<name>/<arch>","at":...}`, where
`<kind>` is `ready`, `running`, `succeeded`, `cached`, `reused`, `failed`, or
`blocked`. Products are named `product/<id>`. `scripts/agent-job` sets the
variable and summarizes the file as nodes done out of the total.
`scripts/dev-shell.sh` starts from an empty environment, so `./run.sh setup`,
`./run.sh local-build`, and `./run.sh build <target>` forward the variable
into the dev shell explicitly. If you run xtask under `scripts/dev-shell.sh`
yourself, set the variable inside that shell. A write failure prints one
warning and never fails the build.

**Timing history.** Every node that launches a build child records its wall
time, from `running` to its result, in
`<source cache root>/timings/node-durations.jsonl`. Each record holds the node,
its cache key when the child returned a receipt, the seconds taken, the outcome
(`published`, `reused`, `cached` when the child itself found the entry current,
or `failed`), and a timestamp. Nodes that the up-front check reports cached
never start a child, so they are not recorded. Every completed run also
appends one line to `<source cache root>/timings/runs.jsonl`. That line holds
the predicted and actual seconds, the seconds spent in the scheduler, and the
node, built, and cached counts, plus the job count. Comparing predicted with
actual is how the estimate's accuracy is measured. The source cache root is
shared by every worktree, so all of them build and use one history. `cache-gc`
reads only `roots/`, the compiled cache directories, and its own trash, so it
leaves `timings/` alone.

**`plan --status`.** Before you start a build, this shows which nodes it would
take from the cache and roughly how long the rest would take:

```bash
cargo xtask local-build plan --set packages/sets/local-supported.toml --status
cargo xtask local-build plan --set packages/sets/local-supported.toml --status --json
```

It runs the same up-front cache check as `run` and lists each selected node as
`cached` or `will run`, with the node's median recorded duration. That median
is taken over its 10 most recent non-failed runs. `Source`-kind packages are
never skipped up front, because their child checks the fetched source itself.
They therefore appear as `will run (source check)`. The estimate has two
parts. The first is the larger of two numbers: the longest dependency chain,
weighted by node medians, and the total will-run time divided by the job
count. The second is the median time recent runs spent outside the scheduler:
installing JavaScript dependencies, generating indexes, planning, the cache
check, and finalizing. Cached nodes cost nothing. A will-run node with no
history is counted at the median of the nodes that have history, or at 60
seconds when there is no history at all. The output says how many nodes were
counted this way.

The defaults match `./run.sh setup`: the default source cache root, this
checkout's `local-binaries/source-only-v1`, every product, and the job count
from `--jobs`, then `WASM_POSIX_LOCAL_BUILD_JOBS`, then the CPU count.
`./run.sh local-build` uses 16 jobs, so pass `--jobs 16` to estimate that
command. `--source-cache-root`, `--output-root`, and `--product` work as they
do for `run`.

The dry run writes nothing. It creates no cache directories, does not refresh
last-used stamps, and regenerates neither the catalog nor the program index.
It also takes no cache lock. A `cache-gc` running at the same moment can
therefore make the report slightly out of date, but the report still describes
the tree it read. `--rebuild` and `--verify-cache` turn off the up-front check
in `run`, so the plan does not describe those runs.

## Artifact invalidation model

Use precise artifact concepts when changing CI gates or package cache
keys:

- **Kernel implementation**: Rust kernel behavior changed, but the
  guest-visible contract did not. Build and test a fresh `kernel.wasm`
  against existing package archives; do not rebuild package archives.
- **Guest ABI epoch**: the binary contract compiled into user programs
  changed incompatibly. This is `ABI_VERSION` in
  `crates/shared/src/lib.rs`; a bump intentionally changes every
  library/program cache key, so every package is rebuilt from source
  under the new key.
- **Additive guest ABI surface**: new syscall/export/metadata that keeps
  old binaries valid. Commit the updated ABI snapshot, but do not force a
  package rebuild unless a package's own source changed to use the new
  surface.
- **Package recipe/build input**: package source, manifest, build script,
  SDK wrapper, sysroot/glue input, VFS image builder, or package-system
  publish code changed. Rebuild only packages whose cache keys include
  that input, plus transitive dependents through `depends_on`.
- **Host adapter/runtime ABI**: host TypeScript and kernel-wasm boot
  metadata changed. Rebuild/test the host and kernel together; rebuild
  guest packages only if the guest ABI epoch or package build inputs also
  changed.

The PR change-scope detector should classify paths by effect:

- **Package build input**: can change package cache keys or built
  output bytes; run the package build/validation for the affected
  packages and their transitive dependents.
- **Kernel/runtime**: can change the fresh kernel/runtime/test side of
  the system; build the package set from source and test it against the
  fresh kernel.

Do not use a package rebuild as a proxy for "tests should run."
Kernel/runtime PRs still run their targeted validation without
rebuilding unaffected packages. Unknown non-doc paths should also run
the non-package test gate as a fail-safe, but should not trigger a
package rebuild unless they are package build inputs.

### Current package-backed root and shell images

The base rootfs composes the repository's `rootfs.kandelo-manifest` and
`images/rootfs/packages.kandelo-manifest`. The rootfs package recipe uses
`xtask vfs-image prepare-rootfs` to stage exact dependency artifacts and
record lazy addresses, sizes, digests, and original-program companions in a
build-local fragment. It passes the base manifest and that fragment to
`xtask vfs-image build`. Both commands run in the resolver's own executable.
A direct `scripts/build-rootfs.sh` run uses the same two commands, but lets
`prepare-rootfs` ask the binary resolver which file serves each output, or
read one tree named by `ROOTFS_BINARIES_DIR`. The package list is always a manifest fragment;
the earlier TOML package configuration is no longer read. The shell recipe
uses `xtask vfs-image build-shell` to extend the resolved rootfs artifact
and preserve its kernel ABI. The same command accepts the package selection
for a partial shell.

The shell's ordered sections live in
`images/vfs/manifests/shell/shell.kandelo-manifest`. Use
`artifact=` and `package=` on files and `target=` on symlinks. Add
`lazy_url=` to defer a file. Use `archive` for resident ZIP contents and
`lazy-archive` for a deferred bundle. Deferred bundle
registration records the size and digest from the built package output,
which both hosts verify when downloading it. Keep locked dependency versions in
`packages/registry/shell/package.toml`. The shell checks the recipe graph
against the same manifest ownership fields used to select partial contents.
See [image content manifests](filesystem-layout.md#image-content-manifests)
for the grammar and fragment collision rules.

Service, SDK, and test-image overlays have image manifests under
`images/vfs/manifests/products/`. These declare the guest paths for tracked
configurations, built programs, staged runtime trees, aliases, and generated
files. WordPress and LAMP apply their overlays to the built shell disk.
WordPress Family starts from LAMP and copies selected SQLite files from
WordPress. Shared manifests such as dinit describe layers that recipes
can add independently. Recipe code supplies exact build inputs and
generates state such as database bootstrap files. The product definitions
in `images/vfs/products/` identify the output and its build and boot contracts.

`xtask vfs-image build` accepts named eager outputs and staged trees through
`--artifact <name>=<path>`. For a shell-derived product, `--shell-derived`
binds the output to the digest and size of its exact shell input, inherits the
ABI and partial selection, and checks the product's runtime headroom.
For a standalone product, `--standalone-product` records the current ABI and
checks the output's capacity and resident programs. The opt-in Python image
uses this path with `--resolver-artifacts` to install the CPython interpreter
and expand its runtime ZIP from the exact CPython dependency. Redis uses
ordered stages on an empty filesystem and includes the shared dinit stages.
Nginx uses the shell-derived path and includes the shared dinit stages at the
points declared in its manifest. The image keeps resident account files and
requires either a complete inherited dinit pair or both resolver-provided
binaries. Nginx with PHP-FPM also assembles a temporary build image and
imports the generated opcode cache as a staged tree during final composition.
Nginx with Python uses the same staging process for bytecode. Its manifest
replaces the shell's deferred Python archive with the resident interpreter
and standard library before running the build guest.
The standalone Kandelo SDK stages the verified sysroot and matching Clang
resource headers, then uses the manifest to install them alongside libc++,
the driver, and the SDK's command aliases.
Both standalone MariaDB architectures use the same contents manifest and
shared dinit stages. They reuse the shell's coreutils aliases with resident
coreutils and install bootstrap SQL from the exact MariaDB dependency.
The upstream SQLite test image uses the same coreutils aliases when it
embeds coreutils. Its manifest excludes generated build files from the
staged tests and checks the remaining tree for collisions with tool aliases.
WordPress composes its service configuration and staged source on the shell.
The build guest prepares the SQLite database and opcode cache, which the
final manifest imports with their guest permissions and ownership.

The standalone rootfs builder uses the verified published program tree
when no artifact authority is selected. An explicit
`WASM_POSIX_BINARY_RESOLVER_REPO_ROOT` keeps resolution in that repository;
the current checkout's published tree must not override it. Explicit
binary directories and resolved output maps likewise retain their inputs.

The rootfs package embeds `login` because the terminal session needs it at
boot. `sudo-lite`, upstream `sudo`, and the ordinary command set remain lazy
package outputs. All three privileged commands are installed as root-owned
`04755` files; ordinary VFS mode and mount semantics decide their credential
effect. The image-owned experimental terminal declaration starts
`login -p -f maker` once and then uses `login -p` after logout.

The browser shell embeds Bash because the default login immediately runs it.
Its manifest uses `materialize=in-place` to keep the inherited Bash inode and
its `/bin/sh` alias.
NetHack's manifest assigns the setgid mode to the verified deferred executable
with `archive_member=` and resolves the shared playground's `group=games`
from the inherited account database.
Optional eSpeak voice data and desktop assets are verified lazy ZIP archives
at `/usr/share/espeak-ng-data` and `/usr/share/kandelo`; ordinary file reads
fetch the complete archive on first use and inflate members as needed. The
rootfs's `/usr/share/misc/magic` is a standalone lazy file, fetched when
`file` loads its database. The browser's ordinary and grouped deployments and
the Node resolver map these image-owned references to the same package bytes.
The shell also defers both CA bundle paths to the verified
`ca-certificates.zip` data package. They remain separate guest files:
replacing the browser session's `/etc/ssl/certs/ca-certificates.crt`
does not change `/etc/ssl/cert.pem`. The base rootfs still embeds its
trust roots. Terminal definitions and libinput device quirks remain
eager.

Each derived image verifies and records the exact package-shell digest and
bytes. It therefore cannot silently combine a new Node, nginx, PHP, or
WordPress payload with an older shell. The shell recipe also owns the complete
source closure used by its image tools; imported repository modules are
explicit build inputs.

### Image eager-content budgets

Eager content is the part of an image a machine needs before it can run
anything: every visitor downloads it, decompresses it and holds it in VFS
memory before the first prompt. Lazy files and lazy archives cost nothing
at boot. Choosing one over the other is a one-line decision in a composer,
so an image can grow without anyone deciding that it should. The browser
shell did exactly that: an eager copy of the xkeyboard-config keymap tree
(293 files, 3,332,352 bytes) took the compressed `shell.kandelo-disk` from
1,047,839 to 1,436,395 bytes, and no check noticed. Moving that tree to a
lazy archive brought it back down.

The shell composer, `xtask vfs-image build-shell`, enforces the budget in
`packages/registry/shell/eager-budget.json`. It fails
the package build, writing no image, when any of three limits is exceeded:

| Limit | Measures | Why this number |
|---|---|---|
| `maxEagerBytes` | Sum of the sizes of regular files stored in the image (not deferred), once per inode | Deterministic and attributable to paths, so a failure can say what grew; also the boot memory cost |
| `maxEagerFiles` | Count of the same files | Many small files cost directory and inode records and boot work beyond their bytes |
| `maxCompressedBytes` | Size of the zstd-19 `shell.kandelo-disk` | What a visitor downloads; also catches growth in lazy-file records and directories that adds no eager bytes |

The measurement (`tools/xtask/src/vfs_image_build/eager_budget.rs`) walks
the composer's own tree just before serialization, so it runs on the normal
package path rather than as a separate check over a published artifact.
`xtask vfs-image describe` reads the written image the way the kernel does
and agrees with it: the eager set is its entries of `kind` `file` that
carry a `content_sha256`. The failure message names the budget file, each
exceeded limit with the current total and the value recorded when the
budget was set, and the largest eager directories and files.

The budget file also records `measured`, the image's totals when the
limits were last set. Each limit may sit at most 5% above that
measurement (the file count gets at least four files of slack), so a
budget cannot be loosened far enough to hide future growth. The reader
rejects a budget that breaks this rule, has unknown keys, or omits its
explanatory `why`, `measurement` and `raising` fields.

When the build fails on the budget:

1. Ask whether the new content can be lazy. The shell fragments declare
   deferred programs and data, fetched on first read on Node and in the browser.
2. If it must be present at boot, raise the limits and update `measured`
   to the new image's totals in a commit whose message names the content,
   its size, and why it must be eager. The failure message prints the
   current eager totals; a successful build logs all three
   (`shell eager-content budget: ...`), and `xtask vfs-image describe`
   on the new image reports the eager files and their sizes.
3. When content shrinks, lower the limits in the same change so the
   headroom stays small.

The budget file is a declared input of the shell package, so changing it
re-runs the composition.

### Canonical VFS product authority

Canonical VFS product manifests are the lasting product authority. The TOML
files under `images/vfs/products/` own stable product identity, architecture,
output filename, the builder adapter, product composition, declared software
roots and roles, embedded-versus-lazy intent, filesystem and boot intent, and
evidence definitions. Their generated catalog is a canonical projection, not
a second place to edit product intent.

Pages and tests select products through registries owned by those consumers.
Software recipes in `packages/registry/` own portable source, license,
dependency, output, and build facts, including the image packages built
through the normal resolver. Product manifests and consumer registries do
not by themselves establish a hosted publication workflow; see
[repository organization](repository-organization.md#github-pages-publication).

### Reproducible VFS image packages

Installed guest paths follow [Kandelo's FHS layout](filesystem-layout.md),
including lazy archive members and package runtime files. Shipped tools use
one canonical command path and leave `/usr/local` to the administrator.

A VFS image package (`web-stack-vfs`, `wordpress`, `lamp`, …) is cached by
its cache key like any other package, so two builds under the same key must
produce the same bytes. When they do not, the resolver keeps whichever build
published first ("concurrent cache winner differs from staged build; winner
preserved and receipts recorded") and writes a
`.<key>.kandelo-rebuild-mismatch.<a>.<b>.json` receipt beside the cache
entry. Two builds of the same key then disagree about the artifact, and the
later build's bytes are thrown away. Builds of one key no longer overlap (see
[Concurrent builds of one cache key](#concurrent-builds-of-one-cache-key)),
so the mismatch shows up when an existing key is rebuilt, such as with
`--rebuild`.

What each producer step does to keep its bytes a function of its inputs:

- **File metadata.** The image writer stamps every inode with
  `SOURCE_DATE_EPOCH`, or `KANDELO_REFERENCE_EPOCH_SECONDS` when unset
  (`images/vfs/scripts/vfs-image-helpers.ts`). The Nix dev shell sets
  `SOURCE_DATE_EPOCH=315532800` (1980-01-01), so that is the instant package
  builds ship. The image module's live tree carries the reference instant
  instead, so any build step that boots Kandelo and records timestamps must
  boot an export stamped the same way as the final image; the opcache
  prewarm does.
- **Prewarmed PHP opcache** (`images/vfs/scripts/opcache-prewarm.ts`). The
  build boots Kandelo and compiles the PHP source through the same PHP-FPM
  executable that runs the image. The file-cache identity includes functions
  registered by the SAPI. The image ships the resulting `.bin` files under
  `/var/cache/opcache`. Upstream opcache writes its
  shared-memory bookkeeping into each file; with
  `opcache.validate_timestamps=1` that includes the compile's wall-clock
  second (`dynamic_members.revalidate`), which the file-cache loader never
  reads. The PHP recipe (`packages/registry/php/build-php.sh`, "Upstream
  reproducibility defect") clears those fields and the header's padding in
  the serialized copy and zeroes the file-cache persistence arena (matching
  upstream's shared-memory path), so allocator padding cannot leak into
  cache files. It also clears the unused user-function argument-default field
  in the serialized copy. Actual defaults remain in their bytecode. The Web
  Stack, standalone WordPress and LAMP images also seed the build
  guest's entropy at the image epoch. Repeated compiles with real entropy
  changed bytes and checksums in their `.bin` files.
  `host/test/opcache-prewarm.test.ts`
  runs the prewarm twice, more than a second apart, and requires identical
  `.bin` files. OPcache also records each source file's mtime, and a runtime
  with `opcache.validate_timestamps=1` (`web-stack-vfs`) unlinks any entry
  whose recorded mtime differs from the shipped file's; "writes entries a
  timestamp-validating runtime accepts" in the same file covers that.
- **Build-time installers** (`images/vfs/scripts/wordpress-preinstall.ts`).
  The `wordpress` and `lamp` images run WordPress's installer during the
  build (and `lamp` bootstraps MariaDB first), so a machine boots already
  installed. The installer reads the clock (`user_registered`, post dates,
  `admin_email_lifespan`, MariaDB's time-based table UUIDs) and the entropy
  source (the admin password's bcrypt salt), so with the real clock and real
  entropy no two builds agreed. The kernels these builds boot therefore run
  in **deterministic image-build mode** (`NodeKernelHost`'s
  `imageBuildDeterminism`; `crates/runtime-core/src/image_build_determinism.rs`):
  the guest's `CLOCK_REALTIME` starts at `SOURCE_DATE_EPOCH` (the instant the
  image writer stamps on every inode, so a fresh image reads as built on
  1980-01-01 in the dev shell), the guest's monotonic clock starts at a fixed
  base, and every entropy read (`getrandom`, `/dev/urandom`, the interface
  MAC) draws from a stream seeded by the build. Both are per task: each
  task's clock counts its own reads (a little over a microsecond each, so
  software that polls for the clock to change still progresses) plus the
  sleeps and timed waits it ran to their timeout, and each process's entropy
  stream is named by its creation order rather than its pid. The kernel's own
  deadlines stay on the real clock, so timeouts still expire in real time.
  The mode has no syscall, is set once before the first process, and only
  the Node image builders can ask for it; the browser host cannot express it.
  One visible consequence: a fresh machine's WordPress was installed "on"
  the build's epoch, so its admin email re-verification date has long
  passed. The demo images ship an mu-plugin
  (`WORDPRESS_DEMO_ADMIN_EMAIL_MU_PLUGIN` in
  `apps/browser-demos/lib/init/wordpress-runtime-config.ts`) that turns that
  prompt off; the demo admin address is a placeholder, so the prompt had no
  meaning, and it stopped the guide's "Log in as admin" flow.

  Seeded entropy is public: anyone can rebuild an image and recompute every
  "random" byte it contains, and every download of one image contains the
  same bytes (as every download always did). So the images carry no secrets.
  The build installs with public placeholder keys and salts, and each
  machine's **first boot** writes its own WordPress keys and salts from its
  real entropy (the `wordpress-secrets` dinit service,
  `images/vfs/scripts/wordpress-first-boot.ts`, which PHP-FPM depends on).
  `wp-config.php` requires `/etc/kandelo/wordpress-secrets.php`; the image
  ships only a placeholder there that stops WordPress with an explanation,
  so a machine whose service did not run fails loudly instead of running on
  shared or missing keys. The service uses bash builtins only (`$SRANDOM`),
  because every program a first boot starts sits on the path to the first
  page; a coreutils pipeline cost about four seconds of first response on
  Node. The service is
  idempotent: a later boot of the same filesystem keeps the machine's
  secrets, a fresh boot of the image makes new ones. Today neither host
  persists a machine's filesystem across reloads (a browser reload is a
  fresh boot), so every boot is a first boot.

  Why this design, and not the alternatives:
  - *Install on first boot* would make the images reproducible with no new
    kernel mode, but every first boot would pay the installer (bootstrap,
    schema creation, bcrypt) that the build-time install exists to avoid.
  - *Deterministic build only, no rotation* would publish every machine's
    cookie-signing keys to anyone who can run the build.
  - *Accept non-reproducible images* leaves the cache-key contract broken
    and the build's secrets shared by every download anyway.
  - *Rewriting rows or files after the installer ran* would hide where the
    bytes come from instead of controlling them.

  The admin account keeps the demo's published credential (`admin` /
  `password`, which the demo guide's "Log in as admin" action types for the
  user) by design, but the build hashed it with seeded entropy, so every
  image carried the identical hash. An mu-plugin
  (`wordpressAdminRehashMuPlugin` in the same file) re-hashes it with the
  machine's own salt on the machine's first request, through WordPress's
  own `wp_set_password`, and records an option so it runs once per machine.
  It is an mu-plugin rather than part of the boot service because the hash
  needs PHP and the images ship `php-fpm` but no PHP CLI. It leaves a
  password the owner already changed alone.

  Residual risks, recorded rather than hidden:
  - The admin password is public until the machine's owner changes it:
    anyone who can reach a machine's WordPress can log in. That is the
    demo's intended behaviour; only the shared hash was removed.
  - LAMP's MariaDB runs with `--skip-grant-tables --skip-networking`: it has
    no credentials to rotate and is reachable only through its socket inside
    the machine.

  `host/test/image-build-determinism.test.ts` pins the mode (two boots with
  one seed agree, a different seed differs, a normal boot stays real);
  `host/test/wordpress-first-boot-secrets.test.ts` pins the key rotation
  and `host/test/wordpress-admin-rehash.test.ts` the admin hash re-salting.

**`wordpress` is byte-reproducible.** Two builds under one key produce the
same image, database and prewarmed opcache included.

**Known gap: `lamp` is not byte-reproducible.** Two builds of the
`lamp` package under one cache key still produce different images, so the
resolver keeps whichever build publishes first and records a
rebuild-mismatch receipt for the other. Everything WordPress writes is
identical between builds; the differences are all under `/var/lib/mysql`, from
MariaDB's bootstrap, between 2 and about 76 files per pair of builds:

- **InnoDB redo log and system tablespace (every pair).** After bootstrap
  the log sequence number was 43931 in some builds and 43943 in others,
  and even when the numbers agree about 970 bytes of `ib_logfile0` and
  12 bytes of two `ibdata1` pages differ. InnoDB's background threads
  (purge, page cleaner, the master thread) write mini-transactions to the
  redo log concurrently with the bootstrap thread, and the order in which
  those land -- and so the log positions and page contents -- depends on
  how the host happened to schedule the threads.
- **Time-based table IDs (some pairs).** MariaDB stamps a time-based UUID
  into every Aria `.MAI` header and `aria_log_control` (the server's Aria
  UUID) and into each system table's `.frm` (its table version). It builds
  them from its monotonic clock. In deterministic image-build mode that
  clock counts the calling thread's own reads, and the bootstrap thread
  reads it a different number of times depending on how often it had to
  wait for the background threads, so one byte of the ID moves.

**Why the deterministic clock and entropy cannot fix it.** Both
differences are the order in which threads run, not what a thread reads
from the clock or the entropy source. Fewer InnoDB purge and I/O threads,
a slow shutdown (`innodb_fast_shutdown=0`) and turning off timer-driven
background work (`MARIADB_BUILD_ONLY_ARGS`) all shrank the difference but
did not remove it, because any two threads running at once can still
interleave in more than one order.

**What will fix it: serialized build-time scheduling** (the maintainer's
chosen direction). A build-time kernel would run its guest threads
one at a time in a fixed order: a run token that only the kernel grants,
passed at syscall boundaries, with the kernel choosing which runnable
thread proceeds and advancing virtual time only when every thread is
blocked. The order would then depend only on what the guests do, never on
host timing, and MariaDB's bootstrap would be as reproducible as the
WordPress install. It is the general fix: any threaded installer benefits,
where the alternatives (a pinned pre-bootstrapped `/var/lib/mysql`, or accepting
`lamp` as non-reproducible) fix one package or none.

**Why the scheduler waits for blocking waits to move into Rust.** To
choose the next thread deterministically, the kernel must know every
thread's state (running, runnable, or blocked and on what) and must
decide every wakeup itself. Today most of that lives in the host:
`futex` waits and wakes are handled entirely in
`host/src/kernel-worker.ts` with `Atomics.waitAsync`/`Atomics.notify`,
and the Rust kernel never sees them; sleeps, `waitpid`, signal waits and
the poll/select/accept/lock retries are parked in host lists and resumed
by host timers, several of them polling every 10, 50 or 500 ms of real
time. A wakeup decided by a host timer arrives at a real-time moment, so
a scheduler on top of it would still depend on host timing; and building
the scheduler in TypeScript would grow the host kernel surface the
Rust-first contract is shrinking. So the order is: first move futex,
sleep, timed-wait and `waitpid` parking into the Rust wait queue
(`crates/runtime-core/src/wait_queue.rs`, which already owns the
deadlines), then add the scheduler in Rust on top. Until then the gap
stays recorded here and in `docs/future-improvements.md` ("MariaDB's
bootstrap is not reproducible").

What the build already does, so the remaining difference is only thread
order: the bootstrap runs to completion instead of a fixed wait and a
kill, the server shuts down slowly, and `/var/lib/mysql` lives in the booted
kernel's own filesystem rather than a host directory, which removed the
build host's case sensitivity (macOS made MariaDB set
`lower_case_table_names=2`) from the image.

To find which files inside two builds of an image differ, run
`cargo run -p xtask --target <host-target> -- vfs-image diff <a> <b>`. It also
compares a VFSI image with a KIFS v3 one, by their files and metadata. The
determinism check
(`xtask check-determinism`) compares build output trees file by file; when
a `.vfs` or `.kandelo-disk` differs it decodes both images and names the
differing files inside them. `check-determinism diff <dir-a> <dir-b>` does
this for two already-built trees, and `run` accepts `--product` more than
once (for example `--product browser-main-shell --product
browser-web-stack`) to build and compare several products together.
`scripts/check-determinism.sh` does so by default for the main shell and the
three images that run software at build time (`browser-web-stack`,
`browser-wordpress`, `browser-lamp`); `browser-lamp` is expected to fail
until the known gap above is closed. From a
cold source cache `run` does not currently complete when `faketime` is on
`PATH`, as it is in the dev shell; see `docs/future-improvements.md`
("`check-determinism run` cannot fetch sources under its fake clock").

## Schema: `package.toml` (recipe) + `build.toml` (project view)

Every package ships TWO TOML files in `packages/registry/<name>/`:

```
packages/registry/zlib/
    package.toml              ← the recipe (project-agnostic)
    build.toml                ← project's build + publish state
    build-zlib.sh             ← builds it (invoked by the resolver)
```

The split separates the portable recipe from this project's build state:

- **`package.toml`** carries identity-and-constraints: who the
  package is, what it depends on, where its source comes from,
  what license it ships under. **Project-agnostic** — the exact
  same `package.toml` would work in any project that wants to
  consume this package.
- **`build.toml`** carries this project's view: which commit built
  it, its declared build inputs, and its cache-key `revision`.
  **Project-specific** — every fork or downstream consumer gets its
  own `build.toml`.

### `package.toml`

Required fields:

```toml
name = "zlib"              # logical library name; one safe path component
version = "1.3.1"          # upstream version; one safe path component
depends_on = []            # ["zlib@1.3.1", ...] — exact versions, no ranges

[source]
url = "https://github.com/madler/zlib/releases/download/v1.3.1/zlib-1.3.1.tar.gz"
sha256 = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23"
provider = "archive"

[license]
spdx = "Zlib"              # SPDX identifier
url = "https://github.com/madler/zlib/blob/v1.3.1/LICENSE"  # optional
```

Optional sections:

```toml
kernel_abi = 11            # required when a [build] block is present
arches = ["wasm32"]        # opt-in target arches; default: ["wasm32"]

[build]
script_path = "packages/registry/zlib/build-zlib.sh"

[outputs]
libs = ["lib/libz.a"]                            # must exist post-build
headers = ["include/zlib.h", "include/zconf.h"]
pkgconfig = ["lib/pkgconfig/zlib.pc"]
files = ["share/runtime-data.bin"]                   # other runtime data
```

`[source].provider` declares how source bytes enter a local build:

- `archive` requires a nonzero 64-character lowercase SHA-256 and a supported
  archive suffix. Query strings and fragments do not affect suffix detection.
  Executable PHP archives (`.phar`) are staged intact as `source.phar` so
  PHP can verify their signatures at runtime; member exclusions are unsupported.
- `repository` requires the all-zero SHA sentinel. Its source-only identity is
  the declared `build.toml.inputs` closure from the current repository, not a
  Git branch, `HEAD`, or `build.toml.commit`.
- `dev-shell` requires the all-zero SHA sentinel. It is currently used only by
  `libcxx`, whose identity binds the exact LLVM 23.1.3 compiler and Nix source
  paths supplied by the repository dev shell.

## Schema: `package.toml` (recipe) + `build.toml` (project view)

Every package ships TWO TOML files in `packages/registry/<name>/`:

```
packages/registry/zlib/
    package.toml              ← the recipe (project-agnostic)
    build.toml                ← project's build + publish state
    build-zlib.sh             ← builds it (invoked by the resolver)
```

The split separates the portable recipe from this project's build state:

- **`package.toml`** carries identity-and-constraints: who the
  package is, what it depends on, where its source comes from,
  what license it ships under. **Project-agnostic** — the exact
  same `package.toml` would work in any project that wants to
  consume this package.
- **`build.toml`** carries this project's view: which commit built
  it, its declared build inputs, and its cache-key `revision`.
  **Project-specific** — every fork or downstream consumer gets its
  own `build.toml`.

### `package.toml`

Required fields:

```toml
name = "zlib"              # logical library name; one safe path component
version = "1.3.1"          # upstream version; one safe path component
depends_on = []            # ["zlib@1.3.1", ...] — exact versions, no ranges

[source]
url = "https://github.com/madler/zlib/releases/download/v1.3.1/zlib-1.3.1.tar.gz"
sha256 = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23"
provider = "archive"

[license]
spdx = "Zlib"              # SPDX identifier
url = "https://github.com/madler/zlib/blob/v1.3.1/LICENSE"  # optional
```

Optional sections:

```toml
kernel_abi = 11            # required when a [build] block is present
arches = ["wasm32"]        # opt-in target arches; default: ["wasm32"]

[build]
script_path = "packages/registry/zlib/build-zlib.sh"

[outputs]
libs = ["lib/libz.a"]                            # must exist post-build
headers = ["include/zlib.h", "include/zconf.h"]
pkgconfig = ["lib/pkgconfig/zlib.pc"]
files = ["share/runtime-data.bin"]                   # other runtime data
```

`[source].provider` declares how source bytes enter a local build:

- `archive` requires a nonzero 64-character lowercase SHA-256 and a supported
  archive suffix. Query strings and fragments do not affect suffix detection.
- `repository` requires the all-zero SHA sentinel. Its source-only identity is
  the declared `build.toml.inputs` closure from the current repository, not a
  Git branch, `HEAD`, or `build.toml.commit`.
- `dev-shell` requires the all-zero SHA sentinel. It is currently used only by
  `libcxx`, whose identity binds the exact LLVM 23.1.3 compiler and Nix source
  paths supplied by the repository dev shell.

The checked-in local-supported authority must spell the provider explicitly.
For compatibility, source and archived manifests that predate this field still
parse: a nonzero SHA infers `archive`, while the all-zero sentinel infers
`repository`. Explicitness is migration metadata and never changes semantic
cache identity.

Source-only Repository and DevShell declared-input hashing currently requires
Unix descriptor-relative filesystem validation. Native Unix hosts, the Nix
development shell on Unix, and Linux under Windows Subsystem for Linux (WSL)
use that supported path. Native non-Unix hosts fail before cache lookup with a
stable unsupported-platform error; native Windows support requires a future,
separately reviewed reparse-safe handle traversal. This boundary does not
restrict Archive providers or the Default resolution policy.

`source.extract_exclude_members` is an exceptional Archive-only compatibility
boundary for a verified upstream archive whose members cannot be materialized
safely on the host filesystem. Examples are a root `BUILD` file alongside a
`build/` directory on case-insensitive macOS volumes, and a symbolic link into
a sibling upstream checkout that leaves the extraction destination once the
wrapper directory is flattened. Each value is the exact normalized portable
member path before single-wrapper-directory flattening. Values must be sorted,
unique, and may name only regular files or symbolic links; the recipe must not
use the excluded member. Extraction fails if an authorized member is absent,
duplicated, or has another type; no unlisted member is omitted. The verified archive bytes remain unchanged in the shared source
cache, while the nonempty exclusion list participates in the SourceOnly cache
identity. Do not use this field to remove ordinary unwanted upstream content.

Archive bytes use only their verified SHA-256 as the immutable shared-source
identity. Provider, package, Application Binary Interface (ABI), and compiled
artifact policy do not enter that archive-cache address. Source-only compiled
keys separately bind provider semantics and declared build inputs.

The in-tree repository-backed recipes `lsof`, `modeset`, and
`posix-utils-lite` use `[source].url` as the authoritative Kandelo repository
and the all-zero SHA as a mode sentinel.

Source `package.toml` and project `build.toml` apply the same
`[build].script_path` contract: a nonempty ASCII repository-relative path of
normal components using only letters, digits, `.`, `_`, `@`, `+`, and `-`.
The complete path is at most 4096 bytes, each component is at most 255 bytes,
and absolute paths, empty components, `.`/`..`, backslashes, controls, and
whitespace are rejected. Historical archived manifests remain parseable for
artifact compatibility; the source-build resolver never executes their legacy
script field.

A recipe that does not use the Kandelo compiler, SDK, or sysroot can declare:

```toml
[build]
script_path = "packages/registry/bash-docs/build-bash-docs.sh"
toolchain = "none"
```

`toolchain` accepts `"sdk"` (the default) or `"none"`. This is an author
assertion about the build, not a package category. Copying, template
substitution, and archiving upstream man pages qualify. A documentation
recipe that compiles code or uses the SDK/sysroot must keep `"sdk"`.
Coreutils-docs retains the default and its real guest-program dependencies.

For `"none"`, the resolver removes SDK directories from the recipe's PATH
(including sibling checkouts and directory aliases), clears inherited C
compiler/linker selections and flags, and skips standalone sysroot
preparation for the target. Packaging tools remain available. Aggregate
builds still prepare the SDK for the compiled packages in their graph.

This catches ordinary accidental SDK commands; it is not filesystem or
process isolation. A script can still source sdk/activate.sh, use absolute
compiler paths, read the sysroot, or invoke a native compiler. Those uses
violate the declaration. Review the script and its sourced helpers before
opting out; retain every real build input and dependency. Readonly mounts
would prevent mutations but would not detect these undeclared reads.

Program packages use `[[outputs]]` for executable/side-module artifacts. A
non-Wasm file required at runtime is declared separately so it remains part of
the same reproducible archive and cache key:

```toml
[[outputs]]
name = "php"
wasm = "php.wasm"

[[runtime_files]]
artifact = "icu.dat"                 # relative to the package cache/archive
guest_path = "/usr/lib/php/icu.dat"  # installation path in a VFS image
mode = 420                            # optional decimal TOML; default 0644
```

`[[runtime_files]]` is program-only. Artifact paths are normalized portable
relative paths; guest paths are normalized absolute POSIX paths; files,
ancestor paths, and resolver-mirror destinations may not collide. The resolver
requires regular non-symlink runtime files after fresh builds and cache
hits. It mirrors them at
`{local-,}binaries/programs/<arch>/<package>/<artifact>` independently of the
number of `[[outputs]]` entries.

### Fork optimization profiles

Program packages can set a top-level `[fork_optimization]` default and
override individual fields under `[outputs.fork_optimization]`.

```toml
[fork_optimization]
pre = "Oz"

[[outputs]]
name = "tool"
wasm = "tool.wasm"

[outputs.fork_optimization]
pre = "none"
require_facts = true

[[outputs]]
name = "helper"
wasm = "helper.wasm"

[outputs.fork_optimization]
resume = "replay"
pre = "O2"
post = "Oz"
```

`pre` accepts `none` (the default), `O2` and `Oz`. `require_facts` defaults
to false. Set it to true when the output must use compiler facts with at
least one linked function binding. It is incompatible with
pre-optimization. Leave `pre` at `none` unless a measurement of the program
favors it: optimizing first makes most programs slower. The instrumenter
refuses it for a program that links the SDK's guest-local continuations, whose
placeholder functions must reach it as they were linked
([optimization around instrumentation](fork-instrumentation.md#optimization-around-instrumentation)).

`resume` chooses how the output resumes its saved fork frames. `on-demand`
(the default) emits capture code only and lets the host generate the
resuming code (the
[`kandelo.fork-resume.v1`](program-extensions.md#fork-resume-version-1)
extension; see [on-demand resume](fork-instrumentation.md#on-demand-resume)).
`replay` compiles the resuming code into the program. `post` chooses the
optimizer level after replay instrumentation: `Os` (the default), `O2` or
`Oz`. On-demand output runs no post-optimizer, because its resume map names
exact offsets in the instrumented code, so `post` needs `resume = "replay"`.

The installer applies nondefault profiles to raw wasm32 main executables
that import `kernel.kernel_fork` and use `fork_instrumentation = "auto"`.
Pass the original link to `install_local_binary` for a profiled output.
Package defaults apply to auto-instrumented Wasm declarations. Set the
output fields to their defaults for outputs that need their established
preparation path, such as side modules and copies of prepared executables.
The resolver keys each nondefault effective profile with its output and
supplies the settings through sealed output metadata.

See [optimization around instrumentation](fork-instrumentation.md#optimization-around-instrumentation)
for the pre-pass and its analysis.

### Shared-memory outputs

An SDK program can declare a separate compatible executable as a normal ZIP
output. The source name refers to another ordinary output of the same producer:

```toml
[[outputs]]
name = "probe"
wasm = "probe.wasm"

[[outputs]]
name = "probe-shared"
wasm = "probe-shared.zip"
shared_memory_from = "probe"
fork_instrumentation = "disabled"
```

The recipe produces `probe.wasm`. Before publication, the normal resolver invokes
`wasm32posix-shared-memory` and creates a deterministic ZIP containing executable
`program.wasm`. The derived output must disable ordinary fork instrumentation
because translation consumes the already instrumented source. A source that
resumes forks on demand, as the default does, is translated with its fork
resume map, so its grouped variant resumes on demand too
([fork instrumentation](fork-instrumentation.md#on-demand-resume)). Chained outputs,
side modules, stale ABI contracts and unsupported architectures are rejected;
this setting currently supports SDK memory32 executables only. The source remains
ordinary and is never rewritten. Adding an output follows the existing
multi-output mirror directory rules.

The setting and translator/helper source closure enter the producer's cache key.
Fresh builds, cache admission and complete local receipts validate the archive,
source digest, shared-memory layout and current program ABI contract. Standalone
local installation derives the output when collecting the complete generation.

For image recipes the resolver supplies `WASM_POSIX_DEP_SHARED_MEMORY_OUTPUTS`, a
readonly bounded JSON handoff in the private work directory. It identifies the
consumer and the reachable declared producer outputs with source SHA-256,
verified archive path, normal resolver URI, byte length and SHA-256. The shell
composer registers these through normal lazy archives at
`/usr/libexec/kandelo/memory-group/<source-sha256>/program.wasm`. No central program
list or desktop dependency is required. The runtime retains kernel descriptor
binding; availability in an image does not opt an ordinary launch into sharing.
See [shared-memory groups](shared-memory-groups.md) for launch and trust limits.

**Side-module variants.** A grouped process loads a side module only through
its translated variant, so the resolver derives one for each side module a
grouped process may load (`tools/xtask/src/shared_memory_side_modules.rs`):

- a program with a `shared_memory_from` output derives one for each `.so`
  `[[runtime_files]]` artifact. The manifest loader declares it as a derived
  ZIP output beside the source (`lib/scummvm/libsky.so` →
  `lib/scummvm/libsky-shared.zip`, output name `libsky-shared`), so it is
  receipted, mirrored and validated like any output and reaches image
  recipes through the same `WASM_POSIX_DEP_SHARED_MEMORY_OUTPUTS` handoff,
  keyed by the SHA-256 of the installed library;
- a library derives one for each `.so` in `[outputs].libs`, as a declared
  output beside it (`lib/libfoo.so` → `lib/libfoo-shared.wasm`). Fresh
  builds, cache admission and complete receipts validate it like any
  declared output, and also require its layout to name the SHA-256 of the
  library beside it. A bundle that installs the library installs the variant
  at `/usr/libexec/kandelo/memory-group/<sha256 of the library>/program.wasm`
  (the Node bundle does).

**Run-time side modules.** A program that opens a library by name at run
time needs the library's side module in its image. Nothing in the program's
own outputs names it, and the package that does the loading is often a static
library linked into the program (sdl2 into ffplay), so two declarations say
it (`tools/xtask/src/runtime_side_modules.rs`):

```toml
# libudev-zero/package.toml: where an image installs the side module.
[outputs]
libs = ["lib/libudev.a", "lib/libudev.so"]
files = ["lib/libudev-imports.txt"]   # what a loading program exports

[[side_modules]]
artifact = "lib/libudev.so"          # a .so of [outputs].libs
guest_path = "/usr/lib/libudev.so.1" # the name programs open

# sdl2/package.toml: the libraries its programs load at run time.
depends_on = ["libudev-zero@1.0.5", ...]
runtime_libraries = ["libudev-zero@1.0.5"]
```

Each `runtime_libraries` entry must also be in `depends_on`, and must name a
library with `[[side_modules]]`, which in turn needs its grouped variants.
For an image recipe, the resolver walks the image's dependency closure and
hands it every side module that a package in the closure lists, through
`WASM_POSIX_DEP_RUNTIME_SIDE_MODULES`, a readonly bounded JSON file in the
private work directory: the library's guest path, and the library file and
its variant from the library's validated cache entry, each with its size,
SHA-256 and program-mirror path. The shell composer installs both as lazy
files, like every program it adds: the library at its guest path and the
variant at `/usr/libexec/kandelo/memory-group/<sha256 of the library>/program.wasm`
(`tools/xtask/src/vfs_image_build/resolver_inputs.rs`); two packages that load one
library install it once, and different bytes at one path are refused. A
static link is not a run-time load: libinput links libudev.a and lists
nothing, so a compositor image carries no `libudev.so.1` on its account.
A partial image's closure holds only its selected programs, so it carries
only what they load. Both declarations enter the declaring package's cache
key.

**Linked shared libraries.** A program that is
[linked against a shared library](sdk-guide.md#programs-that-share-libraries)
names it in its own file, and so does a library linked against another. The
resolver reads the names there, so neither the program's package nor the image
declares anything, and `runtime_libraries` stays for libraries that programs
open with `dlopen`. The library's package says in `[[side_modules]]` where it is
installed, as above; the file name in `guest_path` must be its `-soname`. An
image then gets every library that the programs in its dependency closure
name, and the libraries those need. A build fails when an output names a
library that no package in its closure installs, unless the package itself
provides it. The resolver does not look inside an output that is an archive:
a package that ships its programs only in one still has to list their libraries
in `runtime_libraries`.

A library with `[[side_modules]]` is the one kind of library the program
mirror carries: each side module and its grouped variant are projected under
`programs/<arch>/<library>/` (`programs/wasm32/libudev-zero/lib/libudev.so`
and `lib/libudev-shared.wasm`) and listed in the program-package index as
runtime-file members, both with the side module's guest path. The image
records `kandelo-lazy:<mirror path>` for each, so the dev server, the Node
host and a deployment's asset group serve them as they serve programs' lazy
files. The projection is derived from `[[side_modules]]`
(`DepsManifest::mirror_runtime_files`), so it adds nothing to the library's
cache key. Every mirror carries them: the source-only projection
(`local-binaries/source-only-v1`) copies them, and a `--binaries-dir`
publication of the resolver cache (a host that uses fetched binaries) links
them into the library's generation under the cache's `libs/` namespace,
which the binary resolver accepts as a fetched generation and
`scripts/stage-portable-resolver-binaries.sh` transports beside program
generations. The direct local tier (`local-binaries/programs/`) holds
program generations only; a local build serves a library's side modules
from the source-only projection.
The binary resolver's executable-program policy (an entry point, the ABI
export, only the program extensions every backend supports) judges every
projected member named `.wasm` except a library's side modules. The
projection marks those members `"sideModule": true` (a library's
`[[side_modules]]` modules and their grouped variants): a side module has
no `_start`, and a grouped variant imports the memory-group extensions only
a grouped Worker supplies. The loader that maps a side module judges it
there (inspection at `dlopen`; the variant's identity, layout and ABI in
runtime-core's side-module variant admission). A program's own
`[[runtime_files]]` named `.wasm` carry no mark and stay judged as
executables.

A side module takes its libc, and anything else it does not define, from the
program that loads it: each function it imports from `env` and each symbol it
imports through `GOT.func` or `GOT.mem` must be an export of the program, or
`dlopen` fails ("unresolved side module binding: <symbol>: <library>", from
libc's loader as it binds the module's imports). wasm-ld gives each exported
symbol a row in the program's dynamic symbol index, and the loader binds from
that row ([side module mapping version 2](program-extensions.md#side-module-mapping-version-2)). A static program links
only the libc members it calls, so it must be linked with
`-Wl,-u,<symbol> -Wl,--export=<symbol>` for each. Three pieces make that hold
(`tools/xtask/src/side_module_imports.rs`):

- **The list.** A library with `[[side_modules]]` installs, beside each side
  module, the symbols a program must export for it: `lib/libfoo.so` ->
  `lib/libfoo-imports.txt`, one symbol per line in byte order, listed in
  `[outputs].files` (the manifest loader refuses a `[[side_modules]]` entry
  without it). The recipe derives it from the installed module with
  `cargo xtask side-module-imports <module> -o <list>`; it is never committed.
  The fork-instrumentation imports (`__wpk_*`, `fork`), which the loader's
  activation provides, the loader's own globals, tables and memory, the
  module's own exports, and its weak imports, which it can do without, are
  left out. Fresh outputs, cache admission and receipt
  validation refuse a list that differs from the module.
- **The flags.** The resolver hands every package whose dependency closure
  lists a library in `runtime_libraries` the union of those lists in
  `WASM_POSIX_DEP_RUNTIME_LIBRARY_IMPORTS` (a readonly file in the private work
  directory, beside `WASM_POSIX_DEP_RUNTIME_SIDE_MODULES`). The package that
  loads the library puts the flags where its consumers link from: sdl2 appends
  them to `sdl2.pc`'s `Libs`, so FFmpeg, Freeciv and the SDL_mixer, SDL_image
  and SDL_ttf consumers get them through pkg-config. A recipe that links the
  library without its pkg-config file (LÖVE, the SDL2 playground, ScummVM's
  `sdl2-config` shim) turns the resolver's list into the same flags.
- **The check.** After a program package builds, the resolver fails it when one
  of its programs imports the SDK's dynamic loader (`env.__wasm_dlopen`) and
  does not export every symbol of every list in its closure, naming the program
  and the missing symbols. A program that cannot `dlopen` (ffmpeg and ffprobe
  beside ffplay) is not checked. ScummVM checks its own engine plugins the same
  way in its recipe (`build-scummvm.sh`, "Exporting plugin imports").

The resolver stamps each side module's ABI contract first (idempotently), so
the installed bytes are the ones the variant names, then runs
`wasm32posix-shared-memory --side-module` and validates a single
`program.wasm` whose layout records that digest. A derived output name or
path never shadows a declared one. A program without a grouped output derives
none. To opt out, declare why:

```toml
[shared_memory]
side_module_variants = false
reason = "…"
```

The opt-out covers every side module of the package. `cargo xtask build-deps
show <pkg>` prints its reason, and the package README must state the same
reason: an opt-out is a recorded boundary for review, never a way around a
translator failure, which is a platform defect to fix. Standalone local
installation (`install-local-binary.sh`) never rewrites an installed
generation member, so it refuses a side module that does not already carry
the current ABI contract; stamp it before installing it.

The translator, its helpers and this derivation enter the cache key of the
packages that derive variants, with the derived list itself.

Optional [package session procedures](package-sessions.md) use this same
runtime-file contract. Packages declare offer setup forms, participant join
forms, and launch arguments; images install their manifests for runtime
discovery even when the executables remain lazy. They are package capabilities
and do not require adding demo profiles.

Build scripts install declared artifacts through
`scripts/install-local-binary.sh`. When
`WASM_POSIX_INSTALL_LOCAL_MIRROR=0` and `WASM_POSIX_DEP_OUT_DIR` are set,
both executable outputs and runtime files are copied only into that
caller-owned output root. The root is a single-writer scratch contract for the
duration of each install: the current user must own it and every destination
directory created or traversed within it, and group/other users may not write
those directories. The packaging-only shell helper enforces those observable
properties, publishes through a private create-once transaction, and compares
filesystem identity plus exact bytes before cleanup. It does not claim general
shared-directory race freedom; that would require dirfd/openat-style operations
rather than shell pathname commands. This mode does not require Rust, Cargo, or
`xtask`; the resolver validates the completed output root against `package.toml`
after the build script returns.

Repo-side VFS/test builders query the authoritative path and mode with
`xtask build-deps runtime-file-metadata <package> <artifact>`; they must not
scan library caches or invent environment-only guest paths. Published VFS
images contain the installed bytes already, so this query is a build-tool
contract rather than a runtime host API. The structured metadata also lists
the package's complete mirror closure (every `[[outputs]]` artifact plus every
`[[runtime_files]]` file). Repo-side consumers resolve that set from one
complete provenance root: a partial local override may fall back wholesale to
a complete fetched package, but local, fetched, and installed-package tiers
are never combined. If artifacts exist but no tier has the complete accepted
closure, resolution fails loudly.

The repo-side bridge incrementally builds the current release `xtask` once and
then executes that prepared binary for metadata queries. CI and other direct
callers may provide `WASM_POSIX_XTASK_BIN`; as with program-index checking,
that override attests that the regular file was prepared from the current
source. The bridge does not rebuild or silently substitute an explicitly
provided tool.

The host resolver applies the same rule automatically when any member of a
program package with more than one total `[[outputs]]` plus
`[[runtime_files]]` entry is requested. This includes a package with one
executable and one runtime archive: both paths move under the package directory
and form one closure. Rust's complete TOML parser generates
`packages/registry/program-packages.json`, a closed, versioned projection of
package identity, target arches, exact source artifacts, resolver mirror paths,
fork policy, and runtime-file metadata. Consumers read that JSON or ask
`xtask`; none reparses `package.toml`.

Schema `kandelo-program-packages-v2` records every library, program, and source
package's manifest SHA-256 and cache key in both wasm32 and wasm64 consumer
contexts. A source package has the same cache key in both contexts because its
identity is architecture-independent. Each projected program also records its
complete transitive selected dependency identity for every supported
architecture. The resolver and browser scanner therefore validate the same first-hit registry context before accepting a
program mirror. Dependency order has no selection meaning and names must be
unique. The Rust generator emits a deterministic order so the generated JSON
is reproducible and CI can detect stale projections. Runtime consumers compare
the closure as a unique package-identity set, so reordering the same entries
does not change the accepted program identity.

An index describes the complete ordered registry context beginning at its
owning root, not only packages physically stored in that root. Its `identities`
map covers every first-hit package, and its `packages` map covers every
first-hit guest program across that root and all lower roots. The generator
reads each selected program's physical manifest for member policy, then
recomputes its cache key and dependency closure in the complete context. A
dependency-only external override can therefore rekey affected main-registry
programs without copying their manifests into the external root. The
highest-priority existing root's index is authoritative to consumers; lower
indexes are self-contained suffix-context fallbacks when higher roots are
absent, not fragments that consumers merge.

The program map covers guest programs published under
`binaries/programs/<arch>/`. A higher first-hit non-program package naturally
removes a same-named lower program from that map, while the lower physical
index retains a fail-closed claim against stale flat mirror fallback. The map
deliberately excludes Kandelo's first-party `kernel` boot artifact: its
single output publishes at `binaries/kernel.wasm`, and retains its existing
root-artifact ABI and export validation instead of pretending to be a guest
program package. Its package identity remains in the all-package identity map
so dependency-context validation stays complete.

The source checkout's main-registry projection is generated and ignored by
Git. Regenerate it after recipe changes rather than committing or editing
it by hand. Generate or verify an index with:

```bash
KANDELO_ROOT="$(pwd -P)"
cargo xtask build-deps program-index --source-repo-root "$KANDELO_ROOT" \
  <registry-root> \
  <registry-root>/program-packages.json
cargo xtask build-deps program-index-check \
  --source-repo-root "$KANDELO_ROOT" \
  <registry-root> \
  <registry-root>/program-packages.json
cargo xtask build-deps program-index-context-check \
  --source-repo-root "$KANDELO_ROOT"
```

`--source-repo-root` names the canonical Kandelo checkout that owns every
repo-relative recipe input, global toolchain input, and fork-instrument Cargo
identity. This matters when several worktrees share a Cargo target directory:
the reused executable may have been compiled in another checkout. A copied or
reused xtask therefore must receive this flag. The no-flag form remains safe
only when the current checkout is the same canonical checkout in which xtask
was compiled; otherwise it fails before reading package identity.

The root passed to `program-index` or `program-index-check` must be the
highest-priority existing root in `WASM_POSIX_DEPS_REGISTRY`. Generate a lower
root's committed fallback with the registry suffix beginning at that root.
`build-deps check` verifies every present index against its own suffix context.
Several processes regenerate the index: vitest global setup,
`build-programs.sh`, and `local-build`.
Each computes the projection first, then publishes it under one lock file,
`<registry-root>/.program-packages.json.kandelo-index.lock`. The writer takes
that lock before it looks at the existing index, so another writer's
publication cannot slip in between the look and the replace. When the index
already holds the exact bytes, the writer leaves the file in place instead of
renaming a new copy over it. Concurrent runs over one unchanged registry
therefore all succeed. A writer that has to wait prints
`waiting for program-index lock (<path>)` once. The lock is an OS file lock,
so it is released when its holder exits, even after a crash.

`program-index-context-check` is the stricter consumer boundary: it skips
nonexistent optional roots, requires an index for every existing configured
root, and validates each in its exact suffix context.

### Finding a built artifact

`crates/artifact-resolver` holds the only rules for which file serves a name
such as `kernel.wasm` or `programs/bash/bash.wasm`. It tries
`local-binaries/source-only-v1`, `local-binaries`, `binaries` and `host/wasm`
in that order. Rust tools call it as a library. Everything else uses one of:

- `scripts/resolve-binary.sh PATH...` prints one path per line.
- `host/src/binary-resolver.ts` has the synchronous functions that the Node
  host, tests and Vite use. It holds no rules; it sends the names to
  `xtask resolve-artifacts --batch`.
- `xtask check-artifact-closures` reports every built package that would not
  resolve.

All of them run the xtask that `scripts/prepare-xtask.sh` builds from the
checkout, or the one named by `WASM_POSIX_XTASK_BIN`. A caller that sets the
variable vouches that the program was built from the current source.

A lookup reads the package manifests, not the generated index, so it always
follows the current registry. It hashes a package's build inputs only when it
must check that a linked build is the current one. A lookup that finds the
package in the source-only tree takes about 0.06 s, and one that checks a link
about 0.2 s.

Each lookup call runs one short xtask process and nothing stays resident.
Starting xtask is 6-8 ms of that. A resident process would therefore save
little, and it would have to be started, stopped, kept current with changing
files, and reached over a channel that synchronous callers can block on. The
choice can be revisited when lookups are cheap enough for the start to show,
or when a caller has many lookups it cannot send together. Callers see only
the functions above, so none of them would change. Until then, ask for several
names in one call: they share one reading of the registry and one view of the
trees.

An installed host package has no xtask and no index. It holds a fixed set of
files, so it finds each one by its name under `wasm/`.
`scripts/prepare-host-package.sh` decides what goes in; if the package ever
carries program packages, their completeness is to be checked there.

A registry directory without a regular `package.toml` is an ordinary
non-package path, matching Rust's lookup. A regular manifest is a first-hit
claim on that package name. If that selected package declares no program
artifacts, package-owned lookup fails. Undeclared
nested members and the former flat spelling of a package-owned output are
errors too; they never fall through to scalar lookup. This also rejects stale
nested paths after a package changes from multi-member to scalar. All public
resolver entries reject
absolute, backslash, drive-prefixed, empty-component, `.`/`..`, and NUL path
spellings. `tryResolveBinary` returns `null` only for genuine absence and
rethrows corruption, policy rejection, and malformed package state.
Consumers that need several files use `resolveBinaries` or
`tryResolveBinaries`: one call reads the registry once, then answers each
request. Names that belong to the same package share one complete, pinned
generation, even when the caller asks for only some of its files or repeats
one. `tryResolveBinarySet` also requires that all of the named files exist, or
none.

Tier membership alone is not a package identity. Every selected symlink under
the mutable `local-binaries/` or `binaries/` mirrors must resolve through its
declared source-artifact suffix into one approved generation root. A fetched
generation root must be a canonically named direct child of the program-cache
namespace (or, for a library's side modules, of the library-cache namespace); a local generation root must be a direct child of that package's
hidden local-generation namespace. A preexisting directory whose links point
at different or arbitrary roots is rejected even when every mirror path
exists. Regular files are accepted as a package only in the source-only tree,
whose receipt names each one.
Relocatable prepared workspaces preserve fetched package identity by copying
each referenced canonical generation under `.ci-test-binary-cache/programs/`
and rewriting the `binaries/` mirrors as contained relative symlinks. Consumers
must select that transported cache explicitly with
`WASM_POSIX_BINARY_CACHE_ROOT`; the resolver does not implicitly trust a hidden
directory merely because it is inside a source checkout. Formula-test
publication and conformance-workspace packing share one staging helper so
neither path can regress to identityless regular-file mirrors.

Changing a package from a multi-member directory layout to a scalar flat path
does not delete the former package directory. The generated projection makes
that stale nested spelling inert immediately, while retaining the directory
avoids guessing whether another publisher or a user owns it. This safe
transition can leave stale mirror directories for explicit operational
cleanup; automatic ownership-marked retirement is deferred. An extensionless
scalar output whose exact flat name is that retained directory will fail
closed until the directory is deliberately retired.

Normal direct builds collect package closures under
`local-binaries/.kandelo-local-generations/<arch>/<package>/<cache-key>/<session>/`,
using the exact declared source suffix for each member. One sourced install
helper shares a session across its calls. The collector accepts only
create-once regular files, validates the complete tree, creates a one-shot
publication claim, and only then swaps the live package directory or scalar
link. A claimed generation is never recreated after its root disappears.
One-member packages retain their flat mirror name as a symlink to the
immutable generation member. The kernel package follows the same identity
contract even though its compatibility mirror lives at
`local-binaries/kernel.wasm` instead of below `programs/<arch>/`. A later
release materialization preserves either a complete package-directory closure
or a scalar mirror only when every link selects one claimed generation with
the exact current contextual cache key. Identityless regular or
non-generation kernel mirrors, mixed sessions, symlinked ownership ancestors,
and stale manifest or dependency identities fail closed instead of silently
replacing the exact local candidate with released bytes; rebuild the local
package to establish a current generation.

Scalar replacement and package-directory replacement reserve a unique private
transaction parent (mode 0700 on Unix), validate filesystem identity and exact
bytes or link maps before and after quarantine, and delete only unchanged
private entries. Scalar rollback uses an atomic no-replace rename, so a writer
that appears after a failed publication or quarantine check remains the winner;
changed or unvalidated quarantined state is preserved privately rather than
overwriting that winner. Concurrent publishers must replace resolver paths through
this pathname transaction; mutating an already quarantined regular file
through a previously held file descriptor is outside the supported writer
protocol and causes digest validation to fail whenever it is observed before
unlink.

For symlink-backed closures the host returns canonical generation-member paths,
not live mirror paths, so a later mirror-directory swap cannot retarget an
already resolved string. Local claimed generations are append-only unless a
user manually removes both resolver-owned state and backing bytes. Cache
repair is a narrower boundary: force-source rebuild and stale-entry
recovery may remove and recreate the same cache-key directory, and the resolver
does not support that operation concurrently with same-package consumers. A
path retained across such repair can temporarily disappear or name replacement
bytes.

Build scripts register executable outputs with `install_local_binary` and
declared data with `install_local_runtime_file`. Normal local builds mirror
both into `local-binaries/`. A normal executable install performs one
structured Rust lookup for the destination, exact declared artifact, and fork
policy before instrumentation or filesystem mutation. It never guesses a path
for an unregistered or malformed package. Package publication does not create
a second `sh` resolver output; guest images own their explicit `/bin/sh`
symlink. That symlink always targets bash: every Kandelo image installs
`/bin/bash` and links `/bin/sh` to it, and bash
honors POSIX mode when invoked as `sh`. The base rootfs declares the binding
as a symlink in `images/rootfs/packages.kandelo-manifest`, and images composed on it
(the source-rootfs shell image) inherit it and assert that `/bin/bash`
and `/bin/sh` both resolve to the image's
bash; images built from scratch (the MariaDB, MariaDB-test and SQLite-test
builders, and the lazy shell image in `shell-vfs-build.ts`) bind it with
`installBashAsPosixShell` in `images/vfs/scripts/vfs-image-helpers.ts`. An image may also ship dash (or any other shell) as an
ordinary command at its own name, but no other shell claims `/bin/sh` —
`system()`, `popen()` and `#!/bin/sh` scripts must behave the same in
every image.

Executable registration also fails closed on unresolved imports in Kandelo's
reserved `env.__wasm_posix_*` namespace. The SDK deliberately permits undefined
symbols for real host APIs, but a new reserved import is accepted only after
the host implements it and the shared artifact guard explicitly allows it.
This prevents an ABI-current glue object linked against a stale musl sysroot
from turning a private libc helper into a runtime trap and then caching or
publishing that broken executable.

When an executable needs fork instrumentation, `install_local_binary`
replaces the source file in place with the instrumented module and keeps the
source file's mode, so the published mode never depends on whether the
instrumenter ran. Installation never prompts. Recipes often copy binaries out
of a read-only `make install` stage, and workspace setup runs with stdin on a
terminal, where a plain `mv` would stop and ask before replacing a read-only
file.

A sealed publisher instead sets
`WASM_POSIX_INSTALL_LOCAL_MIRROR=0`, provides
`WASM_POSIX_DEP_OUT_DIR`, and supplies the reviewed fork-instrumentation policy
for executable outputs. In that mode the helpers copy the exact declared
artifacts only into caller-owned resolver scratch; they do not write into the
checkout or probe `rustc`, Cargo, or `xtask` merely to discover a local mirror
path. The resolver still validates every output against `package.toml` before
it can enter an archive.

Top-level keys are closed-schema: misspellings such as `[[runtime_file]]`
(singular) are rejected instead of silently dropping a runtime dependency.
Package names, versions, dependency names, and exact dependency-version tokens
must each be safe single filesystem components; `/`, `\`, NUL, `.` and `..`
spellings are rejected before cache, archive, or registry path construction.

`package.toml` **must NOT** carry `revision`, `[build].repo_url`, or
`[build].commit`. Those are project-view fields that live in
`build.toml`; `validate_source` rejects them in `package.toml` with a
clear error message pointing at the new home.

### `build.toml`

Required (unless the package is `kind = "source"` with no `[build]`
block — those packages have no build output):

```toml
script_path = "packages/registry/zlib/build-zlib.sh"   # mirrors package.toml
inputs = ["packages/registry/zlib/build-zlib.sh"]
repo_url    = "https://github.com/Automattic/kandelo.git"
commit      = "<commit at last successful build>"
revision    = 1

[[git_inputs]]
name       = "vendor_recipes"
repository = "https://github.com/Kandelo-dev/vendor-recipes.git"
commit     = "<exact 40-character lowercase commit>"
```

- `script_path` typically equals `package.toml`'s `[build].script_path`;
  a project that monkey-patches a recipe sets its own override. The engine
  folds the script it will execute into every library and program cache key
  itself, located by the same lookup that chooses what to run, so editing the
  script always moves the key whether or not `inputs` lists it.
- `inputs` declares the complete repository-local source closure that can
  affect the built artifact. For JavaScript and TypeScript image builders,
  include every transitive runtime import from the declared source roots; the
  package-system import-closure test enforces that relationship for derived
  images. Type-only modules elided by `tsx` are not inferred, but an authored
  schema that belongs in artifact provenance may be declared explicitly.
  Canonical `packages/registry/<package>/...` inputs select the first registry
  root containing that package's `package.toml`, then require every declared
  file below that one selected package directory. A partial external shadow
  fails instead of filling missing files from a lower package generation, and
  a stray higher directory without `package.toml` cannot shadow main. The
  first-party non-package helper trees below `packages/registry` remain
  main-checkout inputs. Existing registry-relative input spellings apply the
  same package-level rule for third-party sources.
  A `repository` or `dev-shell` provider makes this list mandatory and
  nonempty for source-only builds. Before a source-only cache key is computed,
  every authored label must already be its canonical portable
  repository-relative spelling. On Unix, one descriptor-relative traversal
  rejects missing or unreadable paths, symlink roots, ancestors, or
  descendants, filesystem escapes, and special nodes while hashing the exact
  opened regular files and directories. It revalidates the full descriptor
  chain before returning the digest, so validation cannot be followed by a
  pathname reopen of a substituted object. Native non-Unix hosts fail closed
  before cache lookup as described above. These stricter checks are limited to
  source-only Repository/DevShell inputs, so Archive, Default, and published
  cache-key bytes retain their historical behavior and identity.
- `repo_url` + `commit` record the project's recipe provenance.
- `revision` is the counter the resolver hashes into the cache-key.
  Bump when output bytes legitimately change (build flag tweaks,
  fork-instrument output, etc.). Don't bump for doc-only changes — it
  triggers a needless source rebuild of that package and its dependents.
  A new upstream version may restart the counter.
- `[[git_inputs]]` declares an external repository whose exact commit is part
  of the build recipe. Names start with a lowercase letter and contain only
  lowercase letters, digits, and underscores; repository URLs are anonymous
  HTTPS URLs; commits are full 40-character lowercase object IDs. The ordered
  declarations are hashed into the package cache key before network access.

For each declared Git input, the source-build resolver performs an anonymous
exact-commit fetch with inherited Git credentials, configuration, and hooks
disabled. It rejects submodule gitlinks and symlinks that escape the checkout,
verifies a clean detached HEAD, seals the whole checkout read-only for the
build, and verifies it again afterward. A narrowly scoped input that needs
Git-tracked but intentionally uninitialized submodule directories may declare
the exact commit tree as `tree` and set `allow_uninitialized_gitlinks = true`.
The permission defaults to false; both fields enter the package cache
identity. Every permitted gitlink must materialize as an empty real directory
without symlinked path components, while all ordinary tracked files remain
required. A declaration named
`vendor_recipes` is exposed as:

- `WASM_POSIX_BUILD_GIT_VENDOR_RECIPES_DIR`
- `WASM_POSIX_BUILD_GIT_VENDOR_RECIPES_COMMIT`

The ordered declarations are part of the package cache key, so a changed
Git input invalidates the cached build and triggers a source rebuild.

### Erlang/OTP target runtime contract

The `erlang` package cross-builds OTP; the Erlang executable in the developer
shell is a native OTP 28 bootstrap tool and is never a target artifact. The
recipe produces two coupled artifacts: the fork-instrumented `erlang.wasm`
executable output and `erlang-otp.tar.zst`, a declared runtime file containing
a relocatable core OTP tree. The archive
contains the kernel, stdlib, erts, and compiler applications, release boot
files, the installed `$ROOTDIR/bin/start.boot` contract, and target ERTS
helpers such as `erlexec` and `erl_child_setup`. Every Wasm helper carries the
package's declared Kandelo ABI and passes the ordinary artifact guards.

OTP's forker is part of the supported runtime path. Do not restore the retired
wasm32 patch that disabled it, and do not make allocator or database bounds
failures return synthetic success. BEAM starts the real forker, forks, and
execs `erl_child_setup`; Node validation must observe that descendant. The
remaining source changes are bounded compiler/portability workarounds (selected
translation units at `-O1`, explicit shadow-stack aggregate initialization,
and Wasm `call_indirect`-compatible driver signatures), not substitutes for
Kandelo POSIX behavior.

The trimmed core tree is an OTP embedded release. Launch it with
`-mode embedded`; its packaged modules are loaded from the release boot tree
instead of interactive code-server autoloading. This is not a claim that a
complete interactive OTP installation or every optional OTP application is
supported. The package recipe must test the exact runtime through `erlexec` in
both the generic Node and Chromium runners, and the Node proof must require the
fork descendant rather than accepting output as a proxy for process exit.

### `arches`

`arches = ["wasm32", "wasm64"]` declares which target architectures
the manifest opts into. Read by the local-build DAG, which resolves one
`(package, arch)` entry per declared arch. Defaults to `["wasm32"]` when
omitted.

The default reflects the project's wasm64 build policy: the kernel
is wasm64, but most ported user-space programs (dash, vim, perl,
etc.) ship wasm32 only. The packages that currently opt into
wasm64 include MariaDB, MariaDB-VFS, libcxx, zlib, OpenSSL, SQLite, and
libdrm.
PHP, libiconv, and libxml2 remain wasm32-only because their current recipes
invoke the wasm32 SDK explicitly. Adding a manifest to the wasm64 set is one
line, but the corresponding recipe and runtime/link validation must support
that architecture truthfully. The recipe side is listing both architectures
to `kandelo_package_prepare_build_roots` and taking tool names, the Meson
cross file, and the sysroot from the variables it sets (see "Recipes build
only in their work root" below):

```toml
arches = ["wasm32", "wasm64"]
```

The resolver cache and the binary resolver are arch-aware
independent of this field — `arches` only governs which arches the
local-build DAG resolves for a package. A locally-built wasm64 artifact
still populates `local-binaries/programs/wasm64/...` regardless of what
the manifest declares.

**Keep top-level arrays (`depends_on`, etc.) above the first `[section]`.**
TOML binds a bare key inside whatever section most recently opened; a
key placed after `[license]` ends up as `license.depends_on`, which
silently parses to an empty top-level list. The resolver documents
this inline but the parser cannot detect the mistake.

## Versions are exact

`depends_on = ["ncurses@6.5"]` — no semver ranges, no resolver.
If two consumers of the graph ever need different versions of the
same lib, we revisit. Noted as future work; not a near-term priority.

## Cache-key hashing

The cache-key sha for a library or program is computed over
`(name, version, revision, source.url, source.sha256, target_arch,
abi_version, declared outputs, declared build input digests, immutable
external Git identities, global
toolchain/sysroot input digests, sorted transitive dep cache-key
shas)`, where `revision` is read from `build.toml` (overlaid onto the
parsed `DepsManifest` at load time) and defaults to 1 when
`build.toml` omits it or is absent.

Recursive directory hashing skips children named exactly `.git`, whether
they are worktree/submodule pointer files or standalone Git directories.
Git administrative paths and history therefore do not split identical source
trees across checkouts. All other entries, including `.gitignore`, remain
inputs: local source edits, additions, and deletions still invalidate the key.
This applies to both Default and SourceOnly hashing, including nested
submodules. Trees without `.git` children retain their existing digests.

Source-only cache keys add the stable semantic marker
`kandelo-source-provider-v1\0` followed by `archive\0`, `repository\0`, or
`dev-shell\0`. They never hash whether the provider spelling was explicit.
For Archive providers, a nonempty `extract_exclude_members` list is
length-delimited into the same SourceOnly identity; the legacy Default key is
unchanged.
Repository identities therefore follow declared bytes across Git checkouts and
ignore project refs and informational commits. The `libcxx` dev-shell identity
binds the locked `flake.nix` and `flake.lock` bytes through declared build
inputs. It also length-binds the exact LLVM 23.1.3 version, canonical compiler
prefix, complete bounded `clang --version` output, and canonical
libcxx/libcxxabi/libunwind Nix source roots. Missing, mismatched, symlinked,
non-store, non-UTF-8, oversized, or failing compiler/source inputs fail before
cache lookup. The declared Repository/DevShell byte traversal is currently a
Unix-only capability: native non-Unix hosts return the documented
unsupported-platform error rather than using a weaker pathname-based digest.

Directory build inputs hash their actual working-tree payload, including
untracked and ignored source files and hidden files such as `.gitignore`,
`.gitmodules`, and `.gitdir`. One payload encoder and child-selection rule
serve both the generic and strict Repository/DevShell filesystem access
policies. They omit only child entries named exactly `.git`: Git
administration, either an ordinary repository directory or a linked
worktree/submodule pointer file. Their checkout-specific paths, refs and maintenance
state must not re-key identical source in another worktree. The traversal
does not replace source bytes with a gitlink or HEAD: dirty or newly pinned
source bytes still change identity. An explicit build input naming `.git`
or a file inside it continues to hash that metadata; recipes that actually
consume Git metadata must declare it explicitly. Other hidden paths are not
excluded, and symlink policy is unchanged: the generic walker hashes source
symlink target spellings without following them, while the strict walker
rejects source symlinks. The two filesystem walkers remain distinct so the
strict policy keeps descriptor-relative opens, no-follow validation, and
file/directory/ancestor reopen checks; it does not delegate source reads to
the pathname-based generic policy. Both encode admitted regular payload
with the same tags, relative paths, lengths and bytes. Existing
declared-input hashing is byte-based and does not include executable bits;
this differs from the immutable external Git export digest, which includes
them. Strict source traversal still requires readable regular files and real
directories and retains descriptor-relative mutation checks.

Program packages that use fork instrumentation also hash the
fork-instrument host tool inputs (`crates/fork-instrument`, the
target-unfiltered non-dev Cargo dependency closure selected from the
workspace lockfile, and the wrapper/build scripts). The instrumenter depends
only on `crates/program-abi` for program-visible constants and types;
`crates/shared` re-exports those declarations for existing Rust consumers.
Kernel-host-only edits to shared therefore do not re-key instrumented
programs. The dependency closure is the union across build-host target predicates: package cache paths do not have
a build-host dimension, so filtering through the current macOS or Linux host
would give identical source trees different identities. Programs that declare
`fork_instrumentation = "disabled"` do not hash that tooling.

The global toolchain/sysroot fingerprint covers the reproducible build
environment and sysroot recipe: the Nix flake, Rust toolchain file,
`scripts/dev-shell.sh`, musl build inputs, libc overlay/glue, the musl
submodule gitlink, and SDK compiler-driver inputs. It is deliberately
separate from the guest ABI number: a guest ABI bump invalidates
ABI-bound archives through `abi_version`, while a toolchain or sysroot
change invalidates them through this fingerprint. The sysroot's GL driver
(`libEGL.a`, `libGLESv2.a`) is not in it: packages that link the driver
declare its inputs themselves (see "Sysroot platform libraries" in the
[SDK guide](sdk-guide.md#sysroot-platform-libraries)).

A `cargo:<crate>` build input, in `build.toml` or in the global
fingerprint, expands to the crate's workspace dependency closure as
`cargo metadata` reports it, with the workspace manifest, lock file,
`.cargo/config.toml` and toolchain pin. Dev-dependencies are not
followed: they build only the crate's own tests, so a crate used only by
another crate's tests does not re-key what that crate builds.

Recipes with `build.toolchain = "none"` use a versioned cache-key marker
and retain the common packaging fingerprint: pinned host environment,
source-staging, installation, validation, and package-build action inputs.
They exclude automatic musl, libc glue/overlay, SDK, and compiler-driver
inputs. Declared inputs, source identity, architecture, ABI, instrumentation
when enabled, and every dependency key still participate. An explicitly
declared SDK input therefore still changes the key. Existing default-SDK
recipes keep their historical cache-key encoding.

That means:

- Same inputs → same sha → same cache path → shared artifact.
- Any change in the tree (including a distant transitive dep) invalidates
  every downstream consumer. No silent staleness.
- `revision` is the knob for "same upstream, different flags": bump
  it in `build.toml` when the build script or cross-compile config
  changes in a way that affects the output.

Inspect:

```bash
cargo xtask build-deps sha     zlib   # → e33c5e9a4383afdd…
cargo xtask build-deps path    zlib   # → ~/.cache/kandelo/libs/zlib-1.3.1-rev1-wasm32-abi46-e33c5e9a4383afdd…
cargo xtask build-deps parse   zlib   # → normalized dump of package.toml
cargo xtask build-deps resolve zlib   # → build-if-needed, then print the path
```

`sha` and `path` use the active resolution policy. With
`WASM_POSIX_RESOLUTION_POLICY=source-only-v1`, they report the source-only
key and compiled-cache location used by `resolve`, rather than the default
binary cache. Both are read-only: `path` can name an artifact that has not
been built yet and does not create cache directories.

## Resolution order

`resolve <name>` walks the dep graph depth-first. For each library
in turn, it checks:

1. **`<repo>/local-libs/<name>/build/`** — hand-patched, in-progress.
   Returned as-is; the build script never runs. Per-worktree,
   gitignored. Mirrors `local-binaries/`.
2. **`<cache_root>/libs/<name>-<ver>-rev<N>-<arch>-abi<ABI>-<cache-key-sha>/`** —
   canonical cache. The suffix is the complete 64-character SHA-256 so two
   identities that share an archive filename's eight-character label cannot
   alias locally. The key already commits to the kernel ABI; the `abi<ABI>`
   segment names it so cache tools (and people) can tell which ABI an entry
   serves without opening it. Packages with immutable Git inputs also require a matching
   adjacent provenance marker; users invalidate an entry by deleting it or
   bumping `revision`. Old short-key cache entries, and entries named before
   the `abi<ABI>` segment existed, are left unused and rebuilt under the
   current path rather than migrated or trusted in place.

   The marker is a resolver-owned sibling named
   `.<canonical-cache-basename>.kandelo-provenance.toml`. It binds the schema,
   package identity and kind, target architecture (or `source-independent`),
   ABI when applicable, complete cache key, and ordered `git_inputs`. It is
   never copied into the package tree. The build writes the marker before
   atomically installing the artifact, so a crash may leave a harmless
   marker-only orphan; the next build reuses it only if every field
   still matches and otherwise fails closed.

3. **Build from source** — run the declared `build.script_path`,
   validate declared outputs, atomically install into the
   canonical cache.

There is no remote-fetch tier: a cache miss always falls through to a
local source build.

`cache_root` is `WASM_POSIX_BINARY_CACHE_ROOT` when set, otherwise
`$XDG_CACHE_HOME/kandelo` or `$HOME/.cache/kandelo`. Rust and Vite share this
override. Absolute values are used directly; relative values are anchored at
the Kandelo repository root so different process working directories cannot
silently select different caches. The resolver also exports the exact selected root to every
source-build child as `WASM_POSIX_BINARY_CACHE_ROOT`. This value comes from
that invocation's `ResolveOpts`, not from ambient child state, so nested
resolver calls share the direct dependencies' cache identity.

The SDK's `pkg-config` wrapper filters inherited host-library search paths so a
native Nix library cannot satisfy a Wasm configure probe. Today that filter
recognizes package-cache paths by the `kandelo/` namespace used by the default
cache roots. An explicit cache root used for source builds must preserve that
namespace when its declared dependencies provide `.pc` metadata. A source
build that uses a private cache root (for example under `$RUNNER_TEMP/kandelo/`
in CI) therefore keeps the `kandelo/` namespace; the resolver still constructs
`WASM_POSIX_DEP_PKG_CONFIG_PATH` only from the selected dependency graph.

This pathname test is a target-versus-host contamination guard, not package
authentication. A future SDK change should instead canonicalize each candidate
path against the resolver-selected `WASM_POSIX_BINARY_CACHE_ROOT` and declared
`WASM_POSIX_DEP_<UPPER>_DIR` roots. Because `sdk/src` is a global package
toolchain input, that migration must be coordinated with a full package cache
identity rotation rather than folded into an isolated publication repair.

This is an identity and pathname contract, not an operating-system lease.
Normal same-user cache generations are immutable; force-source rebuild or
stale-cache repair must not remove or replace a generation while a build or
consumer is using it. See [Atomic cache install](#atomic-cache-install) for
the supported creation race and this maintenance boundary.

In Vite, content-addressed import URLs keep their verified snapshots for the
server lifetime. Runtime lazy asset requests can reuse those snapshots and
otherwise hold verified bytes only until the HTTP response finishes or
closes. The in-flight response budget is independent of the import snapshot
budget.

## Build-script contract

The build script runs with these environment variables set. A script
that doesn't respect them cannot be cached safely.

| Variable                             | Meaning                                                                                                                                                                                                                                                                                                                                          |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `WASM_POSIX_DEP_OUT_DIR`             | Caller-owned, single-writer temp dir the script must install into. The current user owns it and each destination directory traversed within it; none is group/other-writable. Layout matches `outputs.libs` / `outputs.headers` / `outputs.pkgconfig` / `outputs.files` relative paths.                                                          |
| `WASM_POSIX_DEP_NAME`                | `name` from package.toml.                                                                                                                                                                                                                                                                                                                        |
| `WASM_POSIX_DEP_VERSION`             | `version` from package.toml.                                                                                                                                                                                                                                                                                                                     |
| `WASM_POSIX_DEP_REVISION`            | Effective package revision after `build.toml` is overlaid.                                                                                                                                                                                                                                                                                       |
| `WASM_POSIX_DEP_SOURCE_ARCHIVE`      | SourceOnlyV1 Archive providers only: canonical regular-file path to the resolver's immutable, digest-verified archive payload. It is absent for Repository and DevShell providers and from Default resolver builds.                                                                                                                                 |
| `WASM_POSIX_DEP_SOURCE_DIR`          | SourceOnlyV1 Archive providers only: fresh sealed extraction below a resolver-owned source-input root disjoint from this invocation's work and output roots. It is distinct from the immutable archive and is removed on every return path. Recipes must copy it below `WASM_POSIX_DEP_WORK_DIR` before modifying it.                              |
| `WASM_POSIX_DEP_SOURCE_URL`          | Archive acquisition metadata (`source.url` from package.toml). SourceOnlyV1 and Default Archive builds receive it; Repository and DevShell builds do not. It is not permission for a SourceOnlyV1 recipe to fetch.                                                                                                                                   |
| `WASM_POSIX_DEP_SOURCE_SHA256`       | Lowercase expected SHA-256 acquisition metadata for an Archive provider. SourceOnlyV1 receives it after resolver verification; Default recipes that download remain responsible for verification. Repository and DevShell builds do not receive it.                                                                                                |
| `WASM_POSIX_DEP_TARGET_ARCH`         | Requested package architecture (`wasm32` or `wasm64`). A package that supports only one must reject the other before invoking its toolchain.                                                                                                                                                                                                     |
| `WASM_POSIX_BINARY_CACHE_ROOT`       | Canonical absolute cache root selected by the current resolver invocation. It overrides inherited ambient state and keeps nested resolvers aligned with direct dependency paths.                                                                                                             |
| `WASM_POSIX_SOURCE_ONLY_CACHE_ROOT`  | SourceOnlyV1 only: canonical cache base that owns the exact `source-only-v1/compiled` binary-cache child and immutable verified archive payloads. It is absent under Default resolution.                                                                                                                                                           |
| `WASM_POSIX_SOURCE_ONLY_BINARY_ROOT` | SourceOnlyV1 non-Rust consumers only: normalized canonical absolute directory containing regular-file materializations and `.kandelo/source-only-program-projection-v1.json`. The TypeScript/shell resolver accepts this one aggregate-owned tier and never searches Default mirrors, the ordinary compiled cache, or an installed package. Each authority member is limited to 512 MiB; Vite also limits its complete pinned snapshot batch to 512 MiB. |
| `WASM_POSIX_DEP_WORK_DIR`            | Caller-owned, single-writer scratch root disjoint from `OUT_DIR`. The resolver creates a fresh private directory for every source build and removes it on success or failure. Every source tree, build tree, download, and scratch file the recipe writes belongs here; see "Recipes build only in their work root" below. Direct ad-hoc script invocation may retain a package-local default. |
| `WASM_POSIX_DEP_<UPPER>_DIR`         | For each _direct_ dep, the resolved path to that dep's build output. `<UPPER>` is the dep name upper-cased, with `-` → `_` (e.g. `zlib-ng` → `ZLIB_NG`). Transitive deps are not surfaced — scripts that need them should declare them in `depends_on`.                                                                                          |
| `WASM_POSIX_DEP_<KEY>_SRC_DIR`       | SourceOnlyV1 direct source dependencies only: a fresh sealed per-consumer extraction below the same resolver-owned source-input root, disjoint from recipe work and output. `<KEY>` is exactly `K_` followed by the uppercase hexadecimal encoding of the package name's UTF-8 bytes (`foo-bar` → `K_666F6F2D626172`). Default source-kind dependencies retain the legacy uppercased-name spelling. |
| `WASM_POSIX_BUILD_GIT_<NAME>_DIR`    | Read-only detached checkout for a `build.toml` `[[git_inputs]]` declaration. `<NAME>` is the injective uppercase form of the validated lowercase name.                                                                                                                                                                                           |
| `WASM_POSIX_BUILD_GIT_<NAME>_COMMIT` | Exact declared commit corresponding to that checkout.                                                                                                                                                                                                                                                                                            |

`local-build` passes its current executable as `WASM_POSIX_XTASK_BIN` to
recipes. Output and runtime-file metadata queries reuse that source-built driver rather
than compiling another xtask inside every recipe's private Cargo roots.
The sysroot check that runs before each package build computes the GL
driver's key with it too. Parallel `cargo run` calls would replace the shared
xtask binary while other packages are starting it, and macOS can kill a
process whose binary is replaced at that moment.
Standalone callers still prepare xtask through Cargo and use its reported
artifact path.

Recipes that declare `cargo:host-native` in their build inputs receive
`WASM_POSIX_NATIVE_HELP_RUNNER`. The resolver builds that native executable
in a checkout-local Cargo target directory before starting the recipe, so
manual-page packages share the tool while keeping their guest captures and
output files in their own work directories.

`WASM_POSIX_LOCAL_BUILD_JOBS` controls how many graph nodes the scheduler can
run at once. Set `WASM_POSIX_BUILD_JOBS` inside the dev shell to limit
parallel work within recipes that accept it, for example by running
`scripts/dev-shell.sh env WASM_POSIX_BUILD_JOBS=2 <command>`. The FFmpeg
package, native reference build, and FATE build use eight jobs by default.

For a checkout-local rootfs build, set `KANDELO_SOURCE_CACHE_ROOT` to a
directory below `.scratch`. The rootfs wrapper accepts the resolver's
private work and output directories when both are below that cache's
canonical `source-only-v1/compiled` directory. The two destinations must
remain disjoint. This also supports `./run.sh partial shell` with an
isolated cache in the checkout.

The resolver also supplies `WASM_POSIX_INSTALL_OUTPUT_METADATA`, a JSON array
of Rust-selected program output declarations for this exact package. Sealed
`install_local_binary` calls use it without Cargo, verify the package name and
refuse ambiguous output lookup or a conflicting explicit fork policy. Ordinary
mirrored installs query the manifest instead of trusting ambient metadata.
Recipes must not manufacture this metadata or pass another package's array.

When selected direct dependencies declare originals, the resolver supplies
`WASM_POSIX_DEP_ORIGINAL_INPUTS`: a readonly, version-1 JSON file in the private
recipe work directory. Its kind is `kandelo-dependency-original-inputs`; it
binds the consumer package and each original to the selected executable,
architecture, cache key, native paths, permissions, lengths and SHA-256 hashes.
The parent applies ordinary cache admission and verifies original content
before issuing it, including wasm32 fallback for wasm64 consumers. It removes
inherited values and leaves the variable absent when no dependency needs it.
Readers limit metadata to 4 MiB and 4096 records, refuse unknown fields and
duplicate identities, and recheck actual files with bounded stable reads.
This build-time handoff avoids nested index generation inside sealed image
recipes; it is not guest execution or package-upgrade authority.

The optional producer-side `[[outputs]].original_wasm` declaration associates
a raw original with an output without changing executable layout. When used,
the resolver supplies `WASM_POSIX_BUILD_ORIGINAL_STORE` below the private work
root so transformation can retain the exact input before recipes overwrite it.
Inspection modes do not touch that store. The installer verifies and copies the
original before publishing its output; canonical admission checks content and
receipt binding. Neither environment variable is a runtime execution authority.
SourceOnly publication and its index/aggregate receipts now carry immutable
companion generations below the reserved
`programs/<arch>/.originals/<package>/<cache-key>/` namespace. Originals are
associated data, not executable/runtime members that change scalar layout.
Companions become durable before executable activation and are never replaced
with different content at the same generation path. The binary resolver
uses the executable's selected tier to identify the companion. When it selects
the local SourceOnly projection, the companion path and receipt use that
projection's cache key. The `less` recipe is the
first SourceOnly producer to enable retention. Shell image builders resolve
the exact associated original from the selected package, validate its binding
in Rust and register a read-only digest-bound lazy file rather than embedding
its body. An existing lazy executable from an explicitly selected dependency
does not suppress original registration. Programs provided only by the base
image remain base-owned rather than becoming undeclared direct dependencies.
The actual package and image save/reload path are validated; full products have
not yet been rebuilt for this change. Cache-backed Default mirrors also publish
immutable originals before executable links, retaining scalar/package layouts
and revalidating originals before each executable mutation. Default asset
collection binds original paths to the same selected executable generation;
missing executables cannot bypass that binding through literal-path fallback.
`xtask vfs-image prepare-rootfs` also consumes these dependency bindings, either
through the inherited variable or explicit `--original-inputs` argument
(`ROOTFS_ORIGINAL_INPUTS` for `build-rootfs.sh`). Without either, a direct
rootfs build asks the binary resolver for each output's original. Rust checks
every binding against the
program's own reference. Both eager and lazy programs retain readonly lazy
originals; unrelated data files remain ordinary data. Standalone selected
SourceOnly trees consult their recorded declarations even if a program's
original reference was stripped.
Generated references must round-trip through the image-owned lazy grammar;
unsupported original names are refused before registration, including literal
percent escapes that would otherwise name a different file after decoding.
Manual direct-local sessions, runtime-side module originals and automatic
execution remain unfinished. Direct-local sessions require their own complete
original staging rather than borrowing a cache-backed generation's originals.
See [original-program retention](persistent-program-compatibility.md#original-program-retention-prototype)
for the current integration boundary and unfinished runtime work.

Scripts that accept the optional sealed-build roots should source
`scripts/package-build-roots.sh`. Explicit source, work, and output roots must
be absolute, normalized, real non-symlink directories with no pairwise overlap.
The source root is immutable input: copy it below the work root before patches,
configure steps, code generation, or compilation. Work products stay below the
work root, and only declared artifacts are installed into the output root. This
keeps the normal source-build path usable by package recipes without granting
write access to either the reviewed Kandelo checkout or verified source tree.

`kandelo_package_stage_verified_source` has two distinct acquisition
boundaries. Under SourceOnlyV1 it requires both resolver-owned source paths,
revalidates the archive and source paths, requires an exact optional
positional-source match, and copies the tree only to a new destination below
the caller's work root. That branch never invokes `curl`, even when URL
arguments are present; only the private copy becomes owner-writable. Under the
Default policy, the helper retains its existing caller-verified-directory
precedence and URL/SHA download-and-verify fallback.

**GNU redirector fallback.** `ftpmirror.gnu.org` is a redirector: it answers
each request with a redirect to one mirror chosen for the client, and it keeps
choosing that mirror even while the mirror is down. Retries restart from the
declared URL, so they cannot escape a dead mirror. When a `source.url` on
`ftpmirror.gnu.org` fails after its retry budget, both download paths (the
`kandelo_package_stage_verified_source` shell helper and the Rust resolver's
archive fetcher) try the canonical origin `https://ftp.gnu.org/gnu/<path>`
once, with one leading `gnu/` path segment stripped the way the redirector
strips it. The declared `sha256` still governs what is accepted, and the
fallback is announced on stderr. No other host gets an invented fallback: a
dead non-GNU origin fails after its retry budget.

The `gzip`, `wget`, and `libiconv` recipes use this handoff and do not
redownload resolver-supplied source. `gzip` and `wget` build their
manifest-declared releases; their standalone download paths also verify
the declared SHA-256. All three keep mutable build state below the
caller's work root.

Archive recipes read primary version, URL, and SHA-256 identity with
`kandelo_package_load_source_metadata "$SCRIPT_DIR"`. The helper reads
`package.toml` using Python 3.11+'s TOML parser, rejects a conflicting resolver
tuple, and supplies the same metadata for standalone builds. It does not
export standalone identity into child recipes. Scripts must not maintain
fallback copies of these fields. Man-page recipes that stage upstream source
call `kandelo_man_pages_stage_source`, which loads the same manifest before
staging. NetSurf library wrappers use the shared NetSurf driver for this
check. Output-only wrappers delegate compilation.

The formerly legacy primary download paths now consume resolver-verified
source and caller-owned work roots. `kandelo_package_stage_primary_source`
replaces an existing private source copy, never the verified input, and
rejects overlap with source or output roots. Disposable scratch directories
come from `kandelo_package_make_work_dir`, below the caller's work root.
Redis, xz, and zstd now build their manifest releases; their publish
revisions were advanced because the previous defaults selected other bytes.

Auxiliary archives used by Ruby (libyaml, SQLite amalgamation, and the
sqlite3 gem) and espeak-ng (pcaudiolib) are direct source-kind dependencies.
`kandelo_package_stage_source_dependency` consumes their separately sealed
trees; standalone invocations resolve those same dependencies. The source
extractor accepts RubyGems `.gem` tar containers; a recipe unpacks the
verified inner `data.tar.gz` only inside its work root. This is not an
operating-system network sandbox. Runtime-data bundlers, host build tools,
and auxiliary inputs still require their own declared-input review before
claiming an entire compilation is offline or hermetic.

`libzip` and `libcurl` link every archive member into smoke executables and
call `scripts/check-package-imports.sh --require-startup`. There are no
package-local import allowlists. Executable and directly declared Wasm
side-file admission also runs in the resolver. Wasm inside runtime archives
is not recursively audited here. Host names and kinds come from shared ABI
declarations; typed kernel process imports come from the current
architecture's actual SDK libc and startup objects, plus the shared fork
import declaration.
Kernel-worker-only exports are not process imports. Unknown modules,
unknown main-module host names, and wrong kernel function types fail.
Side modules may import ordinary dynamic-library symbols and the loader's
`GOT.mem`/`GOT.func` namespaces (global offset table cells). GOT imports
must be mutable, non-shared globals with the module's pointer width, as
the shared loader supplies. Ordinary executables cannot import them.
Unknown kernel imports and reserved host imports of the wrong kind fail.
Relocatable objects are not audited as final programs. The smoke option preserves the
required memory and syscall-channel imports even for an otherwise empty
import section.

The shell audit runs its native Cargo tool with target compiler and linker
variables removed, including Wasm C/C++ and Rust flags. Caller-owned Cargo
directories and resolver identity remain intact. A package's cross-build
environment must not compile the native tool's C dependencies for Wasm.

Repository package build entry points ensure musl core freshness before
cache identities are calculated for SDK recipes. Standalone resolution of
`toolchain = "none"` targets skips that preparation; any SDK dependencies
still retain their ordinary cache identities and build requirements. Both sysroots record input fingerprints
and installed core-output receipts. A current source stamp with missing or
altered installed bytes is not a cache hit. Builds compile from private
musl copies under architecture-specific locks and publish only a validated
core; they do not overlay or clean the input submodule. Graphics refresh
is separate from core freshness during package resolution.

Automation fixtures use `scripts/package-test-fixtures.sh` to copy the
real recipe metadata and source helpers and to emit programs with the
current ABI contract. Tests exercise metadata disagreement, immutable
source handoff, private output roots, and stale/incomplete SDK rejection
without encoding the current package release as an expected test result.

The libcxx package is intentionally stricter than ordinary source-fetching
packages. It builds the C++ standard library from the exact LLVM source
derivations exported by `flake.nix` (`WASM_POSIX_LLVM_LIBCXX_SOURCE` and
`WASM_POSIX_LLVM_LIBUNWIND_SOURCE`) and hard-fails if `LLVM_VERSION`,
`clang --version`, and `packages/registry/libcxx/package.toml` disagree.
That Nix-only restriction applies to rebuilding the repo's libcxx package
from source; it does not restrict normal SDK users compiling against a
published sysroot/libc++ artifact.

After the script exits 0, the resolver verifies every path in
`outputs.{libs,headers,pkgconfig,files}` exists under `$WASM_POSIX_DEP_OUT_DIR`.
A missing output fails the build (and the temp dir is cleaned up,
so a retry starts clean).

### Recipes build only in their work root

A recipe configures, fetches, patches, generates, and compiles only under
`WASM_POSIX_DEP_WORK_DIR`, and installs only into `WASM_POSIX_DEP_OUT_DIR`.
It does not write its package directory, other checkout paths such as
`sysroot/`, `local-binaries/`, or `apps/`, or a fixed path such as
`/tmp/<name>-<version>.tar.xz`.

The reason is concurrency within one worktree. Two resolves of the same
recipe can run at once: two Vitest files that both miss a package's cache, a
`local-build` beside a test, or the wasm32 and wasm64 builds of one recipe.
Each gets its own work root, but a tree at a fixed path such as
`$SCRIPT_DIR/qtbase-build` is shared. When two qtbase resolves ran together,
the second build's `rm -rf "$BUILD_DIR"` deleted the first one's tree while it
was linking (`llvm-ranlib: unable to load 'lib/libQt6InputSupport.a'`). Run
one after the other, both passed.

The usual shape is:

```bash
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32   # standalone default
SRC_DIR="$KANDELO_PACKAGE_WORK_DIR/<name>-src"
BUILD_DIR="$KANDELO_PACKAGE_WORK_DIR/<name>-build"
kandelo_package_stage_primary_source <name> "$SRC_DIR" "$KANDELO_PACKAGE_WORK_DIR"
if [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ] && [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    export WASM_POSIX_INSTALL_LOCAL_MIRROR=0          # before install_local_binary
    export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
fi
```

A standalone run (no resolver variables) keeps its trees beside the script,
as before. `"${WASM_POSIX_DEP_WORK_DIR:-$SCRIPT_DIR}"` is the equivalent
one-line form for recipes that do not use the helper.

The arguments after the work root list every architecture the recipe builds,
matching the manifest's `arches`. The helper takes the resolver's
`WASM_POSIX_DEP_TARGET_ARCH` (a standalone run takes the first listed
architecture) and fails before creating any root when the request is not in
the list, so a recipe never builds one architecture under the other's name.
From that one value it sets:

| Variable | wasm32 | wasm64 |
|---|---|---|
| `KANDELO_PACKAGE_TARGET_ARCH` | `wasm32` | `wasm64` |
| `KANDELO_PACKAGE_SDK_TARGET` | `wasm32posix` | `wasm64posix` |
| `KANDELO_PACKAGE_MESON_CROSS_FILE` | `<checkout>/sdk/meson/wasm32posix.ini` | `<checkout>/sdk/meson/wasm64posix.ini` |
| `KANDELO_PACKAGE_SYSROOT` | `$WASM_POSIX_SYSROOT`, else `<checkout>/sysroot` | `$WASM_POSIX_SYSROOT`, else `<checkout>/sysroot64` |

A recipe that builds both uses these instead of spelling `wasm32` itself:

```bash
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32 wasm64
CC="$KANDELO_PACKAGE_SDK_TARGET-cc"
meson setup --cross-file "$KANDELO_PACKAGE_MESON_CROSS_FILE" "$BUILD_DIR" "$SRC_DIR"
```

The sysroot choice is the one the SDK driver makes, so a recipe that passes
`$KANDELO_PACKAGE_SYSROOT` on to a build system names the same libc the
wrappers link. A Meson recipe lists every cross file it can select in
`build.toml` `inputs` (`sdk/meson/wasm32posix.ini` and
`sdk/meson/wasm64posix.ini`), because the cross file is part of its build
closure. A single-architecture recipe keeps the one-argument form
(`kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32`); its roots and
its rejection of the other architecture are unchanged.

The SDK compiler driver maps `WASM_POSIX_DEP_WORK_DIR` to
`/usr/src/kandelo-build/<name>` in `-ffile-prefix-map`, so a work root whose
name carries the builder's PID does not reach compiled output. A recipe that
compiles with raw `clang` or `rustc` must add the equivalent map itself.

The resolver enforces the recipe-directory part of this contract. Before the
build script runs, it records the metadata of every entry below the package
directory and below the build script's directory (type, size, mode, inode,
link target, and modification and status-change times, without following
symlinks). After the script exits, it records them again. Any difference
fails the build with the recipe's name, the changed paths, and this rule, and
nothing is published. Deleting and recreating a stale tree, or creating and
removing a scratch file, is caught through the containing directory's times.
The guard watches only those directories: writes elsewhere in the checkout
are not detected and remain review's responsibility.

Two shared locations outside the work root are intentionally written during
builds and are safe under concurrency. `scripts/run-wasm-fork-instrument.sh`
rebuilds `tools/bin/wasm-fork-instrument` when its input-hash stamp is stale,
staging under a per-process name and publishing with `mv`. The VFS image
builders' source cache (`cargo xtask package-source`, under
`$XDG_CACHE_HOME/kandelo/vfs-build-sources` or
`~/.cache/kandelo/vfs-build-sources`) publishes each verified archive
atomically and extracts to a per-process directory before renaming it into
place.

### Toolchain on PATH

The SDK PATH rules below apply to the default `build.toolchain = "sdk"`.
Toolchain-free recipes remove SDK paths as described in the
[recipe contract](#schema-packagetoml-recipe--buildtoml-project-view).

The SDK CLI tools (`wasm{32,64}posix-{cc,c++,ar,ranlib,nm,strip,
pkg-config,configure}`) are small wrapper scripts under `sdk/bin/`.
Each names the tool it is and runs this worktree's SDK driver
(`crates/kandelo-cc`, built on first use into
`sdk/.build/bin/kandelo-cc` and rebuilt when its sources change; see
`sdk/src/kandelo-cc.sh`). Every build script sources `sdk/activate.sh`
near the top, which prepends `<worktree>/sdk/bin/` to `PATH`, and the
local-build engine prepends it for every recipe. This makes the
toolchain worktree-local: a build in worktree A always uses worktree
A's SDK, even if worktree B has run `npm link`.

`cd sdk && npm link` also works (the wrappers follow the global
symlink back to their checkout), but it is optional, and discouraged
for multi-worktree development because the global symlink routes
every shell to a single worktree's SDK.

### Sysroot libraries are not packages

The opt-in `libkandelo-ucontext-unsupported.a` and `libkandelo-mprotect.a` are also sysroot artifacts,
not packages. Bootstrap checks required core outputs and installed-byte
receipts against the current musl, overlay, glue, build-script, and
toolchain inputs. Missing archives, stale input stamps, or altered outputs
trigger `scripts/build-musl.sh --ensure`, including sysroots provisioned
before receipts were introduced.
The full `./run.sh local-build` and `./run.sh build-browser` paths provision
the SDK and both architecture sysroots before deriving the package graph's
cache identities, matching the prerequisite ordering of bootstrap builds.

Some APIs are part of the Kandelo sysroot rather than the package graph.
`libgbm.a` and the Rust GL driver, installed as `libEGL.a` and
`libGLESv2.a` (wasm32 only) by `scripts/build-gl-driver.sh`, are built when
`scripts/build-musl.sh` provisions a sysroot and exposed through
`wasm32posix-pkg-config`; they are not outputs of the
`kernel` package and should not be modeled as standalone package
dependencies. `libdrm.a` sits beside them in the sysroot and is reached the
same way, but it *is* a package — `scripts/build-dri-stubs.sh` resolves
`packages/registry/libdrm` and copies the result in.

`scripts/build-dri-stubs.sh` records the digest of the sources it builds
from in `sysroot/.kandelo-dri-stubs.input-hash`, and `xtask bootstrap
sysroot` runs it on every resync — including the fast path that reuses a
core whose source stamp and installed-byte receipt are current. Without
that, a sysroot provisioned before a glue or `libdrm` change kept its old
archives indefinitely: declaring the sources in `build.toml.inputs` moves
the *cache key*, but the link still consumes whatever `sysroot/lib` happens
to hold, and `-Wl,--allow-undefined` turns each missing entry point into an
`env.*` import that traps at call time instead of failing the link. The GL
driver is a layer of the same kind: `scripts/build-gl-driver.sh` records
its inputs, the driver's Cargo closure among them, in
`sysroot/.kandelo-gl.input-hash` and runs whenever `build-musl.sh` checks
or builds a sysroot, `--core-only` included. Its inputs are in neither the
libc key nor the global toolchain inputs, so a driver edit rebuilds the GL
layer alone and re-keys only the packages that declare the driver.

A package that depends on those libraries should:

1. Source `sdk/activate.sh` and set `WASM_POSIX_SYSROOT` to the active worktree
   sysroot, as other package build scripts do.
2. Link with `wasm32posix-pkg-config --cflags/--libs` for `libdrm`, `gbm`,
   `egl`, and/or `glesv2`.
3. Declare only the consumer artifact in `[[outputs]]`.
4. Add the relevant DRI inputs (`libc/glue/libgbm_stub.c`,
   `packages/registry/libdrm/*`, `scripts/build-dri-stubs.sh`) to
   `build.toml.inputs` so cache keys move when those libraries change. A
   package that links the GL driver (`libEGL.a`, `libGLESv2.a`) declares
   its inputs too (`cargo:kandelo-gl`,
   `crates/kandelo-gl/build-archive.sh`,
   `sdk/rust/wasm32-unknown-kandelo.json`, `scripts/build-gl-driver.sh`,
   `scripts/write-graphics-pkgconfig.sh`), unless a dependency it links the
   driver through, such as `sdl2` or `wlroots`, already does. The resolver
   refuses a program that imports `kandelo.kgpu.v2` without that
   declaration on the package or a dependency.

### Building inside Kandelo

A cross-compiled build that compiles helper programs and runs them during the
build runs them on the build machine, so what they generate describes the
build machine rather than the wasm32 target. NetHack's `makedefs` named the
maintainer's OS in the game's banner and wrote 8-byte `long` fields that the
32-bit game reads as 4 bytes. A recipe can instead run its whole build, helpers
included, inside a Kandelo machine through the guest toolchain, as
`packages/registry/nethack` now does:

```bash
source "$REPO_ROOT/scripts/guest-build.sh"
WS="$WASM_POSIX_DEP_WORK_DIR/ws"
cp -R "$SRC" "$WS"
kandelo_guest_build --workspace "$WS" \
    --input /deps/ncurses="$WASM_POSIX_DEP_NCURSES_DIR" \
    --env CC=cc \
    -- /bin/sh -c 'make -j2'
install -m 0755 "$WS/prog.wasm" "$WASM_POSIX_DEP_OUT_DIR/prog.wasm"
```

The contract:

- `package.toml` lists `kernel@0.1.0` and `kandelo-build-image@0.1.0` in
  `depends_on`. The machine boots exactly those artifacts. The build image is
  the canonical rootfs with every tool resident, plus `kandelo-sdk.zip`
  expanded under `/usr` (`cc`, `c++`, `wasm32posix-ar`, `wasm32posix-ranlib`
  and the LLVM tools) and the clang package's binary tools in `/usr/bin`
  (`ar`, `ranlib`, `nm`, `strip`, `objdump`, `llvm-readobj`, ...; see
  `images/vfs/manifests/shell/shell.kandelo-manifest`). The native image
  builder reads `images/vfs/manifests/build-image.kandelo-manifest`, which
  includes the shell's LLVM and developer-tool sections and binds them to
  the recipe's exact resolver outputs.
  It is never served to browsers.
- A step that only runs programs it already has, and compiles nothing in the
  guest, lists `rootfs@0.1.0` instead of `kandelo-build-image@0.1.0`, and the
  machine boots the base rootfs. That avoids building the guest compiler
  toolchain the build image carries. Ruby's build runs its wasm32 `miniruby`
  this way (`packages/registry/ruby`).
- `build.toml` `inputs` lists `scripts/guest-build.sh`,
  `scripts/guest-build.ts`, `tools/xtask/src/guest_build.rs`,
  `host/src/node-guest-build.ts` and the host runtime
  it imports, and `cargo:runtime-core`, as `coreutils-docs` does: the kernel and
  host runtime are part of the output's identity.
- The workspace is mounted read-write at `/build` and must be a copy under
  `WASM_POSIX_DEP_WORK_DIR`, never the checkout. Nothing on the host may
  write it while the command runs: the runner declares the mount
  exclusively owned, which is what lets the host filesystem perform
  O_APPEND writes (`>>`, build logs, m4's `--debugfile`) with exact
  results. `--input` mounts are
  read-only. Neither may sit under a path the in-kernel tmpfs owns (`/tmp`,
  `/var/tmp`, `/var/run`, `/home/maker`, `/root`, `/srv`); the
  runner refuses them.
- The command runs as root with an exact environment: `PATH=/usr/bin:/bin`,
  `HOME=/build/.home`, `TMPDIR=/build/.tmp`, `LC_ALL=C`, `TZ=UTC0`,
  `SOURCE_DATE_EPOCH`, `KANDELO_CC_DEFER_FORK_INSTRUMENTATION=1`, and any
  `--env` additions. `--env` cannot replace those. The last keeps every
  fork-capable program the build links as wasm-ld wrote it, as the cross SDK
  does, so `install_local_binary` instruments it with the recipe's fork
  settings. A program the build links and runs during the build therefore
  cannot fork (see [Where instrumentation runs](sdk-guide.md#where-instrumentation-runs)).
- Files the guest creates reach the host as mode `0600`; the guest's `chmod`
  is not persisted to the host. Set output modes on the host while installing.
  A program the build links can still be run in the same command, because the
  guest sees its own modes for the session.
- The machine uses the real clock. The image-build deterministic clock
  restarts at the epoch for every process, which would let a later step write
  an output older than its input and break `make`. Reproducibility comes from
  `SOURCE_DATE_EPOCH`; prove it by building twice.
- The command fails the build with its own exit status, or 124 after its
  timeout (one hour unless `--timeout-ms` says otherwise). Output streams to
  stderr and to `$WASM_POSIX_DEP_WORK_DIR/guest-build.log`.
- The in-guest compiler runs the build machine's compile, link and
  `wasm-opt` jobs, but it does not yet fork-instrument or stamp the ABI
  digest (see [the SDK guide](sdk-guide.md#compile-inside-the-base-shell)).
  A program built this way that calls `fork()` cannot run until it is
  instrumented on the build machine.
- `--delegate-sdk-tools` runs the guest's compiler, linker, archiver and
  symbol lister as this checkout's native SDK driver whenever every path a
  command names is on `/build` or an `--input`, and in the guest otherwise.
  The outputs are the same bytes; configure, make and the programs the
  build runs stay in the guest. The runner builds the native driver with
  `scripts/build-kandelo-cc.sh` if needed, logs every SDK run that stayed in
  the guest with the reason, and ends with a count. The native tools act
  with the host user's permissions on the mounts, in a sandbox that
  confines them to the mounts, the SDK and the native toolchain (macOS and
  Linux only). See
  [Running SDK tools natively](sdk-guide.md#running-sdk-tools-natively).

This is a Node host facility. The browser host has no host-directory mount
backend, and package builds do not run in browsers.

## Migrating a consumer to the cache

When converting a `build-<prog>.sh` from "call the prerequisite
`build-<lib>.sh` directly and install into the sysroot" to "resolve
via the package cache," follow the patterns below.

### 1. Standard resolve pattern

Every cache-using build script repeats the same shape near the
top. Minimal example for a single-dep consumer (zlib only):

```bash
#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"

# Worktree-local SDK on PATH (see "Toolchain on PATH" above).
source "$REPO_ROOT/sdk/activate.sh"

SYSROOT="${WASM_POSIX_SYSROOT:-$REPO_ROOT/sysroot}"
export WASM_POSIX_SYSROOT="$SYSROOT"

HOST_TARGET="$(rustc -vV | awk '/^host/ {print $2}')"
resolve_dep() {
    local name="$1"
    (cd "$REPO_ROOT" && cargo run -p xtask --target "$HOST_TARGET" --quiet -- build-deps resolve "$name")
}

ZLIB_PREFIX="${WASM_POSIX_DEP_ZLIB_DIR:-}"
if [ -z "$ZLIB_PREFIX" ]; then
    echo "==> Resolving zlib via cargo xtask build-deps..."
    ZLIB_PREFIX="$(resolve_dep zlib)"
fi
[ -f "$ZLIB_PREFIX/lib/libz.a" ] || {
    echo "ERROR: zlib resolve missing libz.a at $ZLIB_PREFIX" >&2
    exit 1
}
```

The pieces:

- **`source "$REPO_ROOT/sdk/activate.sh"`** — prepends
  `<worktree>/sdk/bin/` to `PATH`, so `wasm32posix-cc` and
  friends route through this worktree's SDK source. Replaces
  the old `cd sdk && npm link` step (PR #358).
- **`resolve_dep` helper** — pinned to the host target so cargo
  picks up the host toolchain even when a `.cargo/config.toml`
  in the tree sets a wasm default. Stdout is the resolved path;
  stderr carries log output (PR #355 redirected child build
  scripts to stderr — see caveat 1 below).
- **`WASM_POSIX_DEP_<NAME>_DIR` short-circuit** — when the outer
  caller (an aggregator script, or the parent resolver running a
  consumer that itself appears in the dep graph) already knows
  the dep's path, it sets the env var and the script skips the
  cargo invocation. Cuts redundant resolves when many consumers
  pull the same dep in series.
- **Presence-check after resolve** — verifies the expected file
  actually exists. Catches "build script returned 0 but produced
  the wrong artifacts" before the consumer's `configure` step
  emits a confusing diagnostic.

For each additional dep, repeat the `<NAME>_PREFIX` stanza
(uppercase the dep name, `-` → `_`). Multi-dep consumers do this
4–5 times in a row (see PHP: `ZLIB_PREFIX`, `SQLITE_PREFIX`,
`OPENSSL_PREFIX`, `LIBXML2_PREFIX`).

### 2. The CPPFLAGS/LDFLAGS contract

**This is the load-bearing rule for autoconf consumers.** Every
cache-using build script that runs an autoconf-style `configure`
must set both `PKG_CONFIG_PATH` _and_ `CPPFLAGS=-I` / `LDFLAGS=-L`.
Setting only one silently drops the dep.

Why: autoconf probes for a library along two independent paths
during `configure`, and which path runs depends on how the
project's `configure.ac` was written.

| Probe path   | What configure runs                                                    | What env it reads                       |
| ------------ | ---------------------------------------------------------------------- | --------------------------------------- |
| pkg-config   | `pkg-config --cflags <name>` / `--libs <name>`                         | `PKG_CONFIG_PATH`, `PKG_CONFIG`         |
| Raw autoconf | `AC_CHECK_HEADER([zlib.h])`, `AC_CHECK_LIB([z], [...])`, `AC_TRY_LINK` | `CPPFLAGS`, `LDFLAGS`, `CFLAGS`, `LIBS` |

A consumer typically tries pkg-config first; if pkg-config
returns success, the resulting `-I` / `-L` flags are used. If
pkg-config fails (no `.pc` file, or the project never invoked
`PKG_CHECK_MODULES` for that lib), configure falls back to
`AC_CHECK_HEADER`/`AC_CHECK_LIB`. The raw probe finds headers
and libraries **only** in directories listed in `CPPFLAGS=-I…`
and `LDFLAGS=-L…`. There is no implicit fallback to
`PKG_CONFIG_PATH`.

Practical rule for every cache-using build script that runs
autoconf-style configure:

```bash
PKG_CONFIG_PATH="$ZLIB_PREFIX/lib/pkgconfig" \
CPPFLAGS="-I$ZLIB_PREFIX/include" \
LDFLAGS="-L$ZLIB_PREFIX/lib" \
wasm32posix-configure …
```

Concrete bug from PR #352 (D.1 cpython): an early draft set only
`PKG_CONFIG_PATH`, which let the pkg-config-based probe for zlib
succeed but caused CPython's _separate_ `py_cv_module_zlib`
detection (raw `AC_CHECK_HEADER`) to report `missing` because no
`-I$ZLIB_PREFIX/include` was on `CPPFLAGS`. The build then
silently produced a Python without `import zlib`.

For multi-lib consumers, compose by colon-joining
`PKG_CONFIG_PATH` and space-joining the `-I` / `-L` flags:

```bash
DEP_PKG_CONFIG_PATH="$ZLIB_PREFIX/lib/pkgconfig:$SQLITE_PREFIX/lib/pkgconfig:$OPENSSL_PREFIX/lib/pkgconfig:$LIBXML2_PREFIX/lib/pkgconfig"
DEP_CPPFLAGS="-I$ZLIB_PREFIX/include -I$SQLITE_PREFIX/include -I$OPENSSL_PREFIX/include -I$LIBXML2_PREFIX/include"
DEP_LDFLAGS="-L$ZLIB_PREFIX/lib -L$SQLITE_PREFIX/lib -L$OPENSSL_PREFIX/lib -L$LIBXML2_PREFIX/lib"

PKG_CONFIG_PATH="$DEP_PKG_CONFIG_PATH" \
CPPFLAGS="$DEP_CPPFLAGS" \
LDFLAGS="$DEP_LDFLAGS" \
wasm32posix-configure …
```

This pattern is used verbatim in `build-php.sh` (PR #354 / D.3).

### 3. Source-kind workflow (worked example: pcre2 in MariaDB)

`kind = "source"` is the right choice when a consumer needs the
unbuilt source tree of a dep, not a pre-built static-library
prefix. The canonical case is **PCRE2 inside MariaDB** (PR #357 /
D.5): MariaDB's CMake expects to compile PCRE2 against its own
internal headers and link the result statically into `mariadbd`,
so a generic `libpcre2.a` would not satisfy it.

The pcre2-source manifest (`packages/registry/pcre2-source/package.toml`):

```toml
kind = "source"
name = "pcre2-source"
version = "10.44"

[source]
url = "https://github.com/PCRE2Project/pcre2/releases/download/pcre2-10.44/pcre2-10.44.tar.gz"
sha256 = "86b9cb0aa3bcb7994faa88018292bc704cdbb708e785f7c74352ff6ea7d3175b"

[license]
spdx = "BSD-3-Clause"
```

No `[outputs]`, no `[build].script_path` — the resolver fetches and
extracts in-place into
`<cache_root>/sources/pcre2-source-10.44-rev1-<sha>/`. No
`<arch>` segment because source trees are arch-agnostic.

The MariaDB package (`packages/registry/mariadb/package.toml`) ships `mariadbd.wasm`, the upstream interactive client
`mariadb.wasm` (with its bundled GPLv2-compatible line editor), and the
`mysqltest.wasm` test runner. The shell exposes the interactive client as `mariadb` and `mysql`;
the test runner remains available in MariaDB test images. The recipe builds
target terminfo privately from the declared `ncurses-source` dependency on both
architectures; it does not substitute libc or a host library for curses.

```toml
depends_on = ["pcre2-source@10.44", "ncurses-source@6.5", "libcxx@23.1.3"]
```

The MariaDB build script (`packages/registry/mariadb/build-mariadb.sh`,
abridged):

```bash
# Source-kind direct deps export under _SRC_DIR (note the suffix).
PCRE2_SOURCE_DIR="${WASM_POSIX_DEP_PCRE2_SOURCE_SRC_DIR:-}"
if [ -z "$PCRE2_SOURCE_DIR" ]; then
    PCRE2_SOURCE_DIR="$(resolve_dep pcre2-source)"
fi
[ -f "$PCRE2_SOURCE_DIR/CMakeLists.txt" ] || {
    echo "ERROR: pcre2-source missing CMakeLists.txt" >&2; exit 1; }

# Build PCRE2 in the consumer's work root with the same SDK toolchain
# selected for MariaDB's target architecture.
cmake -S "$PCRE2_SOURCE_DIR" -B "$PCRE2_BUILD" \
    -DCMAKE_TOOLCHAIN_FILE="$TOOLCHAIN_FILE" \
    -DPCRE2_BUILD_TESTS=OFF -DBUILD_SHARED_LIBS=OFF …
cmake --build "$PCRE2_BUILD" --target pcre2-8-static pcre2-posix-static

# Install into sysroot for mariadb's main cmake to link against.
cp "$PCRE2_BUILD/libpcre2-8.a"     "$SYSROOT/lib/"
cp "$PCRE2_BUILD/libpcre2-posix.a" "$SYSROOT/lib/"
cp "$PCRE2_BUILD/pcre2.h"          "$SYSROOT/include/"
cp "$PCRE2_SOURCE_DIR/src/pcre2posix.h" "$SYSROOT/include/"
```

Key contracts illustrated:

- **`_SRC_DIR` suffix, not `_DIR`.** A source-kind dep exports
  `WASM_POSIX_DEP_<NAME>_SRC_DIR` so the consumer immediately
  knows it received an unpacked source tree, not a built-artifact
  prefix. See decision 12 in
  `docs/plans/2026-04-22-deps-management-v2-design.md`.
- **The cache holds source; the build is consumer-local.** The
  arch-agnostic source lives once in the shared cache; the
  arch-specific build output (`pcre2-wasm-build/` + sysroot
  copies) stays inside the consumer's worktree. Avoids forcing
  every consumer that vendors PCRE2 into the same flag matrix.
- **Light presence-check on the unpacked tree.** `[ -f
CMakeLists.txt ]` catches a partial extract or the wrong tarball
  layout before cmake emits a more confusing error.
- **A source-kind entry does not exclude a library-kind one for the
  same upstream.** `packages/registry/pcre2/` builds the same 10.44
  tarball into a cached `libpcre2-8.a` for glib's GRegex. The two
  entries are independent: `pcre2-source` stages the tree MariaDB
  configures itself, `pcre2` publishes an archive.

### 4. Caveats / known footguns

Real issues encountered during D.1–D.5 and how to avoid them.

1. **Build-script stdout flooding the captured path.** Pre-PR
   #355, on a cache miss, the inner build-script's stdout
   reached `resolve_dep`'s shell capture and corrupted the
   resolved path with build-log noise. Fixed in PR #355 (D.4):
   `cmd_resolve` now redirects child stdout to stderr, leaving
   only the canonical path on stdout. Until that fix is in your
   base branch, work around by warming the cache first
   (`cargo xtask build-deps resolve <name>` once, ignore stdout)
   so subsequent `resolve_dep` calls hit the cache and return
   the path cleanly.
2. **Silently dropped CPPFLAGS / LDFLAGS.** See section 2 above.
   If a consumer's `configure` reports a dep "missing" even
   though pkg-config swears it is there, the consumer almost
   certainly has a separate raw `AC_CHECK_HEADER` probe and you
   forgot `-I<prefix>/include` on `CPPFLAGS`.
3. **SDK invocation crossing worktrees.** Pre-D.6, the SDK was
   installed by `npm link`, which created a single global
   `wasm32posix-cc` symlink. Two worktrees taking turns to
   `npm link` would silently swap which source tree handled
   compilation — a build started in worktree A could be served
   by worktree B's SDK if the user `npm link`-ed B more
   recently. Fixed in PR #358 (D.6): `source sdk/activate.sh`
   prepends the worktree-local `sdk/bin/` to `PATH`. Always
   source it; do not rely on `npm link`.
4. **Sysroot `lib/pkgconfig/` directory.** Some sub-builds
   (libyaml inside ruby was the trigger) implicitly relied on
   an earlier zlib install creating `$SYSROOT/lib/pkgconfig/`.
   After migrating zlib out of `build-<prog>.sh`, that mkdir
   went with it, and the sub-build later failed trying to
   `cp foo.pc $SYSROOT/lib/pkgconfig/`. If your migrated script
   still installs anything into the sysroot's pkgconfig dir,
   add an explicit `mkdir -p "$SYSROOT/lib/pkgconfig"` near the
   top.

### 5. Optimization-level workarounds

A few cross-compiles use a lower `-O` level for specific files
because of suspected LLVM wasm32 codegen bugs at higher levels,
observed on LLVM 21. They have not yet been re-tested on Kandelo's
pinned LLVM 23.1.3. None of these has a standalone reduction yet,
so the compiler bug is unverified; the per-file rules stay until
one exists or the fault is found elsewhere. The migration pattern
doesn't change this — these are pre-existing issues that surface
independent of the cache — but consumers must keep the per-file
workaround in place when porting their build script:

- **Erlang `erl_unicode.c`** — compiled at `-O1` (rest of OTP
  builds at `-O2`). At `-O2`, aggregate initialization of structs
  that hold shadow-stack pointers appears to be miscompiled,
  breaking ESTACK iodata traversal. Adding `fprintf` inside the
  function changes code layout enough to mask the failure, hence
  the Heisenbug character. Suspected, not verified: see the
  registry entry
  [`LLVM-WASM32-O2-ERLANG-MISCOMPILE`](../tests/runtime-workarounds/LLVM-WASM32-O2-ERLANG-MISCOMPILE/entry.md)
  and the `packages/registry/erlang/build-erlang.sh` comments.
- **Redis `tls.c`** — the build notes record LLVM 21.1.8 crashing
  inside `llvm::AsmPrinter::emitGlobalVariable` at `-O1` and above,
  and it has not been re-tested on LLVM 23.1.3. That crash claim
  is unverified and has no registry entry: the Redis build has TLS
  turned off, and stubbing `tls.c` out is a configuration choice
  that follows from that, not a workaround tied to a measured
  compiler defect. Re-enabling TLS would first
  need the crash reproduced; if it holds, a per-target Makefile
  rule could compile just `tls.c` at `-O0`.

The general pattern: identify the offending file, give it a
per-target rule in the consumer's Makefile (or invoke `clang`
on it directly with a different `-O` flag from the build
script), and leave the rest of the project at the original
optimization level. Document the rule inline so the next person
to touch the build doesn't quietly raise the level.

## Iterating on a package locally

Package resolution is local-first: every package is source-built through
the SDK/libc/resolver and cached locally by content hash. There is no
remote prebuilt-binary channel to publish to or fetch from.

When you edit a `packages/registry/<name>/package.toml`, `build.toml`,
or any input that changes the package's cache-key sha (`revision`,
`source.url`, `source.sha256`, declared build inputs, transitive deps),
the previously cached artifact no longer matches. The next
`cargo xtask build-deps resolve <name>` recomputes the cache key, misses
the canonical cache path, and rebuilds from source via `build-<name>.sh`.
No stale-archive handling is needed — a changed recipe simply rebuilds.

To try a package in a machine while you iterate, build a
[partial image](#partial-images) carrying only it. Before pushing, edit the
recipe and run `./run.sh local-build` (or `./run.sh browser`). The local DAG rebuilds the affected node and its
dependent products; unchanged content-addressed nodes are reused from
cache. See [Local DAG build](#local-dag-build) for the aggregate build
command and [Resolution order](#resolution-order) for the exact local
override, cache, and source-build tiers.

## Partial images

The canonical shell depends on about 55 packages, from PHP and MariaDB to
Qt and FFmpeg, and the browser app and `./run.sh local-build` build all of
them. A worktree that only needs to try one package pays for every other.
A **partial image** is a development build of one image that carries the
rootfs base plus only the packages you name:

```bash
./run.sh partial shell tmux less          # compose it (members come from the shared cache)
./run.sh partial shell tmux --with-tests  # ...then run packages/registry/tmux/test/
./run.sh partial lamp tmux                # LAMP on a partial shell
./run.sh browser --partial                # serve what is built, no full local-build
```

Every image that embeds the shell has a partial build: `shell`,
`wordpress`, `lamp`, `web-stack` and `wordpress-family`. For an image derived from the shell, the partial image
is that image's normal build with the partial shell in place of the
canonical one: its own packages (nginx, PHP, MariaDB, ...) are all present.
Images that do not embed the shell already build without it and have no
partial build.

What it contains:

- the `rootfs` package's closure (bash, coreutils, grep, sed, gawk,
  findutils, diffutils, make, login, sudo, ...) and `ca-certificates`;
- each named package, installed exactly as the canonical shell installs it:
  the same manifest entries, wrappers, exchange rules and
  `/etc/profile.d` script;
- only the activities whose `requires` packages are present (see
  [docs/package-sessions.md](package-sessions.md) "Activity catalog and game
  data"). The command prints every activity it left out and the packages
  that activity needs, e.g. `left out scummvm: needs scummvm, curl, unzip`.

A partial image can select packages already declared by the canonical shell.
Add the content with `package=` ownership to the shell manifest
and lock the dependency in `packages/registry/shell/package.toml`.
Naming a base package is a no-op.

**Optional packages** are the exception: bundles the canonical shell never
carries (see [Optional shell packages](#optional-shell-packages)). A partial
shell carries one only when it is named, together with everything it
requires. A group name stands for its members:

```bash
./run.sh partial shell flang-browser-bundle kandelo-sdk-browser-bundle
./run.sh partial shell compilers-extra kandelo-sdk-browser-bundle wasm-fork-instrument
```

The narrowed `shell` recipe depends on the registry's current version of each
named optional package. The Rust shell composer registers it through the same
path as a `lazy-archive` entry in the shell manifest. The command refuses an
optional package whose requirements are not also named.

How it is built: `xtask partial-image` builds the kernel, SDK and member
packages (and, for a derived image, its packages that do not embed the
shell) through the normal local-build engine and shared cache. It then
writes a registry root, `local-binaries/partial/registry/`, whose only
package is a `shell` recipe narrowed to the selection, and builds the image
package through the ordinary resolver with that root first on the
[registry search path](#registry-search-path). The narrowed recipe runs
`packages/registry/shell/build-shell.sh --selection`, which passes the
explicit package selection to `xtask vfs-image build-shell`.
Without a selection the composer builds the canonical shell with every
completeness check unchanged; with one it holds the image to that
selection: every file a selected package owns is present, every file an
unselected package owns is absent. The image's metadata records the
selection (`partialSelection`), and
`xtask partial-image` reads the selection and activities back from the
built image for `partial.json`.

Because the narrowed `shell` recipe and every image built on it have their
own cache keys, they sit in the shared on-disk cache beside the canonical
entries without replacing them, and an unchanged selection is a cache hit.

What it is not:

- **Not a product.** It is copied into `local-binaries/partial/`
  (`<image>-partial.kandelo-disk`, the manifest `partial.json`, and the baked
  `demo.json`), never into this worktree's published program view, so it
  cannot stand in for `shell.kandelo-disk` or any canonical image. One partial
  image exists per worktree; a new build replaces the previous one. The
  browser never serves it from a cache (see
  [docs/browser-support.md](browser-support.md) "Consumer-owned product
  selection").
- **Not evidence for the canonical image.** A partial image proves the
  named packages work on the base. It says nothing about the canonical
  shell or the images that embed it. Build those (`./run.sh local-build`)
  before claiming them.
- **Not published.** Nothing in CI or release builds a partial image.

Node tests can boot it: `host/test/partial-image.test.ts` boots the
worktree's partial image, runs the named packages' programs (fetched as lazy
files from this worktree's package view), and checks that unselected
programs are absent. It is skipped when no partial image is built.

## Optional shell packages

Some bundles are too large, or too rarely used, for every visitor's shell:
the Zig, Fortran (Flang), Swift and D compilers. They stay out of the
standard shell entirely. They are not in `packages/registry/shell/package.toml`,
the shell manifest or its dependency contract, the set lists them as
`registry_non_roots`, and a build without them never resolves them. The
standard shell image is the same with or without this mechanism.

`packages/registry/shell/optional-packages.json` is the one list. Each entry
names the package, the lazy archive it installs (address, mount point and a
member that must be present), and the shell packages it needs at run time
(`requires`). `groups` names sets of entries:

| Group | Packages |
|---|---|
| `compilers-extra` | `zig-browser-bundle`, `flang-browser-bundle`, `swift-browser-bundle`, `d-browser-bundle` |

A [partial shell](#partial-images) takes optional packages and groups by
name. A full build takes them with two repeatable flags:

```bash
./run.sh local-build --plan --with-package-group compilers-extra   # preview it
./run.sh local-build --with-package-group compilers-extra
./run.sh local-build --with-package zig-browser-bundle --with-package d-browser-bundle
./run.sh browser --with-package-group compilers-extra              # build, then serve it
./run.sh prepare-browser --with-package-group compilers-extra
./run.sh build-browser --with-package-group compilers-extra --base /kandelo/
```

`xtask bootstrap packages` and `xtask local-build run` and `plan --status`
take the same flags. An unknown package or group fails before anything
builds, listing what the file declares.

How it is built: the engine writes a `shell` recipe for the named set under
`local-binaries/shell-extension/registry-<digest>/shell/`
(`tools/xtask/src/shell_optional.rs`). It is the standard recipe with each
optional package, at the registry's current version, added to `depends_on`,
and its build pointed at a generated wrapper that runs
`packages/registry/shell/build-shell.sh --with-package <name>...`. For that
run the recipe shadows the registry's `shell` (the
[registry search path](#registry-search-path) with that root first); every
other package resolves from `packages/registry` as usual. The engine snapshots
the generated `package.toml` into its graph authority, so the plan, its
authority hash and every child build agree on the extended graph. The
optional packages and their closures build with the rest of the tree, and the
shell composer (`xtask vfs-image build-shell --optional-packages <name,...>`,
`tools/xtask/src/vfs_image_build/shell.rs`) installs each one exactly as it
does for a partial shell, with every canonical completeness check still
applied.

Identity: the extended recipe has its own cache key (its `depends_on` and
its wrapper's text differ), and so does every image built on it (`lamp`,
`wordpress`, the nginx images and the image families embed the shell). They
sit in the shared cache beside the standard entries and never replace them.
The published program view (`local-binaries/source-only-v1/`) records those
keys and the extended graph authority. The image itself records the
additions in its metadata, `optionalPackages: {schema: 1, packages: [...]}`,
and an image derived from it inherits that record, so an extended image
cannot pass for a standard one. The standard shell's metadata is unchanged.

The shell's [eager-content budget](#image-eager-content-budgets) still
limits an extended image's eager bytes and files: an optional package is a
lazy archive and adds none. Its path catalog must be present at boot, though,
so it adds compressed bytes. The compressed ceiling stays the standard
shell's; an extended image that exceeds it reports by how much instead of
failing (`check_budget` in `tools/xtask/src/vfs_image_build/shell.rs`).

A build without the flags (including `./run.sh test` and a later plain
`./run.sh browser`) publishes the standard shell again, from the cache when
it is current. To keep serving an extended shell, pass the same flags to
`./run.sh browser`.

To add an optional package: build its lazy ZIP as a package, list it in
`registry_non_roots` in `packages/sets/local-supported.toml`, add an entry
(and group membership, if any) to `optional-packages.json`, and check it in a
partial shell and a full extended build on Node and in the browser.

## Atomic cache install

A source build stages into hidden siblings of the final cache path --
`.<generation>.work-<pid>-<n>/` for the recipe's work tree and
`.<generation>.build-stage-<pid>-<n>/` for its output -- never into the
final path. On success the resolver publishes the output with an atomic,
non-replacing `rename(2)`. Readers in other worktrees either see the full
previous version of the cache entry or the full new one — never a partial
write.

If two builds of the same cache key still race, the first `rename` wins.
The second discards its own staging directory and keeps the winner,
whether it sees the canonical path before renaming or its own `rename`
is refused because the winner landed in between (`ENOTEMPTY` or
`EEXIST`). Identical inputs yield identical outputs, so keeping either
copy is correct. Current builds do not race this way (next section); the
rule covers builds by code older than the per-key lock.

This race rule covers creation of a previously absent cache key. Maintenance
that deliberately removes an existing key—force-source rebuild or stale-cache
repair—uses the resolver's existing no-concurrent-same-package assumption.
Consumers must not retain or read canonical member paths concurrently with
that maintenance because the directory can be absent and then recreated under
the same pathname. Live mirror publication remains atomic; this boundary is
about maintenance of the backing cache itself. Garbage collection is the one
maintenance path that removes keys other checkouts may use, so it does not
rely on that assumption; it excludes running builds with a lock (below).

A crashed build (process killed mid-script) leaves its `.work-<pid>-<n>` and
`.build-stage-<pid>-<n>` directories behind. The next resolve of the same key
stages under a new pid, so the leftovers never conflict; `cache-gc` removes
them once their pid is gone and they are a day old.

### Concurrent builds of one cache key

Every checkout on the machine shares the cache, so several worktrees running
`./run.sh prepare-browser`, `setup` or `local-build` at once can all miss the
same key. Without coordination each would compile it in its own staging
directory, and all but the first to publish would throw their work away. For
a package like clang that is hours of compile time and several GiB of disk
per extra build.

A build therefore holds an exclusive `flock(2)` on the key's lock file,
`.<generation>.kandelo-build-lock` beside the cache entry, from just before
it compiles until after it publishes. This applies to every path that
compiles into the cache: `local-build` and `bootstrap` nodes, and
`build-deps resolve` and the packages it builds on the way. On a miss the
resolver takes the lock and then checks the cache again. A build that finds
the key locked prints one line, such as

```text
clang@23.1.3: waiting for another build of cache key clang-23.1.3-rev7-wasm32-abi56-<key> to finish (lock …)
```

and blocks until the holder finishes. If the holder published, the waiter
reuses the entry and reports it as cached; if the holder failed, the waiter
builds it.

The wait has no timeout. The kernel releases a `flock` when its holder's
descriptor closes, including when the holder crashes or is killed, so a
dead builder never blocks the others. The descriptor is close-on-exec, so a
build script's children cannot keep a crashed builder's key locked. Cache
hits take no key lock. A build takes the cache's shared garbage-collection
lock before any key lock, and collection never waits for its own lock, so
the two locks cannot deadlock.

Lock files are empty and stay beside their generation. Once the generation
is gone and the lock file is at least a day old, `cache-gc` may move it to
its trash, but only after taking the lock itself without waiting. A builder
checks after locking that the path still names the file it locked, and
locks the path again if collection moved it, so two builds never hold
different lock files for one key.

## Cache garbage collection

The SourceOnly cache is content-addressed: a generation directory
`compiled/{libs,programs}/<name>-<version>-rev<N>-<arch>-abi<ABI>-<cache key>/` is
never modified once published, and any change to a package's inputs
produces a new generation under a new key instead of replacing the old
one. Because the cache is shared by every checkout on the machine (see
[`packages-and-builds.md`](agent-guidance/packages-and-builds.md)), no
single checkout can tell whether an old generation is still used
somewhere else. `xtask clean` therefore removes only the key its own
checkout resolves to, and without collection the cache only grows.

`xtask cache-gc` (`./run.sh cache-gc`) collects what the cache itself can
show is unused. It normally scans the SourceOnly compiled cache at
`~/.cache/kandelo/source-only/source-only-v1/compiled`. With `--below-abi N`
or `--above-abi N`, it also scans the ordinary resolver cache
(`~/.cache/kandelo/libs` and `programs`, or the root selected by
`WASM_POSIX_BINARY_CACHE_ROOT` / `XDG_CACHE_HOME`). The report gives totals
for each cache and a combined total; the ordinary cache was previously
omitted entirely.

`--source-cache-root PATH` or `KANDELO_SOURCE_CACHE_ROOT` limits the command
to that SourceOnly cache. To include an ordinary cache alongside an isolated
SourceOnly cache, pass `--binary-cache-root PATH` explicitly. Both command
line paths must be absolute; `--binary-cache-root` requires `--below-abi`
or `--above-abi`.
The ordinary cache's generations have no reliable last-use tracking or
checkout root registry, so only the explicit ABI rule can evict them:
`--max-age-days` and `--max-size` do not evict its generations. SourceOnly
age/size collection and automatic collection retain their existing scope.

| Entry | Removed when |
| ----- | ------------ |
| Generation directory (plus its receipt, provenance, and last-used sidecars) | No live checkout root names its cache key **and** it has not been used for `--max-age-days` (default 14). |
| Generation, under `--below-abi N` | Built for a kernel ABI below `N`, no live checkout root names its key, and not used within the last day. Applies at any age. A generation named without an ABI predates the `abi<ABI>` name segment and counts as ABI 46 or older, so it is collected only when `N` is above 46. |
| Generation, under `--above-abi N` | Built for a named kernel ABI strictly greater than `N`, no live checkout root names its key, and not used within the last day. Applies to both compiled cache layouts. Never infers a match for unnamed generations or ABI-independent sources. |
| Generation, under `--max-size SIZE` | After the age pass, still over the budget: least recently used first, never a root-protected one, never one used within the last day. `SIZE` is bytes or `K`/`M`/`G`/`T` (binary multiples). |
| `.work-<pid>-*`, `.build-stage-<pid>-*`, `.git-inputs-<pid>-*`, `.source-only-dispose-<pid>-*`, `.kandelo-receipt-tmp-<pid>` | The owning pid is not running and the entry is at least a day old. |
| `.tmp-<label>-archive-<pid>-<counter>` incomplete archive download | The owning pid is not running and the entry is at least a day old. Collected in either scanned cache. |
| Receipt/provenance/last-used sidecar whose generation directory is gone | At least a day old. |
| `.<generation>.kandelo-build-lock` per-key build lock | Its generation is gone (or collected in the same pass), the file is at least a day old, and no build holds the lock. |
| `.<key>.kandelo-rebuild-mismatch.*.json` diagnostic | No generation with that key remains and the file is older than the age limit. |
| Root record whose checkout or projection is gone | Always (it protects nothing). |

Anything else in the cache is left alone and counted as unrecognized.

**Last use.** Every SourceOnly cache hit, dependency admission, and store
refreshes an empty `.<generation>.kandelo-last-used` stamp beside the
receipt. The stamp is rewritten only when it is more than an hour old, so a
build that reuses hundreds of generations does not write hundreds of files
each run. A generation without a stamp — every generation written before
this mechanism existed — is dated by the newest of its directory and
receipt mtimes.

**ABI.** A program built for one kernel ABI cannot run on a kernel of
another (the host compares the module's `__abi_version` export with the
kernel's), so after an ABI bump every older generation is dead weight for
any checkout that has moved past it. Every library and program cache key
commits to one ABI, and the generation's name carries it
(`...-abi<ABI>-<key>`), so `--below-abi N` selects generations by name
without opening them. Generations named before the segment existed were
written by older code, so they were built for ABI 46 (the ABI current when
names gained the segment) or older: `--below-abi 47` and above collect them
like any old-ABI generation, and a lower floor leaves them to the age rule,
which removes them once they go unused because no current build reads
them in SourceOnly. Historical generation names with eight-character cache
key suffixes are recognized too; a live full key protects any matching
short-key prefix. Live roots and the one-day
recent-use floor still protect an old-ABI generation: a checkout that has
not rebuilt since the bump is still using it. Source generations serve
every ABI, carry none in their names, and are never collected by this
rule. The report also shows the allocated size of below-floor generations
kept by roots and by recent use, so retained old ABIs are distinguishable
from entries the collector missed. An ABI floor supplements SourceOnly's
age rule; it does not restrict age collection to old ABIs.

An upper ABI bound supports retiring abandoned development versions after
consolidating a branch onto one ABI. For example, after consolidating onto
ABI 54:

```bash
./run.sh cache-gc --above-abi 54          # Dry run
./run.sh cache-gc --above-abi 54 --apply  # Collect eligible ABI 55+ entries
```

Both ABI options use strict comparison: entries at the threshold do not
match it. When both are supplied, they select the union below the lower
threshold or above the upper threshold. They supplement the existing
SourceOnly age/size rules; they do not restrict age collection to the
selected ABIs. Unnamed legacy generations never match `--above-abi`,
because their exact ABI is unknown. Live roots, the one-day recent-use
floor and build locks still protect higher-ABI entries, and the report
shows their retained bytes separately. Automatic GC does not set ABI
bounds. Dry runs inspect both caches by default when an ABI bound is
present; explicit SourceOnly isolation retains its existing scope.

**Live roots.** When a local build publishes its projection, it records the
cache keys that projection depends on (programs, the kernel, and the
libraries under them) in `<cache root>/roots/<sha256 of the output root>.json`,
replacing the checkout's previous record. The protected set also includes
every key the output root's current `source-only-program-projection-v1.json`
names. A record is dead, and removed, once its checkout directory or that
projection file no longer exists. Roots are recorded per checkout, not
discovered: a checkout running code older than this mechanism registers no
root and refreshes no stamps, so until every checkout on the machine has
built with current code, age is the only protection its generations have.

**Running builds.** `local-build` (for the whole run, including every node
child), `build-deps resolve` under the SourceOnly policy, and `xtask clean`
hold a shared `flock(2)` on `<cache root>/.kandelo-cache-gc.lock`. An
applying collection takes that lock exclusively without waiting and skips
with a message if any build holds it, so a generation a running build has
admitted cannot disappear under it. While holding the lock it re-plans,
then renames every entry it removes into
`<cache root>/.kandelo-cache-gc-trash/<pid>-<n>/`; it deletes the trash
after releasing the lock, so a long delete never blocks builds. A build that
starts while a collection holds the lock waits for it. Ordinary Rust resolver
builds also hold their cache's shared lock. Ordinary cache consumers without
locking or last-use tracking, and builds run by code older than this mechanism
take no lock; the one-day floor on debris and orphaned sidecars exists for
them. A build that compiles a key also holds that key's lock (see
[Concurrent builds of one cache key](#concurrent-builds-of-one-cache-key)),
always after the shared cache lock. An ordinary generation's recent-use floor uses its directory and
sidecar mtimes; it cannot account for unrecorded reads by older checkouts.
Choose the ABI floor for checkouts you have moved past.

**Dry run by default.** Without `--apply`, `cache-gc` takes no lock and
changes nothing; it prints each entry it would remove, why, its size, and
totals, including how many generations are protected by a root versus kept
only because they are recent, and, under `--below-abi`, how many old-ABI
generations were kept and how many were named without an ABI.

**Automatic collection.** After a successful local build the engine runs
the same collection with `--apply`, a 30-day age limit, and no size budget,
at most once per 24 hours per cache (`<cache root>/.kandelo-cache-gc-auto-stamp`).
It logs what it removed to stderr, never fails the build, and skips while
another build holds the cache. Set `KANDELO_CACHE_GC_AUTO=0` (also `false`,
`no`, `off`) to disable it; `scripts/dev-shell.sh` passes this variable and
`KANDELO_SOURCE_CACHE_ROOT` through its clean environment.

**Source archives are not collected.** `source-archives/sha256/` holds
verified upstream source tarballs keyed by their SHA-256. They are small
next to compiled generations (about 1.3 GiB when the compiled cache was 240
GB), nothing records which of them a generation or checkout used, and
deleting one turns the next build into a network fetch that can fail when
an upstream mirror moves. They stay until removed by hand.

## Registry search path

By default the resolver looks in `<repo>/packages/registry/`. Override:

```bash
WASM_POSIX_DEPS_REGISTRY="./packages/registry:~/my-wasm-packages" \
    cargo xtask build-deps sha vim
```

Colon-separated. First hit wins — later entries have lower priority,
like `$PATH`. This is how third parties bring their own packages
without patching the repo: they drop a `<lib>/package.toml` into their
own directory tree, generate that root's `program-packages.json`, and prepend
it to the registry path. Builds and artifact lookup use the same exact roots
and first-hit package selection.

Generate the external root's index against `external:main`. That complete top
index includes external programs and every selected lower program, each with
the exact combined first-hit cache key and dependency closure. An identical
higher-priority shadow leaves identities unchanged. A changed direct or
transitive dependency rekeys only the affected programs; those programs are
rebuilt from source under the new key instead of reusing main-only bytes.
Consumers do not synthesize or merge policy: they verify the complete top
projection. If the external root is absent, the main root's committed
suffix-context index becomes authoritative again.

The first external package source using this pattern is
[`brandonpayton/kandelo-software`](https://github.com/brandonpayton/kandelo-software):
it keeps package recipes under `packages/<name>/` that are overlaid into a
Kandelo checkout and source-built locally through the same resolver. See
[docs/package-sources.md](package-sources.md) for the package-source layout.

External package sources supply recipes, not prebuilt binaries; their
packages are source-built and cached locally like first-party recipes.

## Source-kind manifests

The system supports `kind = "source"` for declaring source trees that
consumers vendor or sub-build but that we do **not** publish as
standalone library or program artifacts. Typical cases:

- **PCRE2 inside MariaDB** — MariaDB's CMake expects to compile
  PCRE2 against its own internal headers and link statically into
  `mariadbd`. The PCRE2 sources are unpacked once into a shared
  cache and reused across MariaDB rebuilds.
- **PHP extensions** — extensions live in PHP's source tree and
  link into the PHP build, not as separate libs.
- **Erlang vendored code** — OTP ships several third-party libs
  inside its own tarball; they are arch-agnostic at the source
  level.

Source manifests are arch-agnostic and ABI-agnostic — they describe
unpacked source trees, not built artifacts.

**Schema fields**

Required:

- `kind = "source"`
- `name`, `version`
- `[source].url`, `[source].sha256`
- `[source].provider` for checked-in local-supported manifests (`archive` for
  fetched source archives)
- `[license].spdx`

Optional:

- `depends_on` — same syntax as library/program manifests.
- `[build].script_path` — see "Override" below.
- `[[host_tools]]` — see the Host-tool requirements section below.

(`[[fictions]]` is program-only; see "Declared fictions".)

Rejected at parse time (the parser surfaces a clear error):

- `[outputs]` and `[[outputs]]` — sources have no built-artifact
  layout.
- `[binary]` and `[compatibility]` — these blocks belonged to the
  removed remote binary channel and are no longer accepted anywhere.

**Default fetch+extract behavior**

When `[build].script_path` is absent, the resolver fetches `source.url`,
verifies `source.sha256`, and extracts in-place. Format detection
is by URL extension: `.tar.gz` / `.tgz` / `.crate`, `.tar.xz` / `.txz`,
`.tar.bz2` / `.tbz2` / `.tbz`, `.tar.zst` / `.tzst`, `.zip`, and
plain `.tar`. Unrecognized extensions fail loudly rather than
guessing.

If the archive contains a single top-level directory (the
`pcre2-10.42/` shape), that wrapper is stripped — the cache
directory's contents are the contents of that single top-level
directory. Multi-top-level archives are kept as-is.

**Override `[build].script_path`**

When the default extract is not enough (patches, code generation,
in-tree configure), declare a script. The contract is the same as
library and program builds: the script reads the same
`WASM_POSIX_DEP_*` environment variables, installs into
`$WASM_POSIX_DEP_OUT_DIR`, and the resolver fails the build if
`OUT_DIR` is empty after the script returns.

**Cache layout**

```
<cache_root>/sources/<name>-<version>-rev<N>-<cache-key-sha>/
```

`<cache-key-sha>` is the complete 64-character SHA-256. No `<arch>` segment —
sources are arch-agnostic by definition.
That is the visible difference from the `libs/` and `programs/`
cache trees.

**Direct-dep env var: `_SRC_DIR`**

A consumer (lib, program, or another source) listing a source-kind
manifest in `depends_on` gets `WASM_POSIX_DEP_<NAME>_SRC_DIR`
exported into its build script. The `_SRC_DIR` suffix (vs `_DIR`
for library/program deps) is the contract: scripts pointing at a
source dep know they receive an unpacked source tree, not a
built-artifact prefix.

See decisions 9 (kind discriminator) and 12 (default fetch+extract)
in `docs/plans/2026-04-22-deps-management-v2-design.md`.

## Host-tool requirements

A manifest can declare host-side prerequisites — `cmake`,
`make`, `patch`, `autoconf`, etc. — inline. The resolver probes
each one before invoking the build script, so a missing or
too-old tool fails up front with a platform-keyed install hint
rather than mid-build with a cryptic shell error.

The manifest declares executable prerequisites; the source recipe still owns
any project-local dependency tree used by those executables. For example, a
recipe that runs a JavaScript tool from a committed `package-lock.json` must
install and verify that locked tree in its normal build path, below the
resolver-owned build output or scratch tree rather than in the shared source
checkout. Do not provision it only in selected CI callers: archive validation
can reject a same-run or published artifact and fall through to the source
recipe from any local, direct-dependency, transitive-dependency, or concurrent
resolve.

**Inline declaration**

`[[host_tools]]` is an array-of-tables on the consumer manifest
(library, program, or source):

```toml
[[host_tools]]
name = "cmake"
version_constraint = ">=3.20"

[host_tools.probe]
args = ["--version"]
version_regex = '(\d+\.\d+(?:\.\d+)?)'

[host_tools.install_hints]
darwin = "brew install cmake"
linux = "apt install cmake (or your distro's equivalent)"
```

Per-entry fields:

- **`name`** (required) — executable name resolved against `PATH`.
- **`version_constraint`** (required) — see syntax below.
- **`probe`** (optional) — overrides the defaults below.
- **`install_hints`** (optional) — platform-keyed help strings,
  printed verbatim when the probe fails.

**Probe defaults**

If `probe` is omitted, the resolver uses:

- `args = ["--version"]`
- `version_regex = (\d+\.\d+(?:\.\d+)?)`

It runs `<name> <args...>`, captures combined stdout+stderr (some
tools print their version to stderr), matches against
`version_regex`, and parses capture group 1 as a numeric version
(`major.minor` or `major.minor.patch`).

**Version-constraint syntax**

Only `>=X.Y` and `>=X.Y.Z` are accepted. The parser rejects
anything else at manifest-load time:

- Other operators (`>`, `<`, `==`, `^`, `~`).
- Compound constraints (`>=3.20,<4.0`).
- Prerelease or build-metadata suffixes (`>=3.20.0-rc1`,
  `>=3.20.0+build5`).

Comparison is **numeric**, not lexicographic — `3.20` is greater
than `3.9`, never less.

**`install_hints` platform keys**

Use unix-style names. `darwin` matches `uname -s` on macOS;
`linux`, `windows`, and `freebsd` are the other recognised keys.
The resolver maps Rust's `target_os = "macos"` to the user-facing
key `darwin` so manifest authors don't have to think about
Rust-specific naming.

**Cache-key impact**

Declared host-tool minimum versions and probes contribute to a buildable
package's cache identity. Changing either changes the consumer's cache
key; no revision bump is needed merely to invalidate that metadata change.
Install hints and the installed host tool's probed version are not part of
the key. If a tool change affects build output without changing another
keyed input, bump the consumer's `revision`.

**`xtask build-deps check`**

The `check` subcommand lints cross-consumer consistency: if two
manifests declare the same host-tool `name` with different
`version_constraint` or different `probe` settings, `check`
reports it. The intent is to keep the project's host-toolchain
floor coherent — one project-wide minimum per tool — without
forcing a single shared declaration file.

When adding a consumer, reuse the existing minimum and probe for each
shared tool. If upstream needs a higher minimum, raise every consumer of
that tool to the highest required minimum; do not lower another package's
requirement to silence the check. Confirm the repository dev shell
provides that version, regenerate any existing program index in its
registry context, then run `cargo xtask build-deps check`.

See decisions 10 (cache-key impact) and 11 (probe + install hint
contract) in `docs/plans/2026-04-22-deps-management-v2-design.md`.

## Declared fictions

A **fiction** is behaviour Kandelo reports as provided without providing it,
for software that cannot run on the truthful answer. Fictions are never the
default: a program gets the truthful behaviour unless its package declares
the fiction. The design and review rules are in
[the design record](plans/2026-11-17-declared-fictions-design.md).

The registry is `sdk/fictions/<name>.toml`. Each entry states what is faked,
how that differs from POSIX, the risks, the intents a declaration may and may
not use it for, the truthful alternative, and the configuration schema.
Today there is one fiction, `mprotect` (below).

A program package declares a fiction with a reason and a configuration:

```toml
[[fictions]]
name = "mprotect"
reason = "cont.c fiber stack guard pages (one 64 KiB PROT_NONE page per fiber stack); GC compaction is compiled out"
config = { prot_none = "accept-unenforced", prot_none_max = 65536 }
```

- Only `kind = "program"` manifests may declare fictions: a fiction changes
  what an executable link produces. A program declares the fictions the code
  it links needs, including code from library packages.
- `reason` is required. It names the caller and what the fiction is used for,
  and a reviewer checks it against the registry's allowed and forbidden
  intents. It is free text and not part of the cache key.
- `config` is required and must depart from the truthful default; keys and
  values are checked against the registry when the package builds. A config
  change is part of the cache key.
- The build sets `KANDELO_FICTIONS` for the recipe, so every SDK link in the
  build applies the declaration without recipe edits. A package that declares
  none has the variable removed.
- `program-packages.json` reports each package's declarations (`name`,
  `reason`, `selection`).

Outside a package build, select a fiction by hand with the same syntax:

```sh
wasm32posix-cc app.c -o app.wasm \
    --kandelo-fiction=mprotect:prot_none=accept-unenforced,prot_none_max=65536
KANDELO_FICTIONS='mprotect:read_only=accept-unenforced' make
```

The driver validates every selection (unknown names, keys or values, and a
selection equal to the truthful default, are errors) and applies it to
executable links only. For each fiction a program actually links, the program
carries a line with the full selection in its `kandelo.fictions` custom
section; a program that never calls the faked interface carries nothing. The
section survives the post-link wasm-opt, fork instrumentation and install.

### The `mprotect` fiction

WebAssembly memory has no page protection. With only `-lkandelo-mprotect`, a
request that keeps read and write access succeeds and anything else is
`ENOTSUP` (see `docs/posix-status.md`). The fiction makes chosen classes of
restrictive request report success without effect:

| Key | Values | Meaning |
|---|---|---|
| `prot_none` | `enotsup` (default), `accept-unenforced` | requests without `PROT_READ` (`PROT_NONE`, write-only, exec-only) |
| `prot_none_max` | bytes, `0` (default) = no limit | larger `prot_none` requests stay `ENOTSUP` |
| `read_only` | `enotsup` (default), `accept-unenforced` | requests with `PROT_READ` but not `PROT_WRITE` |
| `read_only_max` | bytes, `0` (default) = no limit | larger `read_only` requests stay `ENOTSUP` |

Lengths are compared after rounding the request out to 64 KiB pages. The
driver links the declared `mprotect()` in place of the library's truthful
one, even when the link names `-lkandelo-mprotect` itself. An accepted
request still reaches the kernel, which validates it and logs the first one
of each process image to `/dev/kmsg` (`pid N mprotect(addr, len, PROT_NONE)
succeeded but is not enforced: ...`).

Declarations in the registry:

| Package | Config | Caller |
|---|---|---|
| ruby | `prot_none = "accept-unenforced"`, `prot_none_max = 65536` | `cont.c` fiber stack guard pages; fibers run on the SDK continuation provider. GC compaction, whose read barrier would need real protection and uses requests of the same size, is compiled out (`GC.compact` raises `NotImplementedError`). See `packages/registry/ruby/README.md`. |
| quickshell | `prot_none = "accept-unenforced"` | Qt QML's V4 `OSAllocator::decommit` makes released JS heap pages `PROT_NONE` after `MADV_DONTNEED` and crashes if that fails. Its executable-memory probe (`PROT_READ\|PROT_EXEC`) stays `ENOTSUP`, which keeps the QML JIT off. |
| file | `read_only = "accept-unenforced"` | libmagic's `apprentice_map` seals a loaded compiled magic database (`.mgc`) with `PROT_READ` as hardening and refuses the database if that fails. Nothing writes the map afterwards. Text databases, such as the shipped `/usr/share/misc/magic`, never reach the call. |

Packages whose `mprotect` callers only widen access link `-lkandelo-mprotect`
and declare nothing. PHP links it too, for OPcache. Its fibers need no fiction:
Kandelo's fiber backend for Zend allocates fiber stacks without a guard page.

A library package cannot declare a fiction, so a library's `mprotect` callers
reach its consumers one of three ways:

- **Compiled out.** OpenSSL is built `no-secure-memory`: its secure heap,
  whose arena has `PROT_NONE` guard pages, reports itself unavailable and the
  secure allocators use the ordinary heap (`packages/registry/openssl/README.md`).
- **Truthful library in the link interface.** Qt6Core (`qresource.cpp`, makes
  a remapped resource writable) and Qt6Qml (V4 heap commit) list
  `kandelo-mprotect` as a private library, which a static Qt exports in its
  CMake link interface, so every consumer links it without naming it.
- **Declared by each program.** Qt6Qml's V4 `decommit()` also asks for
  `PROT_NONE` and crashes when refused. Every program that links Qt6Qml
  declares the fiction for it, as quickshell does; one that does not still
  links (through the truthful library above) and crashes at its first heap
  decommit.

SpiderMonkey links `-lkandelo-mprotect` for `ArrayBuffer` and Wasm buffer
commits; its read-only and `PROT_NONE` callers are DEBUG-only GC checks or
JIT code paths, neither of which its release, JIT-less build runs.

## Packages that are not real upstream builds yet

Packages should be real upstream software built through the normal platform
path: a fetched, sha256-pinned upstream archive, upstream's own build system,
and patches only at documented compatibility boundaries. When a package falls
short of that, the gap has to stay visible until someone closes it; it must
not quietly become the permanent design. This register lists every package
in the Wayland and desktop stack that currently falls short, what it is
instead, and what closing the gap takes. Each row is a follow-up, not an
accepted end state. Remove a row only when the package is replaced by the
real upstream build or the patch is dropped.

The register covers the packages added with the Wayland compositor (PR #948)
and the desktop stack on top of it (PR #1438). It does not yet audit older
packages.

### Hand-written stand-ins (replace with the real upstream library)

These carry an upstream library's name and API, but the code is Kandelo's.
`libffi` has a placeholder `[source]` in `package.toml` (`example.invalid`,
zero sha256) because it fetches no upstream archive.

| Package | What it is today | Why it exists | Follow-up |
|---|---|---|---|
| `libffi` | Kandelo's own implementation of the libffi API (`packages/registry/libffi/src/ffi_core.c` plus the dispatch tables `gen-dispatch.sh` generates): one `call_indirect` case per call shape and per closure class. It is not upstream libffi. | libwayland, glib and the GTK stack need `ffi_call` and closures, and upstream libffi's wasm32 port targets Emscripten's JavaScript glue, which Kandelo does not use. | Port upstream libffi for Kandelo's wasm target and drop this implementation. |
| `libwayland-egl` (shipped by `libwayland`) | `libc/glue/libwayland-egl.c`: the `wl_egl_window` API plus the buffer allocation and present logic that Mesa's EGL Wayland platform owns on Linux. It sits on the sysroot's `libEGL`/`libGLESv2`/`libgbm` stubs, which forward GL to the host's WebGL2 (see "Sysroot libraries are not packages"). | There is no Mesa on Kandelo; SDL2's Wayland backend and other GL clients need a `wl_egl_window`. | Tied to the GL stack: a real EGL with dmabuf import (the GL section of the real-Hyprland inventory) would let upstream libwayland-egl and a real EGL Wayland platform replace it. |

The in-tree libffi call dispatcher emits mixed signatures with at most two
non-i32 arguments through arity nine and all-i32 calls through arity 22.
Its full scalar-record family contains nine word fields, an adjacent
f32/f64 pair (either order), six more word fields and an i64 pair, with
leading or trailing context/data/sret words through arity 22. These are
static call-shape families, not caller-specific marshallers. Existing
small-arity dispatcher functions retain their generated source unchanged. The
closure trampoline families remain separately bounded by
`packages/registry/libffi/gen-dispatch.sh`. Dispatch stays partitioned by
return class and arity; adding a family must retain the Wasm function-body
size guard and run the scalar matrix on Node and real browser engines.


### Real upstream source, hand-rolled build (use upstream's build system)

These packages fetch real, sha256-pinned upstream archives, but their build
scripts skip upstream's meson build. They compile a hand-picked list of
source files, and most supply a hand-written `config.h` and generate by hand
the files meson would generate:

`libwayland`, `libdrm`, `glib`, `atk`, `basu`, `fcft`, `foot`, `mako`,
`gtk-layer-shell`, `waybar`, `harfbuzz` (its single-file amalgamation),
`utf8proc` and `tllist` (header-only).
`hyprland-protocols` is data only — its meson build installs XML and
writes a `.pc` — and its script reproduces that install without meson.

The dev shell has meson and the SDK has a meson cross file, so nothing in the
platform requires these hand-rolled builds. The hand-written answers can drift
from what the sysroot actually provides, and a source list copied from
`meson.build` can silently miss a file or an option that a later upstream
release adds.

Follow-up: build these packages with upstream meson and the SDK cross file
(`sdk/meson/wasm32posix.ini`), as `libxkbcommon`, `libevdev`, `libinput`,
`pixman`, `wayland-protocols` and the wlroots stack are, so their feature
probes run against the real target. Probes that still misreport are SDK or
libc defects to fix, not answers to hard-code.

### Packages built as if the target were Linux

`qtbase`, `qtdeclarative`, `qtshadertools`, `quickshell`, `qtgallery` and
`basu` compile with `-D__linux__` (the Qt packages also with `-DQT_LINUXBASE`).
Qt's `qsystemdetection.h` has no branch for this target and refuses to build
without a known OS. Kandelo is not a Linux target, and the SDK deliberately
does not define `__linux__`: every Linux-only code path the define enables is
a claim the platform may not honour. Two qtbase patches and one qtdeclarative
patch below exist only to turn such paths back off.

Follow-up: give Qt a platform definition for Kandelo (a generic-Unix
`Q_OS_*` branch that can go upstream) and drop the define; do the same for
basu.

### Patches

Every patch below is applied to real upstream source. They are grouped by
the boundary they sit at, because that decides who owns the fix.

The former foot, mako, GTK and Qt `wl_shm` DRM-pool patches have been
retired. wlcompositor maps ordinary pool fds with `MAP_SHARED`; the four
clients use their upstream shared-memory allocation paths. The Node smokes,
browser desktop specs and before/after measurements of that change are
recorded in `docs/graphics/compatibility-v1.md`.

**Kandelo platform gaps.** These work around something the platform should
provide. The fix belongs in the kernel, libc or host, and the patch should be
dropped once it lands.

| Package | Patch | Gap | Follow-up |
|---|---|---|---|
| `foot` | `patches/0002-serial-font-loading.patch`: load fonts one at a time. | Concurrent `FcFontMatch` calls race under Kandelo's thread model. Not root-caused. | Find the cause in the kernel or runtime; drop the patch. |
| `libevdev`, `libinput` | `libevdev/patches/0001-linux-uapi-headers-off-linux-and-freebsd.patch`, `libinput/patches/0002-linux-uapi-headers-off-linux-and-freebsd.patch`: on a platform that is neither Linux nor FreeBSD, include the bundled Linux UAPI `<linux/input.h>` and `<linux/uinput.h>`. | The sysroot's `<linux/input.h>` lacks `input_event_sec`/`input_event_usec`, and there is no `<linux/types.h>` or `<linux/uinput.h>`, so both packages compile against their own bundled copies. | Add the missing UAPI headers to `libc/musl-overlay/include/linux/` and drop both patches. |
| `libinput` | `patches/0001-quirks-empty-dmi-identity-without-dmi.patch`: report the empty DMI identity (`"dmi:"`) when the platform has no DMI source, so the identity-independent quirks still load. | Kandelo exposes no SMBIOS/DMI or devicetree firmware identity. | Expose a machine identity (for example `/sys/class/dmi/id/modalias`) and drop the patch, or send the platform-neutral change upstream. |
| `qtdeclarative` | `src/qv4-stack-bounds-on-wasm.patch`: report the stack bounds from the linker's `__stack_low`/`__stack_high`. | With `__linux__` defined, QV4 reads `/proc/self/maps` (absent) and `pthread_getattr_np`, whose musl implementation probes with `mremap`, which the kernel does not implement. | Implement `mremap` (or make musl's probe truthful on this target); the patch then reduces to the missing `/proc/self/maps`. |
| `qtbase` | `src/qmutex-honour-qt-linuxbase.patch`, `src/forkfd-generic-on-wasm.patch`: use Qt's generic mutex and `forkfd` paths instead of the Linux futex and `clone`/pidfd ones. | Follows from building as Linux (above) on a kernel without those Linux interfaces. The qmutex change is a real upstream inconsistency and can be sent upstream. | Drop with the `__linux__` define. |

**WebAssembly boundaries.** These are properties of WebAssembly or of browsers,
not Kandelo defects. They stay until the engine or the upstream code changes.

| Package | Patch | Boundary |
|---|---|---|
| `glib`, `atk`, `cairo`, `pango`, `gtk3`, `mako` | `glib/src/wasm-callback-signatures.patch`, `wasm-callback-arity.patch` in `atk`, `cairo`, `pango` and `gtk3`, `mako/patches/0003-typed-listener-noops.patch`: give every callback the exact signature it is called with. | `call_indirect` checks the function's type, so C code that calls a function through a pointer of a different type (a `GFunc` cast from a one-argument function, a shared zero-argument no-op) traps instead of working by accident. |
| `mako`, `quickshell` | `mako/patches/0002-rename-parse-boolean.patch`, `quickshell/src/no-wl-proxy-interpose-on-wasm.patch`. | A fully static link has one symbol namespace and no `dlsym(RTLD_NEXT)`: mako's `parse_boolean` collides with basu's, and Quickshell cannot interpose on libwayland. |
| `qtbase`, `quickshell` | `qtbase/src/wayland-fd-notifier-on-wasm.patch`, `qtbase/src/dbus-manager-on-thread-on-wasm.patch`, `quickshell/src/on-thread-logger-on-wasm.patch`, `quickshell/src/one-generation-reload-on-wasm.patch`: do on the main thread what upstream does on helper threads (the Wayland reader threads, QtDBus's connection-manager thread, Quickshell's logger), and free the old QML engine before building its replacement. | Each guest thread is a Web Worker: Chromium compiles the whole program module again per worker, and Firefox's fixed per-process code region cannot hold a second copy of a Qt client at all (see [browser-support.md](browser-support.md#quickshell-qml-limits)). |

**Target recognition and upstream defects.**

Harper also exposed two shared Kandelo build gaps, fixed outside its recipe:
the Rust helper now excludes its private dependency directory roots from
existing Cargo workspaces, and the Rust sysroot retains LLVM bitcode so
upstream LTO profiles can link against its prebuilt standard library. Harper
does not carry application-manifest patches for either issue.

Burn's no-std ndarray backend generates a tensor RNG seed at compile time.
The Harper recipe sets its dependency's documented `CONST_RANDOM_SEED` build
option to the verified upstream source hash, so independent builds retain
the same compiled constants. Runtime OS entropy is unaffected.

Under LLVM 21, Harper's Git commit grammar needed a patch that skipped LLVM's
costly irreducibility analysis. LLVM 23 fixed the analysis and removed the
option, so the grammar now compiles through the normal pass; the evidence is
kept in
[the retired compiler reachability-cost entry](../tests/runtime-workarounds/LLVM-WASM-CFG-REACHABILITY-COST/entry.md).

| Package | Patch | Reason | Follow-up |
|---|---|---|---|
| `harper` | `patches/chrono-0.4.45.patch`, `cubecl-common-0.8.1.patch`, `dirs-7.0.0.patch`, `getrandom-0.3.4.patch`, `getrandom-0.4.3.patch`, `mio-1.2.4.patch`, `tokio-1.53.3.patch`, `socket2-0.6.5.patch`, `parking_lot_core-0.9.12.patch`, `open-5.4.4.patch`. | Recognize Unix Wasm and Kandelo's existing libc interfaces: time, XDG directories, entropy, native future execution, threads, files, sockets, epoll/eventfd, peer credentials, and musl layouts. `open` selects guest Unix launcher commands; no opener is bundled, and an absent launcher remains an I/O failure. | Upstream target-recognition changes and the musl field-initialization fix; retain the actual Unix APIs rather than replacing them with browser stubs. |
| `json-c` | `patches/0001-free-containers-outside-assert.patch`: evaluate final container deletion outside `assert`. | json-c 0.19 release builds define `NDEBUG`, removing a required freeing call. A native reproduction retains 200 objects after 100 nested releases; the patch retains zero. | Upstream the correction; remove it when the packaged release includes it. See `packages/registry/json-c/README.md`. |
| `vim` | `patches/0001-clamp-expired-input-check.patch`: clamp an expired calculated input timeout to zero before the first availability check. | Upstream `inchar_loop()` subtracts elapsed time from a zero/finite timeout, then passes a negative result to a helper that means "wait indefinitely". Slow or preempted execution stalls startup and insert-mode redraw until another key arrives. Clock and POSIX select behavior are correct; this is an upstream timing defect. | Send upstream; drop the patch when the pinned release includes the correction. |
| `sdl2` | `patches/0001-recognize-kandelo-as-unix.patch`: `configure` accepts `wasm32-*-none` as a Unix target. `patches/0002-kmsdrm-display-dpi-from-connector.patch`: the KMSDRM backend answers `SDL_GetDisplayDPI` from the connector's physical size. | SDL's `configure` has a fixed list of host triples. SDL2's KMSDRM backend has no DPI query, unlike its X11 and Wayland backends, so a fullscreen client that scales by DPI (ScummVM) stayed at 1x. | Both are upstreamable: generic-Unix detection, and a missing backend feature that is not Kandelo-specific. |
| `scummvm` | `patches/0001-kandelo-host-triple.patch`: `configure` maps the `wasm32posix` host to its generic POSIX/SDL backend (every `wasm32-*` triple otherwise selects the Emscripten port). `patches/0002-kandelo-opengl-default-graphics-manager.patch`: default to the OpenGL graphics manager. | ScummVM's hand-written `configure` keys on the triple. Kandelo's SDL2 is built without `SDL_Render`, so the OpenGL manager is the only presentation path. | The first is upstreamable. The second goes away if SDL2 is built with a renderer. |
| `glib` | `src/wasm-credentials.patch`: declare Linux `ucred` credentials for wasm32. `src/giomodule-no-dbus-builtins.patch`: guard the D-Bus built-in GIO modules behind a build flag. `src/gtype-unused-parent-class.patch`: mark the `parent_class` static that `G_DEFINE_TYPE` and its relatives (in `gtype.h`) and `G_DEFINE_DYNAMIC_TYPE_EXTENDED` (in `gtypemodule.h`) generate `G_GNUC_UNUSED`. | `gcredentialsprivate.h` has a fixed list of platforms; the kernel provides `SO_PEERCRED`. The second follows from the hand-rolled build, which leaves out the D-Bus-backed GIO sources those registrations point at. For the third, Clang 23's `-Wunused-but-set-global` fires on that static in every type that never chains up, which breaks consumers built with `-Werror=unused-but-set-variable` such as pango; it backports GLib commits `1567250294e9` (2.90.0) and `e1e24568cb56` (main). | The first needs a generic upstream path for a non-Linux `SO_PEERCRED` platform. The second goes away with an upstream meson build. Drop the third when the pinned GLib release contains both commits. |
| `libinput` | `patches/0003-meson-build-libinput-as-a-library.patch`: build the library with `library()` instead of `shared_library()`. | Upstream hard-codes a shared library, which ignores `default_library=static`; Kandelo links statically. | Upstreamable: honour `default_library`. |
| `gtk3` | `src/gtklabel-queue-resize-widget.patch`: pass the `GtkWidget` pointer, not the `GtkLabel` one, to `gtk_widget_queue_resize()` in `gtk_label_style_updated()`. | Upstream type defect. Clang 23 makes `-Wincompatible-pointer-types` an error by default, so `gtklabel.c` stopped compiling. Backport of GTK commit `a3e82f20a1a1` (3.24.36). | Drop when the pinned GTK 3 release is 3.24.36 or later. |
| `glibmm`, `fmt` | `glibmm/src/libcxx-contenttype-string.patch`, `fmt/src/include-cstdlib.patch`. | Upstream defects against current libc++ (a removed `char_traits<unsigned char>`, a missing `<cstdlib>` include). | Drop when the pinned upstream versions carry the fixes. |
| `librsvg`, `rsvg-convert` | `librsvg/patches/system-deps-7.0.8.patch`: evaluate `cfg(...)`-keyed dependencies from the `CARGO_CFG_*` values Cargo gives build scripts. `librsvg/patches/parking_lot_core-0.9.12.patch`: build `libc::timespec` by field assignment. | Both crates assume a target known to the Rust ecosystem. `system-deps` parses an unknown target name as a `target-lexicon` triple and panics on `kandelo`; `parking_lot_core` uses a struct literal, which `libc`'s private time64 padding on 32-bit musl forbids (as on any 32-bit musl target with `RUST_LIBC_UNSTABLE_MUSL_V1_2_3`). | Upstream both fixes (system-deps, parking_lot); then drop the patches. These stay package-local because librsvg's environment script does not apply the SDK ports in `sdk/rust/crate-patches/`. |
| Every Rust package built through `scripts/package-rust-build-env.sh` | `sdk/rust/crate-patches/psm-0.1.21.patch`, `psm-0.1.26.patch`, `psm-0.1.32.patch`: assemble a Kandelo `wasm32` stack switch that moves `__stack_limit` and `__stack_base` with `__stack_pointer`, and restores the caller's window on return. | Upstream `psm` moves only `__stack_pointer`, so Kandelo's stack-window check raises `SIGSEGV` on the first `stacker` segment switch. `stacker` cannot read Kandelo's stack limit, so its outermost `maybe_grow` always switches. Affects `rustc`; the helper rejects a lockfile that selects an unported `psm` version. `wasm32posix-cargo` and the in-guest `cargo` apply the same ports to user projects. | Upstream `target_os = "kandelo"` support in `psm` with the same window protocol. See [`sdk/rust/README.md`](../sdk/rust/README.md#sdk-owned-crate-ports). |

## Out of scope

- **Runtime shared `.so` libraries**: evaluated but rejected. Current
  programs static-link everything; switching to dynamic loading across
  every demo is bigger architecture than caching warrants. A follow-up
  PR can add `.so` support on top of the same graph + cache, when the
  binary-bloat savings justify the dlopen complexity.
- **Semver ranges**: exact-pinning only. Adding a resolver that picks
  one version per lib across the overall graph is real work; we punt
  until two consumers actually conflict.
