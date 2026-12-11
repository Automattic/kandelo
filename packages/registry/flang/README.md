# Optional Fortran compiler

This recipe builds Flang 23.1.3 to run inside Kandelo, with its target
Fortran runtime, intrinsic modules and `flang(1)` manual. It is not included
in the standard shell or selected by automatic local builds, including
`local-build --all`. Node's JavaScript, TypeScript and npm support does not
depend on it. The C/C++ SDK remains in the shell.
[`flang-browser-bundle`](../flang-browser-bundle/README.md) stages this
package's output as the lazy `flang.zip`.

| Output | Contents |
| --- | --- |
| `flang.wasm` | The guest compiler |
| `lib/kandelo/fortran/` | `libflang_rt.runtime.a`, `libflang-complex-builtins.a` and the intrinsic modules under `mod/` |
| `share/man/man1/flang.1` | The upstream CommandGuide and option reference |
| `share/licenses/flang/LICENSE.TXT` | The upstream license |

The build compiles native generators and a guest compiler, so it is
expensive. `fixtures/` holds the mixed Fortran and C smoke program the
partial-shell tests compile and run in the guest.
