# ABI-57 program fixtures

Seven programs, compiled once from a clean checkout with the normal SDK, and
then never built again. `manifest.json` names the commit, the sources, the flags,
the contract digest and the hash of each output. Six programs are
fork-instrumented; `raw-fork.wasm` is compiled and stamped before
instrumentation, so that preparation can be tested by itself. Git ignores the
Wasm files.

To verify them, or to build them again from the commit in the manifest:

```sh
scripts/dev-shell.sh python3 scripts/build-program-baseline.py
```

It also provides the programs of ABI 56 (`../v56`), which tests expect to be
refused. A file with another hash is an error and is never replaced.
