# SDK workarounds

This page lists every workaround the Kandelo SDK provides: each place where
the SDK does something extra so that software written for macOS, Linux or the
BSDs still builds or runs, or so that a compiler or engine bug doesn't break
it. Ordinary target setup, such as compiler flags, startup code and the stack
size, is not a workaround; the [SDK guide](sdk-guide.md) covers it.

| Name | What it does | Applies |
|---|---|---|
| [`unprototyped-call`](#unprototyped-call) | Drops arguments a callback doesn't take, when the call has no prototype | Automatically, C |
| [`envp-main`](#envp-main) | Runs a `main` that takes the environment as a third parameter | Automatically, C |
| [`common-symbols`](#common-symbols) | Merges variables that several files define without a value | Automatically, C |
| [`elf-link-flags`](#elf-link-flags) | Accepts linker flags that mean nothing on WebAssembly | Automatically, every link |
| [`gnu-config`](#gnu-config) | Teaches a package's old `config.sub` and `config.guess` about Kandelo | Automatically in package builds |
| [`psm-stack-switch`](#psm-stack-switch) | Makes the Rust `psm` crate's stack switching work | Automatically, Rust |
| [`extra-arguments`](#extra-arguments) | Drops arguments a callback doesn't take, in every call through a pointer | Only if you ask, C |
| [`ucontext-stand-in`](#ucontext-stand-in) | Lets a program that never uses `ucontext` link | Only if you ask |
| [`mprotect-stand-in`](#mprotect-stand-in) | Provides an `mprotect()` that grants access and refuses to remove it | Only if you ask |
| [`mprotect-fiction`](#mprotect-fiction) | Lets `mprotect()` report success without protecting anything | Only if you ask |

Workarounds for compiler and engine bugs are [listed separately](#compiler-and-engine-bugs).

The opt-in ones never apply by default. Most let a program build that refers
to something Kandelo doesn't have, and `extra-arguments` adds code to a
project's calls.

## Applied automatically

### `unprototyped-call`

Before C23, a declaration with empty parentheses, such as `int (*handler)()`,
says nothing about the parameters. Long-lived C programs keep callbacks of
different shapes behind such a pointer and pass every one of them the same
arguments. Bash's `unwind_prot.c` calls each cleanup with one argument, and
some of its cleanups take none.

**Elsewhere:** C leaves the extra argument undefined, but macOS, Linux and
the BSDs ignore it. The compiler can't report it, because the declaration
carries no types to check.

**Without the workaround:** a WebAssembly call checks the function's exact
type, so the program dies with SIGILL.

**What the SDK does:** when a call goes through a function pointer whose type
has no prototype:

- If the function has exactly the signature the call uses, it is called as
  usual.
- Otherwise, if the function's parameters are the leading arguments of the
  call, it is called with those and the extra arguments are dropped. Every
  argument expression is still evaluated.
- If the call ignores the result, the function may also return a different
  scalar type or nothing.
- Anything else traps as before: too few arguments, a parameter of another
  Wasm type, a `void` function whose result is used, and a null or invalid
  pointer.

The function is called through its own signature, so it can't observe that
the caller passed more. Nothing is wrapped, so comparing function pointers
still works.

**Limits:**

- A call through a prototyped pointer type is unchanged, even when a cast
  gave the function that type. There the caller stated the parameters, and
  the SDK [warns about the cast](sdk-guide.md#function-pointer-casts-that-trap).
  GLib's callback casts are of this kind. A project like it can ask for
  [`extra-arguments`](#extra-arguments).
- Only calls through pointers are covered. A direct call to a function that
  was declared with empty parentheses and defined in another file with other
  parameters still traps.
- Wasm can't tell every C type apart. A variadic function such as `printf`
  receives its variable arguments through one pointer, so its signature can
  equal that of an ordinary two-argument call, and the function would read a
  wrong list. C requires a prototype to call one. The SDK warns where a cast
  gives a variadic function an unprototyped pointer type.
- A compile that uses Clang's CFI sanitizers itself doesn't get it.

**Cost:** only calls through an unprototyped pointer that pass an argument or
ignore the result get extra code: a type test before the call, and a shared
function for the other shapes that runs when the test fails. Other calls and
other files compile as before. The test is Wasm's `ref.test`, so an object
with such a call uses the garbage-collection proposal. Every engine Kandelo
supports has it, and fork-instrumented programs already need it.

**To avoid it:** give the pointer type its parameters, or compile as C23,
where `()` means `(void)`. C++ never had unprototyped types.

### `envp-main`

A C program may define `main` with a third parameter, the environment.

**Elsewhere:** macOS, Linux and the BSDs accept it and pass `environ`.

**Without the workaround:** on wasm32, clang gives `main(void)` and
`main(int, char **)` the entry names crt1 calls (`__main_void` and
`__main_argc_argv`), but a three-parameter `main` keeps the name `main`. crt1
then reaches libc's adapter for `void main()`, and the program traps.

**What the SDK does:** for such a `main`, it defines a weak
`__main_argc_argv` that calls it with `environ`.

**To avoid it:** define `__main_argc_argv` yourself, or give `main` two
parameters and read `environ`.

### `common-symbols`

With `-fcommon`, or `__attribute__((common))` on a variable, several C files
may define the same variable without a value, as in `int verbose;`, and share
one. C projects written before compilers made `-fno-common` the default rely
on it, and so does Redis's module header.

**Elsewhere:** macOS, Linux and the BSDs merge the definitions through common
symbols. A definition with a value wins; otherwise the largest is kept.

**Without the workaround:** WebAssembly's object format has no common symbols,
and clang stops with "common symbols are not yet implemented for Wasm".

**What the SDK does:** it compiles them as weak definitions. A definition with a
value still wins. Among the others the linker keeps the first, not the
largest, so files that define one variable with different sizes don't work.

**To avoid it:** define the variable in one file and declare it `extern` in the
others.

### `elf-link-flags`

**Elsewhere:** build systems pass linker flags for ELF features, or for
libraries that are separate from libc.

**Without the workaround:** wasm-ld rejects the flag or can't find the
library, and the link fails.

**What the SDK does:** it drops the flags in
[flags silently ignored](sdk-guide.md#flags-silently-ignored).

**Limits:** what the flag asks for doesn't happen. For example, `-Wl,-z,relro`
gives no read-only relocations and `-Wl,--no-undefined` checks nothing.

### `gnu-config`

**Elsewhere:** Autoconf packages bundle GNU `config.sub` and `config.guess`,
which know the systems that existed when the package was released.

**Without the workaround:** `configure` stops, because the bundled copy
doesn't recognize Kandelo's host name.

**What the SDK does:** package builds add Kandelo's names to those files in
their private copy of the source. For other checkouts, run
`python3 sdk/src/refresh-gnu-config.py /path/to/source`. See
[Autoconf projects](sdk-guide.md#autoconf-projects).

**To avoid it:** nothing is needed once the bundled copies recognize Kandelo.

### `psm-stack-switch`

The Rust crate `stacker` grows the stack through `psm`, which switches to a
new stack segment.

**Elsewhere:** moving the stack pointer is enough.

**Without the workaround:** Kandelo checks each stack-pointer change against
the thread's stack bounds, which upstream `psm` doesn't move, so the first
switch raises SIGSEGV.

**What the SDK does:** it patches `psm` 0.1.21, 0.1.26 and 0.1.32 to move the
bounds too. A package whose `Cargo.lock` selects another version fails to
build until that version is ported. See the
[Rust SDK guide](../sdk/rust/README.md#sdk-owned-crate-ports).

## Applied only if you ask

Except for `extra-arguments`, each of these makes a program build although
Kandelo lacks something it refers to. Use one only when you know how the
program uses the missing part.

### `extra-arguments`

Some C projects cast a callback to a type with more parameters and call it
through that type. GLib does it throughout: `g_list_free_full` calls a
one-argument `free` function as a `GFunc`, which takes two, and
`G_DEFINE_TYPE` registers one-argument functions that GLib calls with two.
GTK, ATK and Pango follow it.

**Elsewhere:** C leaves the extra argument undefined, but macOS, Linux and
the BSDs ignore it, so these projects work there.

**Without the workaround:** the program dies with SIGILL at the first such
call, and the project needs a patch at each cast.

**To ask:** compile the project's C files with
`-fkandelo-drop-extra-arguments`, for example in `CFLAGS`. What matters is
the file that makes the call, not the one with the callback. A program that
only gives GLib callbacks doesn't need it.

**What you get:** calls through every function pointer follow the rules of
[`unprototyped-call`](#unprototyped-call), with the same cost at each. The
SDK no longer warns about a cast that these rules make work.

**Limits:** those of `unprototyped-call`, except the first. C++ files and
calls that pass variable arguments don't change.

### `ucontext-stand-in`

**The gap:** Kandelo has no `getcontext`, `setcontext`, `makecontext` or
`swapcontext`, so a program that refers to them fails to link.

**To ask:** link `-lkandelo-ucontext-unsupported`.

**What you get:** the program links. If it does call one of them, it prints a
message and aborts. See
[opt-in libraries](sdk-guide.md#opt-in-libraries-for-unsupported-apis).

### `mprotect-stand-in`

**The gap:** WebAssembly memory has no page protection, so a program that
calls `mprotect()` fails to link.

**To ask:** link `-lkandelo-mprotect`.

**What you get:** requests to make memory readable and writable succeed,
which is always true here. Requests to remove access fail with `ENOTSUP`. See
[opt-in libraries](sdk-guide.md#opt-in-libraries-for-unsupported-apis).

### `mprotect-fiction`

**The gap:** the same, for software that can't run when `mprotect()` refuses
to remove access.

**To ask:** declare it in the package, or pass
`--kandelo-fiction=mprotect:...`.

**What you get:** the chosen requests report success but protect nothing, so
an access that should fault doesn't. The program records that it was built
this way. See
[declared fictions](package-management.md#declared-fictions).

## Compiler and engine bugs

These avoid bugs, or suspected bugs, in other projects' tools or engines.
They apply automatically and don't change what a correct program does. The
entry for each in the
[runtime workaround registry](../tests/runtime-workarounds/README.md) says
whether the bug is confirmed and when the workaround can go.

| Registry entry | What the SDK does |
|---|---|
| [`BINARYEN-133-CONSTRAINT-ANALYSIS`](../tests/runtime-workarounds/BINARYEN-133-CONSTRAINT-ANALYSIS/entry.md) | Skips a `wasm-opt` pass that crashes on some programs |
| [`WASM-LD-LAZY-SIGNATURE-MISMATCH`](../tests/runtime-workarounds/WASM-LD-LAZY-SIGNATURE-MISMATCH/entry.md) | Links the `dlopen` loader after the program's own files, so `wasm-ld` doesn't write an invalid module |
| [`LLVM-WASM64-REF-TEST-NARROWS-INDEX`](../tests/runtime-workarounds/LLVM-WASM64-REF-TEST-NARROWS-INDEX/entry.md) | Writes the type test of `unprototyped-call` as inline assembly on wasm64 |
| [`JSC-TERMINATE-ATOMICS-WAIT-LEAK`](../tests/runtime-workarounds/JSC-TERMINATE-ATOMICS-WAIT-LEAK/entry.md) | Gives every program a way to exit when the host stops it while it waits, instead of being terminated |
| [`JSC-BLOCKED-WAIT-GC-STARVATION`](../tests/runtime-workarounds/JSC-BLOCKED-WAIT-GC-STARVATION/entry.md) | Makes long waits in Go programs wake up at intervals |

Some packages carry workarounds of their own. Those are in the package's
recipe and patches, not here.

## Adding one

A new SDK workaround needs a row in the table, a section in the form above,
and the tag `[SDK-WORKAROUND: name]` in a comment where the SDK implements
it. A workaround for someone else's bug needs a registry entry and the
`[RUNTIME-WORKAROUND: <ID>]` tag instead, and a row in the last table.
`crates/kandelo-cc/tests/workarounds.rs` fails when this page and the tags
disagree.
