# Optional Fortran compiler bundle

This recipe stages the [`flang`](../flang/README.md) package's output as
`flang.zip`, rooted for a lazy mount at `/usr`: `bin/flang`, the target
runtime and intrinsic modules under `lib/kandelo/fortran/`, `flang(1)` and
the license. It is not included in the standard shell or selected by
automatic local builds, including `local-build --all`.

Build it explicitly through the normal resolver when needed:

```sh
bash .agents/skills/porting-software-to-kandelo/scripts/build-package.sh flang-browser-bundle
```

This does not install the archive into an existing machine or add it to the
standard shell.
