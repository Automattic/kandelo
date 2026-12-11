# Optional Fortran compiler bundle

This recipe stages the [`flang`](../flang/README.md) package's output as
`flang.zip`, rooted for a lazy mount at `/usr`: `bin/flang`, the target
runtime and intrinsic modules under `lib/kandelo/fortran/`, `flang(1)` and
the license. It is not included in the standard shell or selected by
automatic local builds, including `local-build --all`.

The package is declared in `packages/registry/shell/optional-packages.json`,
so a partial shell can carry it with the C/C++ SDK it links through:

```sh
./run.sh partial shell flang-browser-bundle kandelo-sdk-browser-bundle
```
