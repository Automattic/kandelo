# Build, Documentation, And PR Contract

## Build And Dev Shell

For optional Spacefast packaging or publishing, also read
[spacefast-deployment.md](spacefast-deployment.md). Use its reusable script
and explicit target selection; do not place an operator's personal deployment
URLs or account identifiers in tracked examples, fixtures or agent skills.

The build environment is part of the platform contract. Build and verification
commands should run from repo-declared tools, not undeclared host state.

Use the canonical dev shell for build and verification:

```bash
scripts/dev-shell.sh ./run.sh setup
scripts/dev-shell.sh bash
```

`./run.sh setup` checks both musl sysroots against their source and
toolchain inputs and recorded installed core outputs. It rebuilds missing,
stale, or altered cores through `scripts/build-musl.sh --ensure`, using
private source trees. Current cores are reused; the sysroot's DRI/GL
archives have separate input-digest checks and are refreshed by bootstrap.
See "First build in a fresh checkout or worktree" below.

Do not use bare `nix develop` for build verification. `scripts/dev-shell.sh`
uses `nix develop --ignore-environment` with a curated keep-list so undeclared
host tools do not leak into builds. If a build fails with "command not found"
inside the dev shell, add the tool to `flake.nix` rather than expanding PATH or
the keep-list. Change the keep-list only for workflow context such as auth or
dispatch inputs, not for build tools.

Direnv is acceptable as a local interactive convenience when it loads the repo
flake, but it is not the verification contract. For build or test results you
intend to claim, use `scripts/dev-shell.sh` or run the command from a shell
entered through `scripts/dev-shell.sh bash`.

`scripts/dev-shell.sh` realizes the shell closure with `--command true` before
running your command, and aborts if Nix starts building the toolchain from
source. That is not build work: it means the binary cache is unhealthy, and
Nix has silently fallen back to bootstrapping `stdenv` (bootstrap-tools,
binutils, gcc, glibc), which takes hours and never fails on its own. The
script retries against a recovered cache and then reports the substituter as
the failure it is. Set `WASM_POSIX_ALLOW_SOURCE_BOOTSTRAP=1` only when you
genuinely intend to bootstrap on a system `cache.nixos.org` does not serve.

CI installs Nix through `.github/actions/setup-nix`, the single place where
substituter settings live. The three `reusable-*.yml` workflows are
`workflow_call`-only and check this repo out into a subpath, so they cannot
reference a relative action and duplicate those settings inline; keep the two
in sync. Every `staging-build.yml` job also carries `timeout-minutes`, so a
degraded substituter fails fast rather than burning a six-hour runner.

## CI Action Pinning

Every third-party action in `.github/` must be pinned to a full 40-character
commit SHA, with the human-readable version in a trailing comment:

```yaml
uses: actions/checkout@9c091bb21b7c1c1d1991bb908d89e4e9dddfe3e0 # v7.0.0
```

A tag or branch ref is a promise the upstream owner can rewrite. `@v4`, `@v7.0.0`,
and `@master` all re-resolve on every run, so the code CI executes is whatever
that ref points at today, not what was reviewed. Anyone who can move the tag can
change what runs in a job that holds `GITHUB_TOKEN` and repository secrets. A tag
that looks exact is not exact: `v7.0.0` is still a mutable Git tag, not a content
address. Pin the SHA and the workflow runs the code that was reviewed, always.

Pin to the commit the ref resolves to **today**. Pinning is not the place to take
an upgrade: a pin commit that also bumps a version hides a behavior change behind
a security cleanup. Land the pin first, take the bump as its own change.

Each action gets exactly one version across the whole repo. A new workflow that
copies a `uses:` line from an older file reintroduces a version Dependabot has
already moved past, and because Dependabot bumps what it finds rather than
converging versions, the split then persists silently -- that is how
`actions/checkout` ended up on both v6.0.2 and v7.0.0, and `actions/cache` on
both v5.0.5 and v5.1.0. When adding a workflow, copy the `uses:` line from a
current one, and check for splits:

```bash
grep -rhoE "^[[:space:]]*(-[[:space:]]*)?uses:[[:space:]]*[^[:space:]./][^[:space:]]*@[0-9a-f]{40}" .github/ \
  | sed -E "s/^[[:space:]]*(-[[:space:]]*)?uses:[[:space:]]*//" | sort -u \
  | awk -F@ '{c[$1]++} END {for (a in c) if (c[a]>1) print "split: " a}'
```

