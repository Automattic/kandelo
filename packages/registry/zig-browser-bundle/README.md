# Optional Zig compiler

This recipe builds the Zig 0.17.1 compiler to run inside Kandelo and
packages it with its standard library. It is not included in the standard
shell or selected by automatic local builds, including `local-build --all`.

Build the package explicitly through the normal resolver when needed:

```sh
bash .agents/skills/porting-software-to-kandelo/scripts/build-package.sh zig-browser-bundle
```

The recipe runs [`sdk/zig/build-guest-compiler.sh`](../../../sdk/zig/build-guest-compiler.sh)
on the verified release source. That script applies the target patches in
`sdk/zig`, builds the compiler without LLVM and fork-instruments it.

The output is `zig.zip`, rooted for a lazy mount at `/usr`:

| Member | Contents |
| --- | --- |
| `bin/zig` | The guest compiler, SDK-linked, ABI-stamped and fork-instrumented |
| `lib/zig/` | Zig's standard library and compiler sources, found by `bin/zig` at `../lib/zig` |
| `share/licenses/zig/LICENSE` | The upstream license |

Upstream ships no man pages. The recipe skips the generated HTML language
reference, which embeds the build directory. The archive omits
`lib/zig/libc`, `libcxx`, `libcxxabi`, `libunwind` and `libtsan`. Zig
compiles those C and C++ sources when it builds a libc or C++ runtime for a
target. This compiler is built without LLVM and cannot compile C objects;
`zig cc` reports that Aro does not support that yet. Zig delegates object lowering and the final link
to the guest C/C++ SDK (`kandelo-sdk-browser-bundle`), which must also be
mounted at `/usr`. It prepares executables for fork with the guest
`wasm-fork-instrument`.

The package is declared in `packages/registry/shell/optional-packages.json`,
so a partial shell can carry it with the SDK and instrumenter it needs. The
canonical shell does not:

```sh
./run.sh partial shell zig-browser-bundle kandelo-sdk-browser-bundle wasm-fork-instrument
```

[`sdk/zig/README.md`](../../../sdk/zig/README.md#compiling-zig-programs-inside-kandelo)
describes the compiler's behavior and its smoke test, which can also run
against this archive.
