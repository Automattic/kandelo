# Optional Zig compiler bundle

This recipe stages the [`zig`](../zig/README.md) package's compiler, standard
library and license as `zig.zip`, rooted for a lazy mount at `/usr`:

| Member | Contents |
| --- | --- |
| `bin/zig` | The guest compiler |
| `lib/zig/` | Zig's standard library and compiler sources, found by `bin/zig` at `../lib/zig` |
| `share/licenses/zig/LICENSE` | The upstream license |

It is not included in the standard shell or selected by automatic local
builds, including `local-build --all`. The package is declared in
`packages/registry/shell/optional-packages.json`, so a partial shell can carry
it with the C/C++ SDK and instrumenter the compiler needs at run time:

```sh
./run.sh partial shell zig-browser-bundle kandelo-sdk-browser-bundle wasm-fork-instrument
```

[`sdk/zig/README.md`](../../../sdk/zig/README.md#compiling-zig-programs-inside-kandelo)
describes the compiler's behavior and its smoke test, which can also run
against this archive.
