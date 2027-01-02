# Development and daily promotion

## Branch policy

All change PRs target `develop`, including fixes, documentation, dependencies,
and CI changes. Start branches from `origin/develop`. Maintainers may merge
reviewed changes there with targeted local validation; a full per-PR CI run
is not required. Integration failures on `develop` are an accepted cost of
merging faster and testing a larger batch together. Fix or revert failures
through another PR to `develop`.

`main` remains the stable branch and GitHub default branch. Its only routine
incoming change is promotion of a daily-tested `develop` snapshot. Do not
merge individual change PRs directly to `main`.

## Open a PR

GitHub uses the repository default branch as its default PR base. It does
not expose a separate repository setting for the PR base while keeping
`main` as the default branch. Choose `develop` in the web base selector, use
[the develop compare page](https://github.com/Automattic/kandelo/compare/develop...),
or pass the base explicitly:

```bash
git fetch origin develop
git switch -c my-change origin/develop
gh pr create --base develop
```

For a local branch, `git config branch.my-change.gh-merge-base develop`
also supplies GitHub CLI's default base. Always check the displayed base.
Existing PRs need their base changed explicitly; changing documentation or
creating `develop` does not retarget them. Review the resulting diff after
retargeting. Dependabot version updates must also target `develop`; security
updates follow GitHub's default-branch behavior and need separate review.

See GitHub's [default branch documentation](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-branches-in-your-repository/changing-the-default-branch)
and [CLI PR documentation](https://cli.github.com/manual/gh_pr_create).

## Change what the kernel needs from its host

`abi/host-boundary.toml` lists everything the kernel asks of its host: each
kernel import, and each system call that leads to work for the host.
Every entry says what it is for. Its group says what only the host has, and
what a host without that answers.

When a change needs something new from the host, first see whether Rust can
do it with what is there. If not, add an entry. When the signature of an
import changes, update it, and the reason too if that changed. Remove the
entry of an import or call that is gone.

```bash
python3 scripts/check-host-boundary.py
```

The check compares the list with `abi/snapshot.json`, and names the line to
add, change or remove. It runs on each pull request that changes one of these
files, and names what the pull request adds in its summary.
`scripts/check-abi-version.sh` runs it, too.

The review of the pull request is the approval. The reviewer sees the reason
in the diff and judges whether the host is really needed; the check only sees
that there is one. Merging approves the entry.

## Targeted PR checks

The Targeted PR checks workflow runs on pull requests into `develop`. It
uses the full diff against the PR merge base to pick fast checks and runs
them on GitHub's PR merge commit. The selection job reports why checks
ran or were skipped, with matching path examples and any unmapped paths.
Documentation edits outside the published guide get a whitespace check.
A shared input can select several affected lanes.

The initial checks cover published docs, workflow syntax, change-detection
rules, selected Rust crates, host types, browser unit tests that run without
compiled artifacts, SDK configure defaults, proxy unit tests, package
configuration, shell syntax, the host boundary, what the file list of an
image costs, and the Vitest evidence inventory. The inventory check runs
when a test file or its inventory configuration changes. The checks use the
runner's Python and Bash, Node 24 for JavaScript, and the toolchain from
`rust-toolchain.toml` for Rust. Workflow lint uses the tools pinned in
`flake.lock`. SDK tool delegation's sandbox is tested on Ubuntu and macOS
when a pull request changes `crates/kandelo-cc`, the compiler plugin, or the
toolchain that builds them. Those two checks use the flake's `sdk-sandbox`
shell. The other checks run on Ubuntu.

A change to `libc/`, or to what compiles it, is checked against `libc.so`: the
check compiles its objects and compares the symbols they need with the list in
`packages/registry/libc-shared/compile-objects.sh`, which the package build
uses too. It builds no package and does not link. Run it with
`bash scripts/ci-pr-check.sh libc-shared`; it needs Nix and the `libc/musl`
submodule.

The same change also runs programs with `libc.so` (`bash scripts/ci-pr-check.sh
libc-shared-programs`): the check builds `libc.so` by its recipe, links
programs and runs them on Node. It needs the SDK's linker and wasm-opt, which
no public Nix cache has. Each hour, the Linker cache workflow looks whether
GitHub's cache has those of `develop`, and builds them if not. It runs on the
default branch, whose caches every pull request can read. Pull requests only
read that cache. One that changes the linker builds it itself, which takes 11
minutes more.

A change to our GBM, DRM or Wayland C code in `libc/glue`, or to its tests, runs
the native tests of those libraries: `bash scripts/ci-pr-check.sh
graphics-native`. They need Nix, but no package and no sysroot, and take less
than a minute once Nix has the tools.

The daily gate covers ABI validation with both musl sysroots, SDK compiler
and linker tests, browser tests that need compiled artifacts, guest tests,
and conformance. Keep the PR checks advisory while measuring turnaround and
coverage.

## Daily validation and promotion

The following is the required design for the replacement CI, not a claim
that automation is already running:

1. A daily workflow on the default branch captures the exact `develop` SHA
   and current `main` SHA. If there are no commits on `develop` absent from
   `main`, finish without a build or promotion. Require `main` to be an
   ancestor of the candidate; divergence needs explicit reconciliation.
2. Build and run the full daily test inventory against that fixed candidate,
   using the pinned development shell and artifacts built from its sources.
   Do not narrow the inventory with PR path filters. Cover Rust, Node.js,
   browsers, ABI, package tooling and the libc/POSIX/Sortix conformance suites;
   retain suite counts, expected failures, skips and logs. The CI review must
   explicitly account for additional acceptance and service-contract checks.
3. Promote only after every required check succeeds. Failed, skipped,
   cancelled, missing, or incomplete required jobs block promotion. Known
   expected failures retain their explicit suite accounting.
4. Advance `main` to the tested commit while preserving its ancestry (a
   fast-forward, not a squash or rebase). Recheck that `main` has not changed
   since capture. A stale or divergent base blocks promotion. Never force
   overwrite branch history. New commits on `develop` remain for a later
   daily run; they cannot inherit an earlier commit's passing result.
5. Record the tested SHA and workflow run with the promotion. Publish or
   deploy stable artifacts only from that promoted commit. Validation must
   not mutate the canonical release while it is still testing a candidate.

Serialize promotion runs. A manual retry must use the same full gate and
cannot bypass failures. Retain `develop` after promotion, and do not squash
its history into `main`: the next run must be able to distinguish already
promoted commits from new work. When a daily run fails, leave `main` in place
and continue integrating fixes into `develop`.

## Versions

Kandelo's versions are numbered `0.x.y` until it is ready for 1.0. A version
gives other projects a fixed source to build from: the Homebrew formulae for
Kandelo's own programs and SDK, for example. They clone the version's tag, or
download the archive GitHub makes for it if they need no submodule, since the
archive leaves submodules out.

- Raise `x` for a version with new features or incompatible changes, and set
  `y` to 0. Before 1.0, any `x` may change interfaces.
- Raise `y` for a version that only fixes the one before it.

The version is separate from the [ABI version](abi-versioning.md), which says
which programs a kernel can run, and from the
[dated updates](changelog.md#prepare-and-publish-an-update), which describe
changes for people. It doesn't promise that every check passed; promotion to
`main` does that.

A maintainer creates a version:

1. In a pull request, set the number in the workspace's `Cargo.toml`,
   `host/package.json` and `sdk/package.json`, and update their lock files. The
   first version, 0.1.0, is already there.
2. Once it has merged, tag that commit. Tag a commit on `main` once daily
   promotion runs, and on `develop` until then.

```bash
version=0.1.0
commit='<full SHA of the merged commit>'
git fetch origin
git merge-base --is-ancestor "$commit" origin/develop
git tag --annotate "v$version" --message "Kandelo $version" "$commit"
git push origin "v$version"
```

Never move or reuse a tag. Packages record its commit, or the checksum of its
archive, so fix a mistake with a new version.

## Manual promotion first

Daily validation will be read-only: report the tested develop SHA, captured
main SHA, required job results and evidence URL. After inspecting that
report, `brandonpayton` performs the promotion. No App installation, personal
automation token or deploy key is needed for this phase. The current main
update restriction gives this account an explicit bypass; daily validation
is not yet implemented or enabled.

After every required daily check succeeds, use the following in Bash from
a Kandelo checkout authenticated as `brandonpayton`. Replace the two SHA
values with those from the passing report, not today's branch heads:

```bash
set -euo pipefail
tested_sha='<full-tested-develop-sha>'
expected_main_sha='<full-main-sha-captured-by-validation>'
[[ "$tested_sha" =~ ^[0-9a-f]{40}$ ]]
[[ "$expected_main_sha" =~ ^[0-9a-f]{40}$ ]]
git fetch origin refs/heads/main:refs/remotes/origin/main \
  refs/heads/develop:refs/remotes/origin/develop
test "$(git rev-parse refs/remotes/origin/main)" = "$expected_main_sha"
git merge-base --is-ancestor "$expected_main_sha" "$tested_sha"
git merge-base --is-ancestor "$tested_sha" refs/remotes/origin/develop
git push --force-with-lease="refs/heads/main:$expected_main_sha" \
  origin "$tested_sha:refs/heads/main"
```

The ancestry checks require a fast-forward; the explicit lease rejects a
concurrent main update. Do not remove a failed guard or retry with new SHA
values without new matching validation. The command checks Git state, not
test evidence: the operator must verify the complete successful report.
Record the report URL and promoted SHA in the promotion log or tracking PR.
A GitHub squash/rebase merge of develop is not equivalent: it changes commit
identities. Keep the existing deletion/history protections enabled.

`brandonpayton` retains an emergency PR-merge bypass. An emergency override
is separate from a daily-tested promotion; record the reason and skipped
checks, then reconcile main back into develop before the next daily run.
If automatic promotion is wanted later, evaluate a repository-scoped write
deploy key and its ruleset/classic-protection permissions as a separate
change. No automation credential is created by this policy.

## Transition order and current limits

1. Ship this policy as a bootstrap PR to `main`, before normal development
   moves to `develop`. Create `develop` from `main` without rewriting either
   branch. Keep the default branch named `main`.
2. Individually disable legacy Actions workflows while repository-wide
   Actions remain disabled. Review their triggers, tests, permissions,
   artifact sources and publication side effects before adapting them.
3. Replace per-PR staging and prepare-merge gates with candidate validation
   and daily promotion. Configure Dependabot version-update targets and
   contributor entry points for `develop`.
4. Validate no-change, failed-test, stale-base and concurrent-update cases;
   establish runner capacity, required suites and evidence retention before
   enabling the replacement workflows. Keep legacy workflows disabled when
   repository-wide Actions are eventually re-enabled.

Repository-wide Actions were disabled when this policy was introduced.
The legacy YAML is not an implementation of this policy. Until replacement
CI is validated and enabled, there is no automatic daily promotion and no
basis to treat a change on `develop` as fully tested. Do not promote an
untested batch to `main`. Existing branch rules must be reviewed separately;
the active main update restriction permits only the named human account
until another promotion identity is deliberately configured. This rule
restricts writers; it does not verify test evidence or the source branch.