Before unifying a split, read the upstream release notes for the versions being
crossed and check the change actually applies here. `actions/checkout` v7 blocks
fork-PR checkout under `pull_request_target` and `workflow_run`; that was safe to
adopt only because no workflow in this repo uses either trigger.

Same-repo references are the one exception. `uses: ./.github/actions/setup-nix`
and `uses: ./.github/workflows/reusable-*.yml` cannot carry `@sha` — GitHub
resolves them at the commit the workflow is already running, so they are pinned
by construction.

Pins are kept current by `.github/dependabot.yml`, which watches the
`github-actions` ecosystem at the repo root and under `/.github/actions/**` (the
composite actions), and raises grouped update PRs. That is what keeps SHA pinning
from decaying into permanently stale actions. Do not "fix" a stale pin by
reverting to a tag; take the Dependabot PR, or bump the SHA deliberately.

To audit, list every ref and look for any non-local one that is not a 40-hex SHA.
Anchor `uses:` to the start of the line: an unanchored match also hits the
`statuses: read` / `statuses: write` keys in `permissions:` blocks.

```bash
grep -rhoE "^[[:space:]]*(-[[:space:]]*)?uses:[[:space:]]*[^[:space:]]+" .github/ \
  | sed -E "s/^[[:space:]]*(-[[:space:]]*)?uses:[[:space:]]*//" | sort -u \
  | grep -v '^\./' | grep -vE '@[0-9a-f]{40}$'
```

Empty output means every third-party action is pinned.

When already inside `scripts/dev-shell.sh bash`, run the build commands
directly:

```bash
./run.sh setup                # Provision sysroot(s)/SDK, then build fork-instrument tool, kernel wasm, the packages the VFS products and browser app demand, rootfs, and TypeScript host
./run.sh setup --all          # The same, building every supported package (test-suite fixtures included)
bash scripts/build-musl.sh --ensure  # Check wasm32 musl inputs and installed core outputs
scripts/build-programs.sh    # Rebuild test/example C programs
```

`./run.sh setup` checks both musl sysroots for changed inputs and altered or
missing installed core outputs. Package build entry points check core
freshness before computing cache identities. After editing libc, run `setup --all`
before Vitest or conformance tests to refresh package programs, then run
`scripts/build-programs.sh` for example/test fixtures; a fresh libc alone
does not make previously linked programs current.
(`bash build.sh` still works as a deprecated delegator to
`./run.sh setup`.)

### First build in a fresh checkout or worktree

A new `git worktree` does not inherit submodules, a musl sysroot, `node_modules`,
or built package artifacts — so Vitest and the conformance/browser suites cannot
run until you build them. This is a setup step, not a reason to say "I can't
validate." The full sequence (see `validation.md` for detail):

```bash
git submodule update --init --recursive           # musl, Rust libc, libc-test, os-test
# if libc/musl exists but is a stray partial dir: rm -rf libc/musl && git submodule update --init libc/musl
./run.sh setup --all                              # Check SDKs; build supported packages, rootfs, and host
scripts/dev-shell.sh bash scripts/build-programs.sh # local-binaries/{programs,test-fixtures}/ that Vitest loads
```

There is no fetch step: binary resolution is local-first, and
`scripts/fetch-binaries.sh` no longer exists. `setup --all` builds the supported graph
in `packages/sets/local-supported.toml`; a suite that loads an excluded or
dormant image recipe may also need that recipe resolved through the normal
package resolver. See the validation guide for artifact prerequisites and
the case-sensitive Sortix source requirement on macOS.

A stale `local-binaries/kernel.wasm` silently runs OLD kernel code in
Vitest/conformance, so rebuild with `./run.sh setup` after any kernel Rust edit.

## Documentation And PRs

PR titles and commit subjects must begin with a concise purpose prefix in the
form `Area: Purpose`. Use the primary contract or capability affected, not a
mechanical verb or team name. Common prefixes include:

- `ABI:` for the host/kernel binary contract and versioning.
- `Browser:` for browser-only product or presentation behavior.
- `CI:` for repository validation, release, and automation infrastructure.
- `Docs:` for documentation-only changes.
- `Host:` for shared Node.js/browser host-runtime behavior.
- `Kernel:` for kernel implementation and internal process state.
- `Libc:` for musl and libc glue.
- `Packages:` for the general package system and package recipes.
- `Performance:` for measured performance work.
- `POSIX:` for externally observable POSIX semantics and conformance.
- `SDK:` for cross-compilation and SDK behavior.

