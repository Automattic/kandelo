# Guest-local continuations

`libkandelo-continuation.a` lets a wasm32 Kandelo program run a function on
its own stack, suspend it, and resume it later on the same pthread. The D
runtime uses it for fibers. Programs use the C API in `continuation.h` and
must be prepared by `wasm-fork-instrument`, which lowers the provider's
private `__kandelo_local_continuation_*` exports
([fork-instrumentation.md](../../../docs/fork-instrumentation.md)).

The SDK inside Kandelo ships the library, and its `cc` instruments the
program, so a build there needs no other step:

```sh
cc -O2 program.c -lkandelo-continuation -o program   # #include <kandelo-continuation.h>
```

On a build machine, build the library first. It is Rust (`src/lib.rs`), built as a `no_std` static library for
the Kandelo target:

```sh
scripts/dev-shell.sh bash -c \
  'CARGO_TARGET_DIR=target/kandelo-continuation \
   bash sdk/kandelo/continuation/build-archive.sh --out libkandelo-continuation.a'
```

Link the archive with the program and instrument the result:

```sh
wasm32posix-cc -O2 -pthread -Isdk/kandelo/continuation program.c \
  libkandelo-continuation.a -o program.linked.wasm
scripts/run-wasm-fork-instrument.sh program.linked.wasm -o program.wasm
```

With `--resume on-demand`, the default, a program carries no code to rebuild
a suspended stack, whether or not it can fork; the host generates it the
first time each saved call site resumes
([on-demand resume](../../../docs/fork-instrumentation.md#on-demand-resume)).
A resume brings back the function that suspended, and each of its callers when
control returns to it, so a switch costs the same at any call depth. With
`--resume replay`, every switch runs through all of them.
The same archive serves both.

A program may call functions of a library it loaded with `dlopen` inside a
continuation, and suspend while they are running, as when the library calls
back into code that suspends. Prepare every such library with
`wasm-fork-instrument` too; `dlopen` refuses one that is not. If the program
or the library was built with `--resume replay`, or either was built before
this was supported, suspending inside the library ends the process with an
error naming it. Do not `dlclose` a library that a suspended continuation will
return to
([details](../../../docs/fork-instrumentation.md#on-demand-resume)).

`test.c` is the C fixture for the public API: nested continuations,
resumption from another pthread (refused), `fork` inside and around a
continuation, and saved-root visits.
`host/test/local-continuation.test.ts` builds and runs it, with programs
that fork inside a continuation, that resume one in a `vfork` child, and
that suspend holding references, also beside a `vfork`. It stays C
because it checks the interface the way C and D consumers use it.

Rust has no attribute for a wasm export name, so the provider sets its
exports with `.export_name` assembler directives. The placeholders that the
instrumenter replaces are module-level assembly, which LLVM cannot inline or
analyse even under LTO.
