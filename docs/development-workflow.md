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

## Check changes to the host boundary

Fetch `origin/develop` and install the host dependencies before checking
changes to the syscall dispatcher or kernel ABI.

```bash
bash scripts/dev-shell.sh npm --prefix host test -- run --config test/vitest.host-boundary.config.ts
```

The test derives the host boundary from the checkout and its merge base with
`origin/develop`. A synthetic validation run sets `SYNTH_BASE_SHA` to compare
against its captured base commit. A new syscall-specific reference in the
JavaScript dispatcher, a new or changed kernel import, or a new host intercept
in the ABI needs an explicit ownership review. Explain the platform primitive
that needs the host and how a host without it reports failure. Removals pass
the check automatically.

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
configuration, shell syntax, and the Vitest evidence inventory. The inventory
check runs when a test file or its inventory configuration changes. The
checks use the runner's Python and Bash, Node 24 for JavaScript, and the
toolchain from `rust-toolchain.toml` for Rust. Workflow lint uses the tools
pinned in `flake.lock`. SDK tool delegation's sandbox is tested on Ubuntu
and macOS when a pull request changes `crates/kandelo-cc`, the compiler
plugin, or the toolchain that builds them. Those two checks use the flake's
`sdk-sandbox` shell. The other checks run on Ubuntu.

The daily gate covers ABI validation with both musl sysroots, SDK compiler
and linker tests, browser tests that need compiled artifacts, guest tests,
and conformance. Keep the PR checks advisory while measuring turnaround and
coverage.

## Daily validation and promotion

Daily develop validation runs from the workflow definition on `main` at
07:17 UTC or by manual dispatch on `main`. It captures both branch SHAs
in one fetch, skips a candidate that main already contains, and rejects
divergent branches. The build checks out the exact captured develop commit.

Each required suite reports separately in GitHub Actions. Rust, ABI, host
types, docs, browser memory, runtime workaround, service, package build root,
SDK link contract, agent skill, and agent job checks can start as soon as the
candidate is captured. A shared build produces the supported packages,
sysroots, and fixtures for host Vitest, Node and browser conformance, browser
smoke, extended and unit tests, SDK tests, and the check of what built
programs import from the host. Suites in
each group keep running when a sibling fails. A failed fixture build blocks
only the jobs that need its outputs. Both the suite logs and any test reports
are retained. GitHub keeps the prepared workspace for seven days for retries.

A separate job builds the production browser app and its VFS assets,
runs the shell lazy-data smoke test against those bytes, and uploads the
bundle, checksums, and build metadata. The separate clean Rust compiler
and double-build determinism workflows are outside this daily inventory.

Publishing and promotion are opt-in. With the repository variable
`KANDELO_DAILY_PROMOTE=true`, scheduled runs publish and promote after a
successful validation. Manual runs also require the **promote** input.
The writer publishes the tested web bundle as an immutable GitHub release,
then checks the live branch ancestry and fast-forwards main to that commit.
It takes the GitHub token for release writes and a dedicated repository
deploy key for branch promotion. The writer does not execute candidate code.

A failed or incomplete build or test run blocks the writer. If develop
moves forward during validation, the tested commit is still eligible.
If main advances along the tested ancestry, the writer can promote using
the new base. A lease rejects a concurrent update during the push. If main
diverges, the release remains available as a tested build and main stays
where it is. Retry the failed job to verify and reuse the same assets.
Reconcile main into develop and validate a new candidate when needed.
Release tags include the program ABI, host adapter version, UTC build
minute, short commit, run ID and run attempt.

Download all release assets to one directory. Verify and unpack the bundle
with GNU coreutils and tar plus zstd:

```bash
sha256sum --check SHA256SUMS
mkdir kandelo-web
cat kandelo-web.tar.zst.part-* | tar --zstd -xf - -C kandelo-web
```

Serve the output at `/` using the hosting contract in
[Browser support](browser-support.md#directory-scoped-production-hosting).

## Bootstrap and enablement

1. Merge the reviewed workflow into develop. Its own PR runs lint and Git
   promotion tests when Actions are enabled. To reproduce a daily job
   locally, check out the candidate, initialize the submodules listed for
   the job, and run
   `scripts/dev-shell.sh bash scripts/ci-daily-validation.sh SUITE MAIN_SHA CANDIDATE_SHA EVIDENCE_DIR`.
   For a suite that uses the shared fixtures, first run the same command
   with `prepare` as the suite and an absolute `.tar.zst` output path as
   the final argument. The preparation also leaves the fixtures in place.
2. Bootstrap the scheduler on main by manually fast-forwarding the first
   validated batch. GitHub schedules and the manual dispatch entry point
   require the workflow file on the default branch. Keep the individually
   disabled legacy workflows off.
3. Run validation only on the intended Linux GitHub runner. Set
   `KANDELO_DAILY_RUNNER` to its runner label if the default hosted runner
   does not have enough disk, memory or time.
4. Confirm repository release immutability. Configure the
   `daily-promotion` environment with deployment branches restricted to
   main, then add `KANDELO_PROMOTION_DEPLOY_KEY` as an environment secret.
   Verify the write deploy key can fast-forward main under both the update
   ruleset and classic branch protection. Preserve the existing human
   emergency bypass and history protections.
5. Enable `KANDELO_DAILY_PROMOTE` and exercise one supervised promotion.
   The human emergency merge remains available as described in the
   [CI transition review](ci-transition-review.md#main-update-restriction-and-emergency-merges).