Choose the prefix that gives a reviewer the most useful first routing signal.
For cross-cutting work, prefer the primary user-visible purpose instead of
stacking several prefixes. Use another clear area when the examples do not fit.
Keep the same semantic prefix when a PR is squash-merged so the resulting
commit remains identifiable in history; purpose-prefix substantive intermediate
commits as well.

### PR Titles And Descriptions

Write PR titles and descriptions for a junior developer who has not followed
the work. Keep them short, plain, and specific: a reviewer should understand
the change in under a minute. A long description is not more rigorous; it is
harder to review.

**Title.** Use `Area: Purpose`. Name the behavior, capability, or guarantee
the PR delivers. A reader scanning the history should understand what became
possible, correct, or more reliable.

**Description.** Start with a short `##` heading that names the behavior,
capability, or guarantee at stake. Under it, explain what a user, program, or
maintainer should be able to do or rely on, what gets in the way or is missing,
and how the change addresses it. If the PR advances a larger goal, state the
part it delivers. Include implementation details that help a reviewer judge
whether the approach delivers the outcome. Name files when they help the
reviewer find the relevant code. One paragraph is often enough. Add headings
that help the reviewer find specific decisions, compatibility impacts, or
known gaps.

**Validation.** Use `## Validation` for the checks you ran, their results, and
the relevant checks you did not run. Keep the outcome in the opening and put
the evidence for it here.

Before posting, read the title and opening on their own. A reviewer should be
able to tell what the system owes its users or callers, how the PR helps
fulfill that obligation, and what to look for in the diff.

For example, a PR that declares missing image build inputs could read as
follows.

> **Images: Rebuild when image sources change**
>
> ## A rebuild should reflect source edits
>
> Developers who edited an image build helper could run a rebuild and still get a stale image. Fifteen image packages left some imported helpers out of their declared build inputs, so changes to those helpers left the cache key unchanged. Declaring the helpers as inputs makes the affected images rebuild when those files change.
>
> ## Validation
>
> `build-input-import-closure.test.ts` passed for all 21 packages after the rebase. It failed for 15 on the base branch. The full local build passed before the rebase.

When a PR adds a checked-in copy of derived data, show the concrete requirement
that makes committing the copy necessary and why deriving it at use time or
during the build cannot reasonably meet that requirement. Name the authoritative
inputs and the check that catches drift or verifies a frozen fixture's provenance.

**Plain language.**

- Use words a junior developer knows. Define a necessary term or acronym the
  first time it appears, and use a concrete example when it makes a failure
  easier to understand.
- Leave out internal task names, lane names, and repository shorthand.
- Describe the finished change against the target branch. Leave out the
  investigation story, dead ends, and intermediate versions.
- Say each thing once; do not repeat a point across sections.
- Links may support a claim, but the description must make sense without
  opening them.

**Detail belongs elsewhere.** Put the implementation notes a future reader
needs in commit message bodies, longer evidence such as logs and measurements
in a linked doc or PR comment, and durable lessons in the relevant agent guide
and architecture reflections; keep dated investigation reports as evidence.
Historical results must not be presented as current readiness. See
[architecture reflections](../architecture-reflections.md).

### Commit Messages

Commit messages follow the same rules: simple, clear, and plain. The subject
is a short `Area: Purpose` line. The body explains the need, the outcome, and
how the change delivers it in a few short paragraphs or bullets that a junior
developer can follow. Keep the details a future reader needs, such as the
reason for a non-obvious choice, an important limit, or the evidence for a
claim. Leave out the investigation story, repeated points, and filler. Most
bodies need 3 to 10 lines. A small, obvious change may need only the subject.

**Wrapping.** Do not hard-wrap prose in PR descriptions: write one line per
paragraph or list item. GitHub's squash merge builds the commit message from
the PR body and re-wraps it, so pre-wrapped text comes out broken. Commit
message bodies are different: wrap their prose at 72 columns, leaving
Markdown tables, code blocks, generated text, and indivisible URLs or
identifiers intact.

### Comment Decisions, Not Syntax

Add a concise inline `WHY` comment when a reasonable reader can see what the
code does but cannot recover why that design is necessary. This especially
applies to ownership boundaries, ordering constraints, security checks,
cross-host parity, POSIX or ABI invariants, performance-sensitive shapes, and
workarounds at documented compatibility boundaries.

