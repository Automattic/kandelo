# Tests

See [Contributing](../CONTRIBUTING.md#prepare-to-run-tests) for setup and
commands to run these suites.

External and generated conformance test trees live here.

- `libc/` contains the musl libc-test submodule, Kandelo overlays, and build
  outputs.
- `package-system/` contains tests for package registry and binary-fetching
  automation.
- `posix/` contains the Open POSIX test suite. The `sem_*` interface
  directories come from the [Linux Test Project's 20260930 release](https://github.com/linux-test-project/ltp/tree/a6bade7fde883afac61429197a28a643de239f6b/testcases/open_posix_testsuite/conformance/interfaces).
- `sortix/` contains the Sortix os-test submodule and build outputs.
- `kernel-sync/` checks the in-thread kernel's lock and wake words: unit
  tests and loom models in a standalone Rust workspace, and
  `direct-kernel-check.mjs`, which runs several instances of a
  `direct-entry` kernel on one memory in Node.
- `test-artifacts/` contains explicit ownership manifests for shared
  host/kernel test artifacts that are not packages.
- `baselines/` keeps selected failure evidence and provenance, not test allowances.

Package-owned tests and fixtures live beside their packages under
`packages/registry/<name>/test/`. Test runner scripts stay in `scripts/` so CI
and local workflows have stable entry points.
