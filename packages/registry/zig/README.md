# Zig compiler for Kandelo guests

This recipe builds the Zig 0.17.1 compiler to run inside Kandelo. It is
optional: neither the standard shell nor automatic local builds, including
`local-build --all`, select it. [`zig-browser-bundle`](../zig-browser-bundle/README.md)
stages its output as the lazy `zig.zip`.

The package name is the program's, as `clang` is for the guest Clang. The
`zig` host tool the recipe declares is the dev shell's patched Zig, which
compiles this one; `zigcli` is an unrelated package of command-line tools
written in Zig.

The recipe runs [`sdk/zig/build-guest-compiler.sh`](../../../sdk/zig/build-guest-compiler.sh)
on the verified release source. That script applies the target patches in
`sdk/zig`, builds the compiler without LLVM and fork-instruments it.

| Output | Contents |
| --- | --- |
| `zig.wasm` | The guest compiler, SDK-linked, ABI-stamped and fork-instrumented |
| `lib/zig/` | Zig's standard library and compiler sources, found by the compiler at `../lib/zig` |
| `share/licenses/zig/LICENSE` | The upstream license |

Upstream ships no man pages. The recipe skips the generated HTML language
reference, which embeds the build directory. It omits `lib/zig/libc`,
`libcxx`, `libcxxabi`, `libunwind` and `libtsan`. Zig compiles those C and
C++ sources when it builds a libc or C++ runtime for a target. This compiler
is built without LLVM and cannot compile C objects; `zig cc` reports that
Aro does not support that yet. Zig delegates object lowering and the final
link to the guest C/C++ SDK (`kandelo-sdk-browser-bundle`) and prepares
executables for fork with the guest `wasm-fork-instrument`.