Place the comment beside the decision it protects and name the failure that a
plausible simplification would reintroduce. Link the authoritative reference
when the full rationale is too large for the code. Do not narrate obvious
syntax, restate a function name, preserve incident chronology, or use comments
instead of tests and enforceable types. If the reason belongs to the public
platform contract, update the authoritative documentation as well.

### Preserve Contributor Attribution

Authorship records contribution; restacking must not transfer it. Before
rewriting another contributor's branch, inspect the original commits with
`git show --format=fuller`.

- Keep the contributor as author of derived commits and the restacker as
  committer. Set `--author` explicitly when reconstructing a commit.
- For materially combined work, retain the primary author and add accurate
  `Co-authored-by:` trailers; do not demote the primary author to a trailer.
- Attribution credits people. Never add a `Co-authored-by:` trailer, a
  "Generated with" line, or similar credit for an AI model, agent, or coding
  tool (Claude, ChatGPT, Codex, Copilot, and so on), in commits or PR
  descriptions. The checked-in `.claude/settings.json` sets Claude Code's
  `attribution` to empty so it adds none; other clients must omit it
  themselves.
- Before force-pushing, verify patch and author preservation with
  `git range-diff` and `git log --format=fuller`. If provenance is ambiguous,
  reconstruct it from the original commits and PR timeline instead of guessing.
- An authorship-changing head invalidates earlier approvals, readiness labels,
  and validation. Rerun the required gates.

For nontrivial runtime, ABI-adjacent, generated-code, package-artifact, or
measurement-sensitive work, the commit body (or a maintainer comment) should
briefly cover the problem, implementation, measured or observed effect,
validation, skipped suites, and remaining risk, in a line or two each.
When reporting before/after numeric results, use a compact table and include
the run context needed to compare the numbers honestly (for example host,
engine version, benchmark source, and whether rows came from the same run
or from historical bead notes).

Documentation is part of the platform contract. If a change adds, removes,
completes, limits, or changes user-visible behavior, API behavior, platform
semantics, package behavior, build behavior, browser behavior, ABI behavior, or
operational workflow, update the documentation that consumers and future agents
use to understand that contract.

Documentation must be truthful about the state of the platform. Do not describe
aspirational behavior as supported behavior. If behavior is partial, bounded by
today's WebAssembly runtime limits, host-specific, package-specific, or known to
fail, document that boundary directly.

Do not use documentation to create a platform promise before the implementation,
tests, package artifacts, and browser/Node behavior support it. Future work
belongs in plans or clearly marked limitations, not in reference docs written as
current behavior.

Update the authoritative doc for the contract touched:

| Change | Primary docs |
|---|---|
| Kernel design, process model, host runtime, VFS, networking, devices | `docs/architecture.md` |
| Syscall support or POSIX semantics | `docs/posix-status.md` |
| ABI rules, ABI bumps, snapshot behavior | `docs/abi-versioning.md` |
| Fork instrumentation behavior | `docs/fork-instrumentation.md` |
| SDK tools, compiler flags, sysroot expectations | `docs/sdk-guide.md` |
| Porting workflow or package build expectations | `docs/porting-guide.md` |
| Package schema, resolver, cache, build-script contract, artifact layout | `docs/package-management.md` |
| Browser capabilities, demo architecture, VFS images, service worker, UI metadata | `docs/browser-support.md` |
| Repository layout or ownership boundaries | `docs/repository-organization.md` |
| Major user-facing feature or project structure | `README.md` |

Historical plan docs are records. Do not rewrite old plans to pretend they
predicted the current design. Prefer updating the current reference docs and,
when useful, link to the historical plan for rationale.

Do not duplicate long policy text across many files. Keep one authoritative
reference and point agent guidance to it.

Agent final reports should make the contract scope and evidence explicit. A
PR description answers the questions that apply:

- What platform contract changed?
- What claim is being made?
- What evidence supports that claim?
- What user-visible behavior changed?
- What changed on Node.js and what changed on browser?
- Was ABI affected? If yes, was `ABI_VERSION` bumped or was the snapshot
  additive?
- Were package artifacts, revisions, VFS images, or indexes affected?
- What validation was run? If the evidence came from a partial image
  (`./run.sh partial`), name the image and its packages, and say whether the
  canonical products were built.
- What validation was not run?
- What known gaps remain?

For host-runtime changes, name both hosts. If one host is intentionally
unaffected, explain why with a concrete code path or platform boundary.

For docs-only changes, say they are docs-only and do not imply runtime
validation.
