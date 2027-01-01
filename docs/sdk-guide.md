# SDK Guide

The Kandelo SDK provides a cross-compilation toolchain for C/C++ programs.
It wraps LLVM tools for `wasm32-unknown-unknown` and `wasm64-unknown-unknown`
and links against the corresponding musl sysroot. Rust guest support,
including `std`, is documented separately in the [Rust SDK guide](../sdk/rust/README.md).
The [D development SDK](../sdk/d/README.md) cross-compiles with LDC and
links DRuntime and Phobos against the wasm32 musl sysroot. The
[Swift port](../sdk/swift/README.md) is a prototype that builds the Swift
runtime and standard library for the same sysroot. The optional
`swift` package builds the Swift compiler to run inside Kandelo, and
`swift-browser-bundle` stages it as `swift.zip`.

The C/C++ tool entry points share the SDK driver (`crates/kandelo-cc`), which
decides from the name it runs as whether to be `cc`, `c++`, `ar`, `configure`
and so on. The same source is built twice: as a native program for the build
machine (the `sdk/bin` tools run it) and as a Kandelo program for the SDK
inside Kandelo (see [Compile inside the base shell](#compile-inside-the-base-shell)).
Only toolchain discovery differs between the two; every compiler, linker and
post-link job is decided by the same code.

## Installation

### Prerequisites

1. **Git and Nix with flakes enabled** for the repository build workflow.
   `./run.sh setup` requires Nix and enters the declared dev shell itself.
   It supplies the pinned Rust nightly, LLVM 23 (including clang and wasm-ld),
   Node.js 24, and the remaining build tools. See
   [Quick start](../README.md#quick-start) and
   [development environment](../CONTRIBUTING.md#development-environment).
2. **musl sysroots and kernel artifacts**. From the repository root:
   ```bash
   git submodule update --init libc/musl sdk/rust/libc-upstream
   ./run.sh setup
   ```
   The full setup also builds Rust packages, which need the pinned Rust
   libc source under `sdk/rust/libc-upstream`.
   `./run.sh setup` checks both architecture sysroots against their musl,
   overlay, glue, build-script, compiler, and compiler-plugin inputs.
   It also verifies recorded installed bytes and required core outputs.
   Missing, unstamped, stale, or altered core outputs trigger a rebuild in
   a private source tree; current outputs are reused. Package builds check
   core freshness before computing cache identities. For an explicit check:
   ```bash
   scripts/dev-shell.sh bash scripts/build-musl.sh --ensure
   ```
   `--arch wasm64posix` selects the other architecture. `--core-only`
   omits the libdrm and libgbm refresh during dependency resolution to
   avoid recursion; the wasm32 core includes the Rust GL driver.
   Without `--ensure`, the command always rebuilds musl. After libc changes,
   also rebuild linked programs and fixtures before testing. `setup --all`
   refreshes package programs, and `scripts/build-programs.sh` builds test
   fixtures. The fixture build needs the full SDK, including its graphics
   libraries. It stages fixture headers and libraries such as GTK, glib
   and SDL2 into a temporary copy of the wasm32 sysroot and uses that copy
   for wasm32 fixture builds only.
   (`bash build.sh` still works as a deprecated delegator to the same
   command.)

### Use the checkout's SDK

The SDK runs from a Kandelo checkout. The dev shell puts `sdk/bin` on `PATH`;
outside it, source `sdk/activate.sh`, or link the tools globally:

```bash
(cd sdk && npm link)
```

The first SDK tool run builds the native SDK driver from `crates/kandelo-cc`
into `sdk/.build/bin/kandelo-cc` (a few seconds, with cargo from the dev
shell); later runs rebuild it only when its Cargo closure or build recipe
changes (`scripts/build-kandelo-cc.sh`, run by `./run.sh setup`). The
driver's stamp is `cargo xtask workspace-closure-sha --crates kandelo-cc
--recipe scripts/build-kandelo-cc.sh`; each tool run compares a cheap
content witness over the paths that key reads and recomputes the key only
when the witness moves (`sdk/src/kandelo-cc-witness.sh`). The package is not
published to a registry: the driver is built from the checkout it belongs to.

The SDK provides eight LLVM wrappers for each architecture (16 commands):

| wasm32 tool | wasm64 tool | Purpose |
|-------------|-------------|---------|
| `wasm32posix-cc` | `wasm64posix-cc` | C compiler (clang) |
| `wasm32posix-c++` | `wasm64posix-c++` | C++ compiler (clang++) |
| `wasm32posix-ar` | `wasm64posix-ar` | Static archives (llvm-ar) |
| `wasm32posix-ranlib` | `wasm64posix-ranlib` | Archive index (llvm-ranlib) |
| `wasm32posix-nm` | `wasm64posix-nm` | Symbol listing (llvm-nm) |
| `wasm32posix-strip` | `wasm64posix-strip` | No-op for Wasm |
| `wasm32posix-pkg-config` | `wasm64posix-pkg-config` | Target pkg-config |
| `wasm32posix-configure` | `wasm64posix-configure` | Autoconf wrapper |

Each tool also has a `wasm64posix-` twin for the wasm64 (memory64) target;
`cc`, `c++`, `pkg-config` and `configure` select `sysroot64` for it. `ar`,
`ranlib` and `nm` are architecture-independent LLVM tools: they read no
libc, so they need only the LLVM installation, not any sysroot. A tree that
has built only `sysroot64` can therefore archive wasm64 objects.

### LLVM Discovery

The SDK finds LLVM in this order:

1. `$WASM_POSIX_LLVM_DIR` environment variable (path to LLVM bin directory)
2. `$LLVM_BIN`, then `$LLVM_PREFIX/bin` (set by the dev shell)
3. A complete LLVM tool directory on `$PATH`, tested for wasm32 compilation
4. `/usr/lib/llvm-*/bin` on Linux (reverse-sorted directory names)

Each candidate must contain clang, clang++, wasm-ld, llvm-ar, llvm-ranlib,
and llvm-nm; finding clang alone is insufficient.

### Glue and Sysroot Discovery

For normal source-checkout use, the SDK locates `libc/glue/` and the selected
architecture's `sysroot/` or `sysroot64/` in this order:

1. `$WASM_POSIX_GLUE_DIR` / `$WASM_POSIX_SYSROOT` env vars (explicit overrides)
2. Walk up from the working directory looking for `libc/glue/channel_syscall.c` — anchors to the project root the user is building from
3. Fall back to the SDK's sibling-repository directory (the `..` of the npm-linked package)

The cwd-walk-up step matters when the SDK is `npm link`-ed: the global `wasm32posix-cc` symlink points at whichever worktree last ran `npm link`, but libc/glue/sysroot must come from the worktree the user is actively building in (otherwise programs link against a different `ABI_VERSION` than the kernel they will run on). If you keep multiple worktrees, you do not need to re-`npm link` when switching between them — the SDK resolves libc/glue/sysroot from your shell's cwd.

## Compiling Programs

### Simple C program

From the repository root, inside `scripts/dev-shell.sh bash`:

```bash
# Compile and link in one step
wasm32posix-cc examples/hello.c -o hello.wasm

# Run it
npx tsx examples/run-example.ts hello.wasm
```

### Compile-only (produce .o)

```bash
wasm32posix-cc -c foo.c -o foo.o
wasm32posix-cc -c bar.c -o bar.o
wasm32posix-cc foo.o bar.o -o program.wasm
```

### Zig programs

The development flake builds Zig 0.17.1 from source against LLVM 22, with the
patches in [sdk/zig](../sdk/zig). With the wasm32 musl sysroot built, select
`wasm32-kandelo-musl` from the dev shell.

```bash
zig build-exe -target wasm32-kandelo-musl main.zig -femit-bin=main.wasm
scripts/run-wasm-fork-instrument.sh main.wasm -o main.fork.wasm
npx tsx examples/run-wasm.ts main.fork.wasm
```

The target uses musl and pthreads through the Kandelo SDK. The default target
features enable atomics and bulk memory, and Zig emits Wasm TLS by default.
The libc startup path enters Zig at `__main_argc_argv`.
The host sizes and aligns each pthread's executable TLS from linker exports.
The target leaves Zig's optional 256 KiB per-thread diagnostic signal stack
disabled by default to keep its memory cost opt-in. Programs can register an
alternate signal stack with caller-owned storage via libc.

Zig emits relocatable objects and passes them and its `compiler_rt` archive to
`wasm32posix-cc`. The SDK driver owns executable link policy, including the
startup glue, host imports, pthread-slot export, ABI stamp and code hash for
fork analysis. Zig hashes the SDK sysroot path and link identity, which
includes the program ABI digest, so SDK updates invalidate cached links.
Keep fork instrumentation as a post-link build step for programs that can
fork. Zig objects carry no `kandelo.calltypes` compiler facts. They use the
same per-function Wasm signature fallback and share the same pointer
conversion gap as Rust. [Fork sinks and compiler facts](fork-instrumentation.md#fork-sinks-and-compiler-facts)

The initial integration covers wasm32 static executable links. We are open
to revisiting delegation if it blocks features users need, Zig drops the
relocatable-object path, or Zig can consume the SDK link rules without
duplicating them.

See the [Zig validation guide](../sdk/zig/README.md) for the upstream
test suites, the Node and browser runners, and known gaps. To compile
within a running Kandelo guest, see the experimental [guest Zig
compiler](../sdk/zig/README.md#compiling-zig-programs-inside-kandelo). The
optional [`zig`](../packages/registry/zig/README.md) package builds it, and
[`zig-browser-bundle`](../packages/registry/zig-browser-bundle/README.md)
stages it as `zig.zip`, rooted for a lazy mount at `/usr`. The standard
shell omits it; a full build adds it with `--with-package
zig-browser-bundle` (see
[Optional shell packages](package-management.md#optional-shell-packages)).

### With optimization

```bash
wasm32posix-cc -O2 program.c -o program.wasm
```

### Link-time optimization

```bash
wasm32posix-cc -O2 -flto=thin -c main.c -o main.o
wasm32posix-cc -O2 -flto=thin -c library.c -o library.o
wasm32posix-cc -O2 -flto=thin main.o library.o -o program.wasm
```

Link-time optimization (LTO) optimizes a program across its source files. A
compile with `-flto` writes LLVM bitcode instead of WebAssembly, and `wasm-ld`
inlines calls between files, drops what nothing uses and generates the code. It
works for programs that fork, for C++ exceptions and for `setjmp`.

The flags are clang's and mean what they do with clang on macOS, Linux and the
BSDs:

- `-flto` and `-flto=full` optimize the whole program as one unit. `-flto=thin`
  (ThinLTO) optimizes each file on its own with what it needs from the others,
  so it uses every processor and far less memory. Prefer it for large programs.
- `-O` on the link chooses how much the linker optimizes, so pass it there too.
  Without one, the linker uses level 2. `-Wl,--lto-O<n>` overrides it.
- `-flto-jobs=<n>` limits ThinLTO's threads.
- `-fno-lto` turns an earlier `-flto` off.
- A link accepts bitcode, ordinary objects and archives of either, in any mix,
  whether or not the link itself has `-flto`. Ordinary objects are linked as
  they are, including libc and libc++.
- `-shared` optimizes a library, keeping what it exports.
- `-r` generates code: its output is an ordinary object.
- `-ffat-lto-objects` is ignored with a warning. A fat object also holds
  ordinary code, for linkers that can't read bitcode. Clang writes fat objects
  only for ELF systems, and `wasm-ld` always reads bitcode.

Bitcode is only for the LLVM version that wrote it, so don't ship archives of
it. Use `llvm-nm` and `llvm-ar`, which the SDK's `wasm32posix-nm` and
`wasm32posix-ar` run, on archives that hold it.

CMake projects turn it on with `CMAKE_INTERPROCEDURAL_OPTIMIZATION`, which uses
ThinLTO, and `check_ipo_supported()` says yes with the SDK's
[toolchain file](#cmake-projects).

The linker also writes the compiler facts that fork instrumentation needs, from
the code it generated: see
[Facts and link-time optimization](#facts-and-link-time-optimization). Two uses
are limited. A build system that runs ThinLTO's steps itself, on several
machines (`-fthinlto-index=`), hasn't been tested. And
`-fwhole-program-vtables` is accepted but doesn't turn virtual calls into direct
ones, because the SDK's plugin removes the type tests that optimization reads.

### Profile-guided optimization

Inside Kandelo, a build can record how a program runs and compile it again with
that knowledge. The commands are clang's:

```bash
cc -O2 -fprofile-instr-generate program.c -o program
LLVM_PROFILE_FILE=run-%p.profraw ./program   # a typical run
llvm-profdata merge -o program.profdata run-*.profraw
cc -O2 -fprofile-instr-use=program.profdata program.c -o program
```

The first build counts how often each piece of code runs, and the program writes
its counts to a file when it exits. Shared libraries work too: each writes a file
of its own, so put `%m` in `LLVM_PROFILE_FILE` to keep them apart. Projects have
their own option for these steps, such as Python's `--enable-optimizations`.

The counting code is LLVM's profiling runtime, `/usr/lib/libclang_rt.profile.a`
(the package `clang-profile-runtime`). The SDK on a build machine doesn't come
with it, so a link there fails unless its sysroot's `lib` has a copy, and the
program has to run in Kandelo between the two builds anyway.

### C++ programs

```bash
wasm32posix-c++ program.cpp -o program.wasm
```

### Linking C++ programs

C++ programs link against libc++ + libc++abi. Both are produced by
the libcxx package (`packages/registry/libcxx/`) and resolved automatically
by `cargo xtask build-deps resolve libcxx`. POSIX specifies no C++
compiler; like every Unix C++ driver (`g++`, `clang++`), `wasm32posix-c++`
links the C++ library into an executable by default, adding `-lc++
-lc++abi` after the caller's inputs and before libc, as clang would for
this target. `-nostdlib`, `-nodefaultlibs` and `-nostdlib++` turn that
off; a shared library (`-shared`) takes the C++ library from the program
that loads it, or from [libc++.so](#libcso-1). So the libcxx package must be in the sysroot of any build
that links with `wasm32posix-c++`, including a configure check. LLVM
libunwind is statically bundled into `libc++abi.a`, so `_Unwind_*`
symbols resolve internally, with no separate `-lunwind`.

Many build systems name g++'s library, `-lstdc++`, on every system. A link
that does gets libc++ and libc++abi, also from `cc`, as clang gives it on macOS and the
BSDs, whose C++ library is libc++ too. The same options turn that off.
`-stdlib=libc++` is accepted and changes nothing.

### C++ exceptions

C++ exceptions work with no flag from the caller, as with every Unix C++
compiler:

```bash
wasm32posix-c++ main.cpp -o app.wasm
```

Kandelo implements C++ exceptions with WebAssembly exception handling. The
SDK adds `-fwasm-exceptions` to every compile that has C++ input: any
compile by `wasm32posix-c++` (which, like `clang++`, treats C sources as
C++), and any compile by `wasm32posix-cc` of a C++ source or of input after
`-x c++`. That flag makes clang keep `try`/`catch` handlers and unwinding
cleanups as `try_table`/`catch_ref` code; without it clang deletes them and
a `throw` ends the program. CMake, Meson, autotools and plain makefiles
therefore need no Kandelo-specific flag, and the libcxx package is built
the same way, so libc++'s own handlers and cleanups run too.

`-fno-exceptions` still turns C++ exceptions off; such a translation unit
compiles to the same code as before the SDK enabled exceptions. C
translation units, assembly and links of objects do not get the flag, so C
code compiles exactly as before, including C compiled with `-fexceptions`.

An exception that no handler catches calls `std::terminate`, as the C++
standard requires. The default terminate handler prints `libc++abi:
terminating due to uncaught exception of type <type>: <what()>` and calls
`abort()`, so the process is killed by `SIGABRT` and `waitpid` reports
`WIFSIGNALED` with `WTERMSIG == SIGABRT`; a `std::set_terminate` handler
runs instead when one is installed. On a native target the unwinder's
search phase finds that no handler exists and `__cxa_throw` calls
`std::terminate` itself. WebAssembly exception handling has no search
phase, so Kandelo puts a handler at the bottom of every guest stack
instead. libc runs the main thread's constructors, `main` and `exit`
through `__kandelo_main_entry`, and each thread's start routine and thread
exit through `__kandelo_pthread_entry` (or `__kandelo_thrd_entry` for C11
threads). libc's weak definitions just run that code. The SDK links
`libc/glue/cxxrt_entry.cpp` into every executable whose link includes
libc++abi; its strong definitions run the same code inside `catch (...)`,
which catches only C++ exceptions, and call `std::terminate` with the
exception caught. C programs, and other exceptions such as `longjmp`'s and
fork instrumentation's, are unaffected.

One difference from Linux is observable: the C++ standard leaves it
implementation-defined whether the stack is unwound before `std::terminate`
is called. Linux's two-phase unwinder does not unwind; Kandelo does, so the
destructors of the frames the exception left have run when the terminate
handler starts.

A failed throwing `operator new` calls the `std::new_handler` and, when
there is none, throws `std::bad_alloc`; the `nothrow` forms return a null
pointer. These are libc++'s definitions. The SDK's minimal fallback in
`libc/glue/cxxrt.c` is linked lazily after libc++ (see "Files linked
automatically"), so it no longer replaces them; it only serves C++ code
linked without libc++.

#### SjLj and `noexcept` limitation

Kandelo's pinned LLVM 23.1.3 toolchain lowers `longjmp` and `siglongjmp` to an
internal Wasm exception. If that transfer crosses a C++ `noexcept` frame,
Clang's generated termination handler can intercept the internal tag before
the matching `setjmp` or `sigsetjmp` landing consumes it. The process then
calls `std::terminate()` (reported as `libc++abi: terminating`) even when the
C control transfer itself is valid.

This is a known SDK/toolchain limitation tracked in
[issue #918](https://github.com/Automattic/kandelo/issues/918), not a change to
POSIX signal or `longjmp` semantics. On LLVM 21.1.7 it was present in raw
clang-linked wasm32 and wasm64 modules and remained present after Kandelo's
wasm32 fork instrumentation. On LLVM 23.1.3 it was re-checked only in a raw
clang-linked wasm32 C++ module built at `-O1`, where it still reproduces; the
wasm64 and fork-instrumented cases have not been re-checked. Until the pinned
compiler is fixed, code that establishes a jump landing and calls work that
can jump back across the current frame must not mark that crossed frame
`noexcept`. Keep the workaround scoped to that boundary; do not disable C++
exceptions, signal delivery, or child reaping.

### Building static libraries

```bash
wasm32posix-cc -c lib_a.c -o lib_a.o
wasm32posix-cc -c lib_b.c -o lib_b.o
wasm32posix-ar rcs libfoo.a lib_a.o lib_b.o
wasm32posix-cc main.c -L. -lfoo -o program.wasm
```

The compiler wrapper preserves the caller's linker-input order. Objects,
explicit archives, `-l` libraries, and linker group controls reach Clang in
the same relative sequence supplied by the build system, as required by
normal static archive resolution.

### With dynamic loading (dlopen)

```bash
# Build the main program; -rdynamic makes its symbols visible to the modules it loads
wasm32posix-cc -rdynamic main.c -o main.wasm

# Build a shared library (a side module)
wasm32posix-cc -shared -fPIC plugin.c -o plugin.so
```

Use `wasm64posix-cc` for both commands to build a memory64 executable and
side module. Do not mix wasm32 and wasm64 artifacts in one process: memory and
table imports, pointer globals, and GOT entries are width-specific.

`dlopen`, `dlsym`, `dlclose` and `dlerror` come from libc, with or without
`-ldl`. The SDK requires its matching wasm-ld to link programs that use
the loader and to build side modules. Rebuild both sides when moving to
this SDK. New executables import loader version 3
([side module mapping](program-extensions.md#side-module-mapping-version-3)).
Already-built executables that import loader version 1 or 2, or the ABI-56 loader
imports, can still run with their existing side modules. Go's internal linker
requires external link mode when a build requests dynamic loading.

A program running in a memory group (a grouped program, such as ScummVM on
its kgpu display machine) loads a side module only through its translated
variant, installed at the SHA-256 of the library's bytes, which the kernel
admits before it loads (the variant must record that digest); `dlopen` of a
library without one fails before loading anything (and keeps no memory
past the process's first loader operation), and `dlerror()` names the
boundary first. Package builds derive the variants
([shared-memory groups](shared-memory-groups.md#side-modules)). For a
library built by hand:

1. stamp it: `cargo xtask stamp-abi-contract libfoo.so`;
2. translate it: `wasm32posix-shared-memory --side-module libfoo.so -o libfoo.grouped`;
3. install both: the stamped `libfoo.so` where programs `dlopen` it, and
   `libfoo.grouped` at
   `/usr/libexec/kandelo/memory-group/<sha256 of the stamped libfoo.so>/program.wasm`,
   as a regular file with no symbolic link on the way.

The translator records the digest of its stamped input, so an unstamped
library installed beside its variant is refused. A
library built inside Kandelo with its own clang has no variant, so only
ordinary processes can load it.

### Programs that share libraries

A program can be linked against `.so` files, as on macOS, Linux and the BSDs.
All programs that use such a library share one copy of its file and of its
compiled code. Each process still has its own copy of the library's writable
data. As with other systems' linkers, `-lgreet` takes `libgreet.so` over
`libgreet.a` when a directory has both, unless the library or the program says
otherwise.

**Build the library** as on other systems: compile its objects with `-fPIC`
and link them with `-shared`. Libtool, CMake and Meson do both for a shared
library. Compiles have Unix default visibility, so the library offers every
symbol its code does not mark hidden, and `-shared` records the library's
`-soname`. The same `.so` can be opened with `dlopen` and linked against. Ship
the `.a` as well, so programs keep the choice.

```bash
CC=wasm32posix-cc
$CC -fPIC -shared -Wl,-soname,libgreet.so.1 greet.c -o libgreet.so.1.0
ln -s libgreet.so.1.0 libgreet.so.1 && ln -s libgreet.so.1 libgreet.so
```

`-fkandelo-shared-libraries` in `CC` compiles with `-fPIC` and makes the
library faster to load, which suits a large one. Its own definitions bind
inside it, as `-Bsymbolic` does on Linux and the BSDs, and its functions are
listed only in its symbol index, not as Wasm exports too. Don't use it for a
library that links its own copy of the C++ runtime: the program could not catch
the library's exceptions. Programs that import loader version 1 or 2 cannot
load a library built this way.

Programs then link against it without other options:

```bash
wasm32posix-cc main.c -L. -lgreet -o main.wasm   # linked against libgreet.so.1
```

**Make static the library's default** with `-fkandelo-link-default=static` on
that `-shared` link, for a library that ships a `.so` only for `dlopen`. The
`.so` file records it, and programs follow it without changes.

**Override it in a program** for one library or for all of them:

```bash
-fkandelo-link=static                      # every library
-fkandelo-link=greet:static,gtk-3:shared   # these two
```

The most specific setting wins: the program's choice for that library, its
choice for all libraries, the library's default. `-static` means
`-fkandelo-link=static`. `-Wl,-Bstatic` and `-Wl,-Bdynamic` choose for the
libraries after them. All of this also applies when a build system passes a
library as a path, such as `/usr/lib/libgreet.so` or
`/usr/lib/libgreet.so.1.0`.

**A program or library records only the shared libraries it uses.** The driver
passes `--as-needed` to the linker, so a library on the command line that
nothing calls is left out. Ubuntu and Gentoo do the same; Debian, Fedora and
the BSDs record every library named. Kandelo leaves the unused ones out
because:

- Build systems name many libraries a program never uses: all that
  `configure` found, or all that a pkg-config file lists.
- Every recorded library must be installed, or the program doesn't start.
  Package managers also report it as a missing dependency.
- Each one slows every start, and more so on Kandelo. Other systems map one
  copy of a library into all processes. On Kandelo each process loads its own,
  and each thread sets it up again. A "hello" program that starts in 9 ms on
  Node.js took 56 ms when it also recorded OpenSSL, zlib and libxml2.

A library that another one uses without recording it stays, as with GNU ld,
and is loaded before the one that uses it. To keep a library that nothing
calls, for example one that only runs a constructor, put
`-Wl,--no-as-needed` before it.

A program or library takes its run path from `-Wl,-rpath`, or without one from
the `LD_RUN_PATH` environment variable, as GNU ld does. A program needs no
`-fPIC` to use a library's variables and the addresses of its functions, except
the variables of a library built with `-fkandelo-shared-libraries`; the linker
then names the symbol. As on ELF systems, a program without `-fPIC` holds its own copy of a
library variable it uses, which the library uses too. If a later version of the
library makes the variable larger, link the program again.

A program supplies what its libraries take from libc, including `fork()` and
new threads. That also holds for the libraries those need, which the command
line doesn't name. The linker looks for them beside the library that needs
them, in its run path and in the `-L` directories. If it doesn't find one, the
link still succeeds. The program then can't start if that library needs
`fork()` or threads and nothing else in the program does. Add its directory
with `-L`.

Both programs and libraries need the fork instrumenter, like every program
that loads modules. Package builds use `scripts/run-wasm-fork-instrument.sh`,
with `--entry env.fork` for a library. `cc` inside Kandelo does it itself.

**Which default to set** is the porter's judgment;
[the package guide](agent-guidance/packages-and-builds.md#static-or-shared-by-default)
has hints.

**At start,** libc finds, loads and binds all libraries. Then it runs the
libraries' constructors with dependencies first, and the program's after
them. The C++ runtime is ready before any of them. libc looks for a library in
`LD_LIBRARY_PATH` (not for set-ID programs), the program's run path, `/lib`,
`/usr/local/lib` and `/usr/lib`. It first looks for a library's own
dependencies beside that library, and searches that library's run path, then
the run path of the one that needed it and so on, before the program's. In a
run path, `$ORIGIN` means the directory that holds the program or library (not
for set-ID programs). If a library or symbol is missing, the program prints the
reason and exits with status 127:

```
main: error while loading shared libraries: symbol not found: greet
```

**Why `$ORIGIN`:** POSIX has neither run paths nor `$ORIGIN`. The System V ABI
defines both for ELF files. Linux, the BSDs and illumos support them, and macOS
has the same thing under the name `@loader_path`. Kandelo's programs are not ELF
files, but projects such as LLVM and Rust write `$ORIGIN` into programs whose
libraries lie beside them, so that the whole directory can be moved, and CMake
has settings for it. Without it each such project would need a patch to find its
libraries on Kandelo.

**Differences from other systems:**

- libc is part of each program. The link includes the libc functions the
  libraries need and fails if one does not exist. A library updated later to
  need another libc function takes it from [libc.so](#libcso).
- Link a library with the libraries it uses, so that it records them. The
  link of a program finds those by itself. If a library records nothing, each
  program must name what the library uses, too, or stops at start with
  "unresolved side module binding".
- A library calls its own ordinary functions, even when the program has one of
  the same name. A program can replace only a function that the library
  declares weak (`__attribute__((weak))`) and exports. If a library
  built with `-fkandelo-shared-libraries` takes the address of such a function,
  it still gets its own.
- A thread-local variable that another module defines costs a function call at
  each use, in a program or a library. libc finds it the first time a thread
  uses it, so a missing one stops the program then, not at start or `dlopen`.
- Libraries cannot depend on each other in a cycle.
- `-Wl,--version-script` hides the symbols the script lists as `local`, but
  Wasm has no symbol versions, so the version names mean nothing.
- A call that declares a library's function with another type links with a
  warning, as for a function in a static library, and stops the program if it
  is made. The checks of Autoconf and CMake declare functions that way.
- `-Wl,--no-undefined` and `-Wl,-z,defs` check nothing: a symbol that no
  library has is reported when the program is linked or started.

**C++ libraries** take the C++ runtime from the program, so exceptions,
`dynamic_cast` and `typeid` work across the boundary, and a type or an inline
variable that several modules define is one object. Link C++ programs with
`wasm32posix-c++` as usual. A C program that links with a C++ library gets
the runtime too, as it does on macOS, Linux and the BSDs, where the library
names it. A C program that opens one only with `dlopen` needs no flag: the
library takes the runtime from [libc++.so](#libcso-1). One limit remains: a C++ library that is opened with `dlopen`
and shares template types with its own dependency has its own copy of them.

#### The GL driver as a shared library

`-lEGL -lGLESv2` links the driver into the program, from the archives in the
sysroot. A `.so` cannot use those archives: they are not position-independent,
and a driver in each library would give one process several, each with its own
current context. The `kandelo-gl` package builds the same driver as one shared
library, `libkandelo-gl.so.1`. Its `libEGL.so` and `libGLESv2.so` are that file
under other names, so `-lEGL -lGLESv2` against the package adds one library.

- **A shared library that calls EGL or GLES** depends on `kandelo-gl` and links
  `-lEGL -lGLESv2` from it. Images then install the driver with the library.
- **A program linked against such a library** depends on `kandelo-gl` too and
  links `-lEGL -lGLESv2` from it, even if it makes no GL call itself.
- **Any other program** needs nothing and keeps the static driver.
- **A program that takes the address of a GL function,** as some GL loaders do
  for their tables, needs `-fPIC` with the shared driver.
- **A process has one driver.** If a program has the driver linked in all the
  same and is linked against the shared one too, its own copy serves its
  libraries and the shared one stays unused. This cannot work for a library
  that a program opens with `dlopen`, because the link does not know what it
  needs: link a program whose plugins draw against the shared driver.
- **Fork** works as with the static driver. The child has none of the parent's
  contexts and calls `eglInitialize` again. The shared driver stays loaded
  after the last `dlclose` once EGL was initialized, as Mesa's does.

**Static stays the default for programs.** The driver has about 1,800
functions, well below the size at which sharing makes a program start faster
or measurably saves memory. What sharing saves is file size, from the second
program on:

| Bytes | Ordinary | Memory-group variant |
|---|---:|---:|
| Shared driver | 2,020,220 | 2,237,088 |
| Test program linked shared | 136,345 | 170,868 |
| The same program linked static | 1,346,528 | 1,534,817 |

An image carries both builds of a GL program and of the driver. The driver
therefore adds 4.3 MB, or about 1 MB compressed, and this program takes 2.6 MB
less when it is linked shared.

| Median, static / shared | Node | Chromium | Firefox | WebKit |
|---|---:|---:|---:|---:|
| First start on a machine, ms | 101 / 155 | 59 / 102 | 112 / 154 | 119 / 189 |
| Later starts, ms | 21 / 31 | 19 / 32 | 29 / 39 | 40 / 61 |
| Later start to a first frame, ms | 190 / 168 | 85 / 81 | 56 / 60 | 63 / 74 |
| `glGetError`, ns | 134 / 109 | 128 / 107 | 104 / 121 | 140 / 117 |
| `glUniform4f`, ns | 360 / 287 | 326 / 293 | 249 / 278 | 360 / 320 |
| `glDrawArrays`, µs | 14.0 / 12.6 | 23.4 / 23.4 | 16.8 / 18.6 | 12.3 / 12.7 |
| Memory with four programs, MiB | 610 / 606 | 524 / 532 | 737 / 742 | 585 / 619 |

These are five rounds with `benchmarks/shared-libraries/measure-gl.ts` on an
Apple M5 Max that other work kept busy (load average 13 to 30), on 2026-12-25.
The shared start loads two libraries, the driver and a small one that draws.
Node draws on the tests' WebGL 2 double. The later starts differ in every
engine, though the ranges touch in WebKit. The frame times overlap, and so do
WebKit's call times. A call into the shared driver is therefore not
consistently dearer or cheaper.

The memory is what the whole engine holds, machine included, while four
different programs that drew one frame stay open. It is the least of 20
readings, because engines keep garbage for long. The ranges overlap in every
engine, by far more than the medians differ, so sharing neither saves nor
costs a measurable amount here. The one exact number is guest memory: 10.39 MiB
for each program linked shared and 10.14 MiB for each linked static. A program
that uses much more of the driver was not measured.

#### Plugin modules and the programs that load them

A side module carries no libc. The process resolves the module's imports
against the executable, its global scope and the module's dependencies.
`dlerror()` reports an unresolved required symbol. A program that loads
plugins uses `-rdynamic` (or `-Wl,--export-dynamic`, `-Wl,-E`) to make
the symbols the plugins need visible to them. CMake's `ENABLE_EXPORTS`,
Meson's `export_dynamic: true` and Libtool's `-export-dynamic` request this.

A symbol that only `-rdynamic` or `-Wl,--export-all` selects gets a row in
the program's dynamic symbol index (a table slot or an address) and is not
also a Wasm export. To check that a program provides what its plugins
need, compare against its rows and exports with
`cargo xtask side-module-imports --missing <program> <plugin>...`, not
against its Wasm exports alone.
The loader binds plugins through those rows. Every guest thread
instantiates its program, and engines create an object per export per
instance, so exports the loader does not use would cost memory in every
thread. A symbol that something outside the guest loader must find as a
Wasm export (a host, an embedder or a test reading the module's exports)
needs `-Wl,--export=<symbol>`. An explicit export keeps its index row,
except for the platform's reserved names (`__kandelo_*`, `wpk_fork_*`).

- **The program has a symbol index and canonical function pointers.**
  The linker emits the index and table entries in a single link. Looking
  up an executable symbol leaves the table unchanged. A link with no
  loader calls omits the loader and index. A lookup-only link can omit
  the mapping import and the side-loading fork role.
- **The process owns loading.** Libc tracks open handles and references,
  `RTLD_GLOBAL` and `RTLD_LOCAL`, dependency order and per-thread errors.
  It binds `RTLD_LAZY` eagerly, as POSIX permits. `dlopen(NULL, ...)` opens
  the executable scope and `RTLD_DEFAULT` searches it without an explicit
  handle. `RTLD_DEFAULT` and `RTLD_NEXT` are extensions. `RTLD_NEXT`
  reports an unsupported operation. So are `RTLD_NOLOAD`, which opens only a
  library that is loaded already, and `RTLD_NODELETE`, which keeps the library
  loaded after `dlclose`, as linking it with `-Wl,-z,nodelete` does. macOS,
  Linux and the BSDs have all four.
- **The adapter maps the selected module.** Libc passes the module bytes
  and its selected providers in batches. The adapter instantiates the
  module, installs its table entries and records the engine mappings to
  attach after fork. Fork inherits the guest's handles and bindings.
  Exported compiler runtime functions can satisfy module imports, including
  the helpers used by Wasm setjmp and longjmp. Imports search the executable
  and global modules first, then the importing module and its dependencies.
  Direct function imports and GOT function pointers use the same binding order.
  Like the stack pointer, stack guard imports bind to the executable's Wasm
  globals and overflow trampoline. They bypass the guest dynamic symbol index
  so the side module checks the active thread's stack bounds.
  In grouped memory, Node's approved Amaro and Undici modules use the installed
  translated variant selected by the ordinary module's digest.
  `dylink.0` carries dependencies for side modules. Cyclic dependencies
  and side TLS exports remain unsupported by this loader.

- **`-rdynamic` selects symbols.** Unix build systems add `-rdynamic` for
  the same reason, so a program's modules can call it; bash's configure
  and NetHack's Linux hints do. It selects every default-visibility symbol
  the program links, and each one is kept, given an index row and
  instrumented (bash had 3,700). A package that loads no modules drops it.
- **Code has Unix visibility.** Clang gives WebAssembly symbols hidden
  visibility unless told otherwise, which left `--export-dynamic`, which
  selects default-visibility symbols, nothing to select, and a shared
  library nothing to offer. The SDK compiles code with
  `-fvisibility=default`, as macOS, Linux and the BSDs do (a caller's own
  `-fvisibility` still wins), and musl's `libc.a` is built the same way,
  with musl's internals hidden by musl's own annotations. An executable's
  code is the same either way; only the symbol set under `--export-dynamic`
  changes. wasm-ld imports a library's own weak functions (C++ inline
  functions, template instances, implicit virtual destructors) so that a
  program can replace them. The loader uses the library's own when the
  program has none.
- **Exporting does not make the program fork-capable.** The SDK's glue
  (the syscall channel, the `fork` entry, compiler builtins) is compiled
  hidden, so `--export-dynamic` neither selects it nor keeps `fork`, and
  with it the kernel's fork import, in a program that never calls `fork`.
  `-Wl,--export-all` is different: it keeps every symbol of every linked
  object, the glue's `fork` included, so the program must then be
  fork-instrumented. In a program, the symbols it selects are index rows
  like `-rdynamic`'s, not Wasm exports.

A program that can load modules offers them the libc functions and variables
it contains, also without `-rdynamic`: on macOS, Linux and the BSDs libc is a
shared library, which a plugin can use whatever the program exports. They
include `dlopen`, `dlsym`, `dlclose` and `dlerror`, so a plugin can load
modules of its own. A libc function that the program does not contain comes
from [libc.so](#libcso). Calling `fork` from a plugin needs a program that
links `fork` and is fork-instrumented. For executables that open named modules, pass `-ldl` to
retain that support explicitly. A lookup-only executable can still use `-ldl`
without retaining it.

##### libc.so

A Kandelo program contains the libc functions it uses, and no others. A
library that it loads may need more. The loader takes those from
`/usr/lib/libc.musl-wasm32.so.1`, which holds all of libc and is loaded the
first time a library needs it. The program needs no special flags, and a
program whose libraries need nothing more never loads it. `dlsym()` with
`RTLD_DEFAULT` finds its functions too.

Program and libc.so work as one libc, with one `errno`, one environment, one
set of open streams and one allocator. The linker ensures this: a libc source
file with variables is wholly in the program or wholly in libc.so. This adds
about 5 KB, compressed, to a program that can load libraries.

- A library that starts threads needs a program that does, or that is linked
  with `-pthread`, `-ldl` or a library that calls `dlopen()`. Otherwise
  `dlopen()` fails with an error that names `pthread_create`.
- A library that forks needs a program that calls `fork()`, or that is linked
  with `-ldl`. In others it loads, but its `fork()` fails with `ENOSYS`. This
  also holds for `vfork()`, `_Fork()`, `forkpty()`, `daemon()` and `wordexp()`:
  the linker keeps them all in a program that has `fork()` and can load
  libraries. `posix_spawn()`, `popen()` and `system()` work in every program.
- Asynchronous I/O (`aio_read()`), timers (`timer_create()`) and `mq_notify()`
  need a program that contains them, because they start threads inside libc.
- libc.so works on the state of the program's libc, so it works with programs
  whose libc lays out its internal structures alike: all programs of one ABI
  version. With others, `dlopen()` fails with "the program was built with
  another libc", and the program must be linked again.
- There is no libc.so for wasm64 yet. There, link the missing function into
  the program with `-Wl,-u,<symbol>`.

`packages/registry/libc-shared` builds it from the same sources as `libc.a`.
Its `compile-objects.sh` lists the source files that only a program can have,
and the symbols that `libc.so` may need from one.

##### libc++.so

A program written in C has no C++ runtime (libc++, libc++abi and the
unwinder). A library written in C++ can still be loaded into it, as on macOS,
Linux and the BSDs: the loader takes the runtime from `/usr/lib/libc++.so.1`,
which it opens the first time a library needs it. All libraries that take the
runtime from there share it, so one can catch what another throws.

A C++ program has its own copy of the runtime:

- By default it doesn't offer that copy to the libraries it loads, and they use
  libc++.so. Objects and exceptions of the C++ library shouldn't cross between
  the program and such a library.
- A program linked with `-rdynamic`, or against a C++ shared library, does offer
  the parts it contains. Its libraries take the runtime from the program only,
  and `dlopen()` fails when one needs a part that the program lacks. Add that
  part to the program with `-Wl,-u,<symbol>`. A second copy beside the program's
  would have its own locale numbers and its own record of caught exceptions.

There is no libc++.so for wasm64 yet. `packages/registry/libcxx-shared` links
it from the libcxx package.

A plugin's imports normally come from `env`. Some headers name another
Wasm import module: Node's declare every N-API function in `napi`, so an
addon built with them imports `napi.*`. The loader binds such an import
only from a module whose dynamic symbol index declares that it provides
that import module; with none, `dlopen()` fails with
`unresolved side module binding: napi.<name>: <addon path>`. Declare it on the link of
the program or library that defines the functions, with
`-Wl,--kandelo-provide-import-module=<name>` (repeatable). The
`spidermonkey-node` executable declares `napi`, so node-gyp addons built
with stock Node headers load unchanged. `env`, `GOT.*` and `kandelo.*`
cannot be declared, and wasm-ld refuses the flag on a link that writes no
dynamic symbol index (a program that cannot `dlopen`, or a side module
built without the SDK's `-shared`).

A library that programs open by name at run time, rather than a program's
own plugins, comes with its list. libudev-zero ships `libudev.so`, which SDL
opens as `libudev.so.1` to find input devices, and installs
`lib/libudev-imports.txt`: the 32 libc functions it imports, derived from the
built module with `cargo xtask side-module-imports`. sdl2's pkg-config file
carries `-Wl,-u,<f> -Wl,--export=<f>` for each, so a program that links SDL
through `pkg-config --libs sdl2` exports them; a program that links
`libSDL2.a` by hand takes the same flags from the list. The package resolver
fails a program build that can `dlopen` but misses one, naming the symbols.
See [package management](package-management.md) ("Run-time side modules")
for the manifest declarations and the resolver's handoff.

Run the instrumenter on the executable and on every plugin a
fork-instrumented process loads so the host can restore its side-module
boundaries. This applies even to plugins that never call `fork`.
An executable that can load plugins is instrumented even without `fork`,
so that it can load instrumented plugins. If it can also start threads,
the instrumenter adds table barriers: each pthread Worker has its own
function table, and the barriers bring a Worker's table up to date before
it calls through a pointer into a plugin another thread loaded. A
barrier costs an indirect call about a quarter of a nanosecond, which
makes a `qsort()` of integers about 13% slower. A single-threaded program
gets no barriers and keeps its indirect calls at full speed.

A program can start threads for its plugins although it starts none
itself: linking with `-pthread` or `-ldl` keeps thread support in a
program that calls `dlopen`. `--kandelo-thread-slots=0` cancels that for
`-pthread`. A program linked against a library that calls `dlopen` keeps it
without a flag, because on other systems only that library needs `-ldl`.

Without `fork` no function is made resumable, and the program loads
instrumented and uninstrumented plugins alike. In a plugin, `fork()` fails
with `ENOSYS`: link the executable with `-ldl` if its plugins must fork.
Package installs instrument such an executable automatically. If you build
one outside the package system, run the instrumenter on it: the hosts
refuse every `dlopen` in an uninstrumented program that can start threads,
because its threads could not call into the loaded module.

Build systems often add `-ldl` as soon as they find `dlopen`, so `-ldl`
alone keeps `fork` for plugins. If the program's plugins never fork,
declare it with `-Wl,--no-kandelo-fork-for-plugins` among the link flags:
the program then links without `fork`, like one without `-ldl`. The clang
package does this, because LLVM's CMake links every tool with `-ldl`.

Libtool, CMake and Meson build plugin modules natively inside Kandelo:
see [GNU build tools](#gnu-build-tools) and
[CMake inside Kandelo](#cmake-inside-kandelo).
`host/test/guest-plugins.test.ts` builds a program and a plugin that calls
back into it and into libc with each of them, and runs it.
`host/test/sdk-plugin-modules.test.ts` checks the SDK contract above with
the build machine's `cc`: `-rdynamic` without `-ldl`, the export set, no
fork import, no loader in a program that never calls `dlopen`, a C++ plugin
that binds its own inline, virtual and template definitions, and a plugin
that needs a libc function the program does not link.

## What the SDK Does

[SDK workarounds](sdk-workarounds.md) lists everything the SDK does to make
software written for other systems work, and what it does about compiler
bugs. This section covers the rest.

### Compiler flags injected automatically

```
--target=wasm32-unknown-unknown    # Wasm target triple
-D__unix__=1 -D__unix=1           # Kandelo Unix source-environment identity
-matomics                          # Enable atomics (SharedArrayBuffer)
-mbulk-memory                      # Enable bulk memory operations
-mexception-handling               # Enable Wasm exception handling
-mllvm -wasm-enable-sjlj           # Enable setjmp/longjmp
-mllvm -wasm-use-legacy-eh=false   # Modern wasm-EH (try_table/catch_ref);
                                   # LLVM 21 defaults to the legacy form
-fno-trapping-math                 # Non-trapping FP (Wasm requirement)
-Xclang -disable-red-zone          # Compile jobs only: every function moves
                                   # __stack_pointer before writing its frame,
                                   # so the overflow check sees it (clang's
                                   # -mno-red-zone is x86-only)
-Wno-error=cast-function-type-mismatch # Keep the SDK's function-pointer
                                   # cast warning (below) nonfatal under
                                   # -Werror
-fvisibility=default               # Non-PIC compiles only: Unix symbol
                                   # visibility (see "Plugin modules");
                                   # the caller's -fvisibility wins
-fwasm-exceptions                  # Compiles with C++ input only (see
                                   # "C++ exceptions")
--sysroot=<path>                   # musl sysroot
-ffile-prefix-map=<glue>=/usr/src/kandelo-sdk/libc/glue
-fdebug-prefix-map=<glue>=/usr/src/kandelo-sdk/libc/glue
-fmacro-prefix-map=<glue>=/usr/src/kandelo-sdk/libc/glue
# The same three maps use /usr/src/kandelo-sdk/sysroot for the wasm32
# <sysroot>, or /usr/src/kandelo-sdk/sysroot64 for the wasm64 <sysroot>.
# A build-machine compile with a -g option (or a response file) also maps
# clang's resource directory, as reported by `clang -print-resource-dir`,
# the same three ways to /usr/lib/llvm/lib/clang/<major>, where Kandelo
# installs it.
-include stdc-predef.h             # When <sysroot>/include has it, unless
                                   # -nostdinc, -nostdlibinc or -ffreestanding

# Builds for a Kandelo guest only (see "Default search directories"):
-isystem /usr/local/include        # After the caller's -I and -isystem
-nostdinc++                        # C++ only: the SDK names libc++'s
-isystem <sysroot>/include/c++/v1  # headers itself, ahead of /usr/local
```

The generic LLVM Wasm triple does not imply an operating system. The SDK
defines the conventional reserved Unix macros because Kandelo supplies a Unix
and POSIX userspace; it deliberately does not define Linux, FreeBSD, WASI, or
Emscripten platform macros. This lets upstream source choose generic Unix
interfaces such as OSS without misrepresenting the kernel it will run on.

musl's `<stdc-predef.h>` is read before every translation unit, as GCC
reads it for glibc and musl targets and clang reads it on Linux. It
defines `__STDC_ISO_10646__`, which tells programs that `wchar_t` holds
Unicode code points, and `__STDC_IEC_559__`, `__STDC_UTF_16__` and
`__STDC_UTF_32__`. Without it, gnulib, for one, took Kandelo's `wchar_t`
for an unknown encoding and classified wide characters with its own
tables instead of musl's `isw*` functions. The SDK names it by its bare
name, so clang finds the sysroot's copy as a system header.

The file, debug, and macro prefix maps cover paths owned and injected by the
SDK. Linked Wasm debug information and `__FILE__` strings therefore do not
depend on the checkout containing `libc/glue` or the target sysroot. DWARF
also names clang's builtin headers (`__stddef_size_t.h`,
`__stdarg_va_list.h`, ...), which on the build machine live in a host path
such as a Nix store directory, so the driver maps clang's resource directory
to the guest's path too. Finding it runs clang once more, so the driver does
that only for a compile that may emit debug information. Build
systems remain responsible for mapping their own source trees and explicit
dependency prefixes when those paths must also be reproducible.

The musl objects in the SDK sysroot are compiled with the same Wasm exception
handling and SjLj lowering flags, so libc calls to `setjmp`/`longjmp` do not
leave unresolved host imports in linked programs.

#### Function-pointer casts that trap

A WebAssembly call through a function pointer traps when the called
function's Wasm signature, the number and value types of its parameters and
results, differs from the one the call uses. The guest then gets SIGILL,
and `dmesg` records the engine's reason. macOS, Linux and the BSDs have no
such check: there a call that passes an unused extra argument usually
works, so ports carry mismatches that only Kandelo exposes. The SDK makes
one of these mismatches work: an extra argument at a call through a pointer
without a prototype ([`unprototyped-call`](sdk-workarounds.md#unprototyped-call)).
A project can ask for the same in all its C calls with
`-fkandelo-drop-extra-arguments`
([`extra-arguments`](sdk-workarounds.md#extra-arguments)).

The SDK's compiler plugin (see below) warns where a function-pointer cast
makes such a call possible. The warning is in Clang's
`-Wcast-function-type-mismatch` group, so `-Wno-cast-function-type-mismatch`,
`-Werror=cast-function-type-mismatch` and `#pragma clang diagnostic` control
it as usual. The SDK passes `-Wno-error=cast-function-type-mismatch`, so a
project's `-Werror` doesn't make it fatal:

```
harness.c:16:39: warning: calling 'bail_out' through 'timer_cb' (aka
'unsigned int (*)(unsigned int, void *)') traps on WebAssembly:
'set_timeout' calls this parameter as 'timer_cb', but 'bail_out' has
signature () -> () and the call uses (i32, i32) -> i32
[-Wcast-function-type-mismatch]
harness.c:14:24: note: the parameter is called as 'timer_cb' here
```

The plugin compares the signatures Clang itself lowers the two function
types to for the target, so it warns only about casts that change the call.
On wasm32 every pointer, `int` and `long` is an `i32`, a struct is passed by
pointer unless it has a single scalar member, and variable arguments pass
through one pointer. It warns when:

- a cast names a function, through `&`, parentheses or other casts such as
  `(sig_fn)(void *)f`, and the function's own signature differs from the
  destination's;
- a cast converts between two other function-pointer types whose
  signatures differ; or
- a function takes a `void (*)(void)` parameter and casts it to one
  function type, and a call in the same file passes it a function whose
  signature differs from that type's.

Otherwise a cast to or from `void (*)(void)` or an unprototyped type such as
`void (*)()` does not warn, except when the function is variadic: called
without a prototype, it would read a wrong argument list. C programs store
functions as those types and cast them back to the right type before
calling, as OpenSSL's provider tables and libffi's dispatch do; whether a
later cast restores the right type can't be told from one cast. A function
passed through a plain `void *` loses its type entirely, so give callback
parameters their actual function-pointer types.

Until 2026-12 the SDK enabled Clang's `-Wcast-function-type-strict`
instead. It compares C types, so it also warned on casts that keep the Wasm
signature, such as `void (*)(X509 *)` to `void (*)(void *)`, and on every
cast back from `void (*)(void)`. It fired in 55 of 338 registry packages. A
source review of 61 distinct wasm32 diagnostics across basu, Bison, FBDoom,
gperf, nano, SDL2 and SDL3 found one call with a mismatched Wasm signature:
SDL2's test harness registers its no-argument `SDLTest_BailOut` as a timer
callback, which is called with two arguments and expected to return an
integer. The plugin's warning reports that call. It reports nothing in
OpenSSL 4.1, whose build emitted about 686,000 strict warnings (99% of a
525 MB build log), or in Kandelo's libffi port, which emitted 6,289.

Clang's strict warning is still there for a project that asks for it.
`-Wcast-function-type-strict`, or `-Wcast-function-type`, which includes
it, reports every cast between incompatible C function types, as it does
with Clang on macOS, Linux and the BSDs, and `-Werror` makes it fatal. A
cast that traps then gets both warnings.

### Compiler facts for fork instrumentation

Every C/C++ compile also loads the SDK's KandeloCallTypes compiler plugin
(`sdk/src/plugin/`):

```
-Xclang -fsanitize=cfi-icall -Xclang -fsanitize-trap=cfi-icall
-Xclang -flto-unit -Xclang -fwhole-program-vtables
-Xclang -load -Xclang <plugin> -Xclang -add-plugin -Xclang kandelo-fncasts
-fpass-plugin=<plugin>
```

It records facts that the binary alone cannot show and that fork analysis
needs to bound which functions a fork can be on the stack of: the C/C++
function type of every indirect call and every function (clang's CFI type
ids), vtable slots, direct calls, where each indirect call's function was
loaded from, function-pointer casts and untyped-pointer flows seen in the
source, and callbacks registered with standard APIs (`atexit`,
`pthread_create`, `sigaction`, ...). The format is described at the top of
`KandeloCallTypes.cpp`. The plugin records only what the instrumenter reads,
and a call's records leave out the name of the function they are in: C++
names can take tens of kilobytes, so facts can otherwise outgrow the program
and the compiler's own memory.

The facts travel inside each object as a Wasm custom section named
`kandelo.calltypes`, so they follow the object through static archives and
caches. wasm-ld concatenates the sections of every linked object in input
order, so a linked module holds the facts of exactly the code it contains.
Chunks of at least 1 MiB are stored losslessly in zlib frames. Repeating
long C++ names across many records otherwise makes LLVM-sized programs
exceed the linker's signed 32-bit custom-section offsets. The instrumenter
decodes one object chunk at a time and parses the same format-5 records;
plain and compressed objects may appear together in one link. A frame is
the eight bytes `KCTZ\0\0\0\x01`, little-endian 64-bit decoded and
compressed byte counts, then the zlib bytes. The reader rejects malformed
frames, trailing bytes, size mismatches, invalid text, chunks expanding
beyond 512 MiB, and sections expanding beyond 16 GiB. This is storage for
compile-time facts; it changes no guest instructions or runtime ABI.

The CFI flags only produce type information: the plugin records clang's type
tests and deletes them before optimization, so they add nothing to the
generated code. One known exception: when an indirect call comes before the
first use of a string equal to the file's unmapped name (typically
`__FILE__` or `assert()` in a file compiled by a relative path), the string
shares the CFI check's copy, which changes the order and names of that
object's string data and drops the string's DWARF variable.

#### Facts and link-time optimization

With [`-flto`](#link-time-optimization) the linker generates the code, after
inlining calls between files, copying functions into other modules and renaming
file-local ones. Facts written at the compile would describe calls that no
longer exist, and ThinLTO would repeat them in every module that uses the file:
a 24-file test program's facts grew 15 times.

So the compile only prepares them. It records in the bitcode which name and
file each function has in the source, and keeps the facts about the source
itself. Kandelo's `wasm-ld` then runs the same plugin just before it generates
each module's code, which writes one set of facts for the code as it is. A
function that the linker renamed is recorded with both names: the
instrumenter finds it by its name in the linked module, and applies the rules
for its name in the source. The SDK passes the plugin to every link as
`--kandelo-lto-facts=<plugin>`; it does nothing when no object is bitcode.

#### Changes to the code

The plugin makes three deliberate changes to the code that ships, because it
is in every compile: the SDK workarounds
[`unprototyped-call`](sdk-workarounds.md#unprototyped-call),
[`envp-main`](sdk-workarounds.md#envp-main) and
[`common-symbols`](sdk-workarounds.md#common-symbols).

The facts carry no build paths when the compile maps them away with
`-ffile-prefix-map` or `-fmacro-prefix-map`: file names are remapped the
way `__FILE__` is. Anonymous structs and unions are named by the scope and
declarator that use them (`src::<union u>`), not by their source location.
Records are matched across objects by name, and one header reaches
different objects through different paths, so a location in the name would
split one record into several and break that matching.

The SDK builds the plugin on first use, inside `scripts/dev-shell.sh`,
against the LLVM/Clang headers `flake.nix` exports (`KANDELO_LLVM_DEV` and
related variables), and caches it under `sdk/.build/calltypes-plugin/` keyed
by its sources and the compiler. Outside the dev shell, set
`WASM_POSIX_CALLTYPES_PLUGIN` to a plugin built for the same compiler. musl
(`scripts/build-musl.sh`), libc++ and the SDK's link-time glue are compiled
with the plugin too; builds that run clang directly get the cached plugin
from `scripts/calltypes-plugin.sh <clang>`. A compile that requests a CFI
sanitizer itself is left without the plugin, which would otherwise delete
the checks it asked for.

Kandelo's own clang and `wasm-ld` cannot load a native shared library, so the
`clang` package compiles the same plugin sources into them
(`KANDELO_CALLTYPES_STATIC`); `wasm-ld` gets the half that works on LLVM's
representation of the program, and needs no `--kandelo-lto-facts`.
There the SDK passes the same flags without `-load` and `-fpass-plugin`:
activating `kandelo-fncasts` also registers the LLVM passes, through
`CodeGenOptions::PassBuilderCallbacks`, which clang applies immediately after
`-fpass-plugin` plugins. A plugin library built that way and loaded with
`-load` alone produces the same object bytes as the normal library with
`-fpass-plugin`.

**Known gap: precompiled headers.** A translation unit compiled with a
clang precompiled header (`-include-pch`, CMake's
`target_precompile_headers`) gets different AST-side facts than the same
unit compiled from its own includes: some template-related flow facts are
missing and others are added. The LLVM-side facts match. Missing flow facts
could make fork analysis unsound, so builds whose objects feed fork
instrumentation should not use precompiled headers until the plugin handles
them. The `clang` and `rust-llvm` packages disable LLVM's default PCH for
this reason.

**Links.** The SDK optimizes every program that cannot fork with Binaryen's
`wasm-opt` after wasm-ld, unless the build asks for no optimization. The
level is the link command's `-O` option. A command that only links and names
no level gets `-Os`, since many build systems pass `-O2` just to compiles.
A program is left as linked if its link names `-O0` or `-g`, if it holds
DWARF and the link names no level, or if one command compiles and links it
without a level, which means `-O0` to a C compiler. In a package build `-g`
and DWARF do not count, because installing a package discards its DWARF.
`rustc` passes its
`opt-level`, or `-O0` for a build that keeps source lines.

Binaryen inlines and merges functions,
which would move call sites to other functions and make per-function facts
describe the wrong code. So the SDK holds that step back and inspects the
linked module:

- A module that imports `kernel.kernel_fork` (it can fork) keeps its
  `kandelo.calltypes` section and reaches the fork instrumenter as wasm-ld
  wrote it: in the same link inside Kandelo, and afterwards on the build
  machine (see [Where instrumentation runs](#where-instrumentation-runs)).
  No `wasm-opt` runs after instrumenting, because the instrumented
  program's resume map names exact offsets; a package that wants Binaryen's
  optimizations asks for them before
  ([optimization around instrumentation](fork-instrumentation.md#optimization-around-instrumentation)).
- Any other module loses the section and then gets the `wasm-opt` command
  clang scheduled, plus `--skip-pass=constraint-analysis`. Inside Kandelo,
  that includes a program that loads plugins and cannot fork, before the link
  prepares it for them.

At `-Os` and `-Oz` the SDK also stops Binaryen from inlining a large function
into its only caller (`--one-caller-inline-max-function-size=20`), which
saves almost nothing unpacked and makes downloads larger. A link with
`-Wl,--keep-section=name`, which the Rust SDK passes, keeps its function names
and gets no Binaryen inlining at all, so that backtraces show every call.

That run, and the one the instrumenter makes when asked for `--resume
replay`, skip Binaryen's `constraint-analysis` pass, which
Binaryen schedules at `-O3`, `-O4`, `-Os` and `-Oz` since 133. In 133 the
pass aborts on some LLVM 23 output; 134, which the SDK pins, fixes that.
It measured no worthwhile size or speed win on Kandelo's programs, so it
stays skipped until it is re-measured. The skip is a decision to revisit,
not a permanent setting: see the registry entry
[`BINARYEN-133-CONSTRAINT-ANALYSIS`](../tests/runtime-workarounds/BINARYEN-133-CONSTRAINT-ANALYSIS/entry.md)
and [Revisit Binaryen's constraint-analysis pass](future-improvements.md#revisit-binaryens-constraint-analysis-pass).
A recipe that runs `wasm-opt` itself at one of those levels must pass the
same flag.

The guest's `wasm-opt` carries one patch. Unpatched, it hangs when a program may
use so little memory that a later one of its threads finds no room for a stack;
patched, it goes on with one thread. See the registry entry
[`BINARYEN-THREAD-POOL-DEADLOCK`](../tests/runtime-workarounds/BINARYEN-THREAD-POOL-DEADLOCK/entry.md).

Last, the SDK stamps every executable it links (not shared libraries)
with the `kandelo.abi.contract` digest from the glue
directory's `kandelo-abi-contract.txt`, which the host compares with the
running kernel's before it runs the program
([ABI versioning](abi-versioning.md)). `wasm-opt`, the fork instrumenter
and `strip` keep the section. A link whose output already carries another
digest fails rather than restamping it.

Facts and debug information never ship. `install_local_binary` removes
`kandelo.calltypes`, `kandelo.calltypes.code-sha256` and the DWARF
`.debug_*` sections from every artifact it installs. The instrumenter drops
them too, but a module can reach installation without passing through it: a
program that cannot fork is not instrumented, a recipe's own `wasm-opt` can
delete an unused `kernel.kernel_fork` import while keeping the sections, and
a recipe that links with clang or `wasm-ld` directly bypasses the SDK
driver. Function names stay. To debug with DWARF, use the raw link in the
package's build tree.

### Linker flags injected automatically

```
-nostdlib                          # Don't use system libc
-Wl,--no-entry                    # Leave startup sequencing to musl
-Wl,--export=_start               # Export the host-invoked process entry
-Wl,--import-memory                # Memory provided by host
-Wl,--shared-memory                # Enable SharedArrayBuffer
-Wl,--max-memory=4294901760        # Just under 4 GiB, or what the host allows (see below)
-Wl,-z,stack-size=8388608          # 8 MiB main-thread shadow stack (see below)
-Wl,--table-base=3                 # First function-table index (see below)
-Wl,--global-base=1114112          # Data segment start
-Wl,--no-stack-first               # LLVM 22+: preserve stack-after-data layout
-Wl,--allow-undefined-file=<glue>/kandelo-link-imports.txt  # Base host imports and versioned extensions only
-Wl,--export-table                 # Export function table (for dlopen)
-Wl,--export=__stack_pointer       # Required for fork/thread support
-Wl,-u,__kandelo_stack_overflow    # Pull the shadow-stack overflow trampoline
-Wl,--export=__stack_limit         # Per-thread lower bound of the shadow stack
-Wl,--export=__stack_base          # Per-thread upper bound of the shadow stack
-Wl,--export=__stack_check_suspend # Set across longjmp while the pointer moves
-Wl,--export=__kandelo_stack_overflow
-Wl,--export=__tls_base            # Required for TLS
-Wl,--export=__wasm_init_tls       # TLS initialization
-Wl,-mllvm,-wasm-enable-sjlj       # Three code generator options that the
-Wl,-mllvm,-wasm-enable-eh         # SDK's compiles use, for code that the
-Wl,-mllvm,-wasm-use-legacy-eh=false # linker generates from bitcode
-Wl,--kandelo-lto-facts=<plugin>   # Compiler facts for that code
-Wl,--lto-O<n>                     # The link's own -O level, if it has one
-L/usr/local/lib                   # Builds for a Kandelo guest only, after
                                   # the caller's -L (see "Default search
                                   # directories")
```

A link with `-r`, which makes one object of several for a later link, gets only
the code generator options, and no startup code or libraries.

Function pointers are function-table indices. Musl's `SIG_DFL`, `SIG_IGN`
and `SIG_HOLD` are the pointers 0, 1 and 2, and the host dispatches signal
handlers by table index, so executables place functions from index 3. A caller
may raise the base with `-Wl,--table-base=<n>`; the driver reads the last
request from the link, as it does for `-z stack-size=`, and passes that value
in place of 3. A runtime that gives low values a non-pointer meaning uses
this: Swift treats every value below 4096 as a spare pointer representation,
so Swift executables link with `--table-base=4096`. A base below 3, or one
that is not a decimal integer, is a driver error.

Kandelo deliberately uses reactor link mode while retaining the exported
`_start` function. This prevents `wasm-ld` from inserting a constructor call
ahead of libc startup; musl runs constructors only after it has installed the
process environment and secure-execution state.

Programs link with an explicit allowance, not `--allow-undefined`. The file
`libc/glue/kandelo-link-imports.txt` combines the frozen base host imports
with explicitly versioned program extension symbols. `xtask dump-abi` and
`xtask program-extensions` generate it from the shared Rust declarations.
The base-only `kandelo-host-imports.txt` remains the host `env` contract.
Extension imports also require their exact namespace and typed signature;
the driver rejects a bare `env.__kandelo_stack_capture_v1` import even though
the symbol is in the linker allowance. See [program extensions](program-extensions.md).
Any other undefined symbol is a link error naming that symbol, which is how a missing libc
function shows up: at build time, in the package's build log, instead of as an
`Unimplemented import` trap the first time the code path runs. Side modules
(`-shared`) keep `--allow-undefined`, because their undefined symbols are
resolved against the main program at `dlopen` time.

### Signals in programs that compute

A program runs a signal handler when it makes a system call. In
`alarm(1); while (!done) compute();` the handler never runs, and Ctrl-Z does
not stop the program. Link with `-fkandelo-signal-polls` to change that:

```bash
wasm32posix-cc -O2 -fkandelo-signal-polls solver.c -o solver
```

The link then adds a check to every loop, and to calls that recursion could
repeat. The check loads a word that the kernel clears when it has something for
the thread ([`kandelo.signal-poll.v1`](program-extensions.md#signal-poll-version-1)).
If it is clear, the program makes a system call, which runs the handler or
waits while the process is stopped. Handlers may do there what they may do
elsewhere, `fork` and `siglongjmp` included.

The flag goes on the link, and needs no recompiled objects. It works for
memory32 and memory64 programs and in memory groups.

- **Cost.** Code grows and loops get slower. Lua 5.2.4 became 8% larger and ran
  four small benchmarks 15% slower on Node.js 24 (from 9% for sorting to 21%
  for a matrix product). Programs linked without the flag do not change.
- **Loops beside a `sigsetjmp`.** A handler can leave with `siglongjmp` to a
  `sigsetjmp` in the function that was interrupted only where the compiler
  made the code around a call ready for it. The link adds no check to a loop
  in such a function outside that code, and warns with the function's name.
  Move the loop to a function of its own to have it checked.
- **Libraries.** The flag is an error for `-shared` and `-r` links and for
  programs with guest-local continuations. A loop in a library opened with
  `dlopen` gets no checks.
- **libc's system-call code** and what it calls directly get no checks, nor does
  the code that runs before libc is ready.

### Opt-in libraries for unsupported APIs

Some software references an unsupported API on a path it never takes. The SDK
sysroot ships stand-ins for those cases that are **not** linked by default; a
package that accepts the boundary names them explicitly.

| Library | Provides | Behavior |
|---|---|---|
| `-lkandelo-ucontext-unsupported` | `getcontext`, `setcontext`, `makecontext`, `swapcontext` | Writes `<function>: ucontext is not supported on Kandelo` to stderr and aborts (`SIGABRT`). |
| `-lkandelo-mprotect` | `mprotect` | Accepts a request that keeps read and write access (`PROT_READ\|PROT_WRITE`, with or without `PROT_EXEC`) and fails with `ENOTSUP` for one that would remove read or write access; `EINVAL` for unknown protection bits. |

ucontext is unsupported (see `docs/posix-status.md`), so by default a program
that calls it fails to link. Opt in for a program that refers to these
functions only on a path it never takes. The stand-ins abort instead of
returning `-1`/`ENOSYS` because callers such as Zend's ucontext fiber backend
ignore those return values, and would go on to run on an uninitialized context.
A program that needs to switch between stacks can use the SDK's
[guest-local continuations](../sdk/kandelo/continuation/README.md) instead, as
PHP's and Ruby's fibers do. In the SDK inside Kandelo, include
`<kandelo-continuation.h>` and link `-lkandelo-continuation`; `cc` prepares the
program. A paused continuation can only resume on the thread that last ran it
([known limitation](future-improvements.md#let-fibers-move-between-threads)).
Do not link these libraries to make a link error go away unless the program is
known not to depend on the API.

WebAssembly memory has no page protection, so libc.a defines no public
`mprotect` and a program that calls it fails to link; the SDK driver adds a
note naming `-lkandelo-mprotect` to that link error. Link it when the program
uses `mprotect()` only to make memory readable and writable, such as committing
pages of a `PROT_NONE` reservation. A program that relies on `mprotect()` to
make memory read-only or inaccessible (guard pages, write barriers, W^X JITs)
gets `ENOTSUP` from it and must handle that or use another strategy.
Configure, Meson and CMake probe by linking, so they find `mprotect` absent
unless the library is added to their link; `config.site` leaves the check to
them.

A shared library that calls `mprotect()` can link `-lkandelo-mprotect` itself,
and then the programs that use it need nothing. Hide the library's `mprotect`
from them with a version script, so that they still have to ask for their own.

A static library that calls `mprotect()` fails the link of every program that
pulls in the calling archive member, including programs that never reach the
call. Prefer a build option that compiles the protection-dependent feature out
(OpenSSL is built `no-secure-memory`, so its secure heap is unavailable rather
than unguarded). When the library's calls only make memory readable and
writable, record `-lkandelo-mprotect` in the library's own link metadata
(pkg-config `Libs.private`, the CMake link interface, libtool `.la`) so
consumers link it without naming it: Qt6Core and Qt6Qml carry it in their
CMake link interface.

Software that cannot run unless such a request reports success (a fiber pool
that refuses to work without a guard page, an allocator that crashes when
decommit fails) can declare the `mprotect` fiction instead: the request
succeeds without effect, within a declared class and size, and the program
records that it was built that way. Select it with
`--kandelo-fiction=mprotect:...` or `KANDELO_FICTIONS`, or in a package with
`[[fictions]]`; see "Declared fictions" in `docs/package-management.md`.

#### Why an 8 MiB main-thread stack

wasm-ld's default shadow stack is only ~64 KiB. WebAssembly has **no stack
guard page**. The SDK inserts a check on every `__stack_pointer` assignment
instead. If the new pointer would leave that thread's `[__stack_limit,
__stack_base]`, the assignment is not committed and the thread receives
`SIGSEGV` before any store through the bad pointer. A handler installed with
`SA_ONSTACK` runs on the alternate stack and may leave with `siglongjmp` or by
throwing an exception, as a runtime that turns `SIGSEGV` into a language
exception does. Without
one, the process dies with `SIGSEGV`, the same outcome Linux produces when it
cannot push a signal frame. Each pthread has its own window. A side module
(`-shared`) gets the same check: it imports `__stack_limit`, `__stack_base`,
`__stack_check_suspend` and `__kandelo_stack_overflow` from `env`, and the
loader takes them from the program's exports on the calling thread
(`loader_v2::PROGRAM_EXPORTS` in `crates/program-abi`), not through the
program's dynamic symbol index, which leaves `__kandelo_` names out. The engine's
own call stack is a separate limit: running it out is an uncatchable host
trap, not this `SIGSEGV`.

For alternate signal stacks, `SIGSTKSZ` and `sysconf(_SC_SIGSTKSZ)` recommend
16 KiB on both Wasm widths to accommodate libc formatting and its callers.
The kernel accepts stacks of at least `MINSIGSTKSZ` (2 KiB).

The SDK link step (`crates/stack-check`, called from `kandelo-cc`) inserts the
check into programs that cannot fork. Fork-capable programs, and programs
linked with raw clang against the Kandelo libc, get it when they are prepared
(`scripts/run-wasm-fork-instrument.sh`, or the link itself inside Kandelo). An assignment that already has the
check keeps it, so a program that passes through both steps, such as every
Rust binary the SDK's rustc links, has one check per assignment.
Preparation also instruments some programs the link step guarded: one that
maps side modules (rustc and the clang tools do) and a side module itself.
It removes their checks before instrumenting, because its optimizer would
rewrite them past recognition, and inserts them once afterwards. The check
is always inline, with or without debug information. Inserting or removing
it moves the code after it, so both steps move every DWARF code address
(line tables, entries, and range and location lists, in DWARF 4 and 5) with
the code. That keeps `-g` programs' DWARF right for tools that read it, and
keeps the source map that preparation builds from it (`--debug-map`) right
for Rust backtraces and the Rust debugger; preparation also moves that map
with any check it inserts. DWARF that cannot be moved exactly (split or
64-bit DWARF, or compressed or unrecognised `.debug_*` sections) is removed
with a warning that gives the reason.

Code that runs on a stack it allocated itself must move the window with the
pointer. Before it assigns `__stack_pointer` into the new stack, it sets
`__stack_limit` to that stack's lowest address and `__stack_base` to its top.
To switch back, it restores the caller's window first and then the caller's
pointer. Nothing may assign `__stack_pointer` between the two steps.
Otherwise the first assignment into the new stack is rejected as an overflow.
Overflowing the new stack then raises `SIGSEGV` like any other. libc's
`longjmp`, the overflow trampoline and the guest-local continuation
dispatcher ([fork-instrumentation.md](fork-instrumentation.md)) follow the
same order. Upstream Rust
`psm`, which `stacker` uses to grow the stack, does not. The SDK carries a
Kandelo port of `psm` 0.1.21, 0.1.26 and 0.1.32 in `sdk/rust/crate-patches/`.
Package builds, `wasm32posix-cargo` and the in-guest `cargo` apply it to
every project that locks one of those versions (see
[`sdk/rust/README.md`](../sdk/rust/README.md#sdk-owned-crate-ports)).
`ucontext` stays unsupported.

POSIX does **not** mandate a default stack size — it is implementation-defined,
with `RLIMIT_STACK` governing the main thread. We reserve **8 MiB** because that
is the de-facto default soft `RLIMIT_STACK` on Linux/glibc (and macOS), so the
large body of C software written and tested on Linux already assumes it fits
within those bounds. Because a WebAssembly shadow stack cannot grow at runtime,
the reservation is fixed at link time.

Scope and cost:
- **Main thread only.** This default sizes the process's initial shadow
  stack. Threads created via `pthread_create` get their own stacks from
  musl's `__default_stacksize` (128 KiB by default), so the 8 MiB default
  does **not** multiply per thread. A link that requests a size with
  `-z stack-size=` sizes new threads too, up to 8 MiB, as musl does on Linux
  from the `PT_GNU_STACK` header that option writes. Kandelo programs have
  no program headers, so the SDK links `__kandelo_stack_size_requested`
  from libc for such a link, and libc's startup then raises
  `__default_stacksize` to the main thread's size. A thread created with an
  explicit `pthread_attr_setstacksize` keeps that size.
- **At least ~8 MiB of initial linear memory per process.** A larger stack raises
  `__heap_base` 1:1, so each process instance reserves the extra space up front.
  This is per-process; a `fork()`ed child is a separate address space with the
  same configured main stack size.
- The engine's native Wasm call stack (operand stack / call frames) is separate
  and host/engine-managed; it is not part of this linear-memory reservation.

The SDK applies 8 MiB only as a **default**, when the caller made no explicit
request. An explicit request — larger or smaller — is honoured verbatim; a
request below 8 MiB additionally prints a warning. The smaller stack is still
honoured, and overflowing it raises `SIGSEGV` rather than growing or
corrupting `.bss`. The 8 MiB default is the capacity Linux programs usually
assume, not the mechanism that detects overflow. When more than one `-z stack-size=`
operand is present, the SDK resolves them the same way `wasm-ld` itself does:
the last occurrence wins, not the largest.

The driver treats a file whose name it doesn't know as a link input, as other
Unix compilers do, and follows `-x`. For a command with any input that could
end in a link, the driver first asks pinned Clang for a `-###` job trace without injecting executable glue.
Compiler-only traces, including `-fsyntax-only`, dependency generation, and
analyzer jobs hidden in response files, continue without link preparation.
Confirmed executable links get a
second `-###` trace with the complete SDK link inputs, and the SDK scans the
exact `wasm-ld` argument vector Clang emits. This leaves option classification
and ordering in Clang: positional inputs, `-Wl,`, `-Xlinker`, and direct `-z`
transports cannot be misclassified by a duplicate SDK option table. A failed,
missing, or ambiguous linker trace aborts before the real link. These traces are
driver-only invocations and do not compile; they add two Clang processes per
executable link and one for an otherwise-unrecognized compiler-only mode.

Relative lld response paths follow Clang's effective `-working-directory`,
including when that option comes from a top-level Clang response file,
configuration file, or environment override. The SDK reads the driver-owned cwd
slot in the pinned Clang trace and fails before linking if the trace omits or
contradicts that invariant. Debug, coverage, and file compilation-directory
options do not affect linker response resolution.

The pinned LLD 23.1.3 accepts the lld forms `-z stack-size=<bytes>` and
`-zstack-size=<bytes>`. Stack sizes follow LLVM's radix-0 integer syntax:
decimal, leading-zero or `0o` octal, `0x`/`0X` hexadecimal, and `0b`/`0B`
binary.

The SDK expands compiler `@file` arguments before applying its normal target,
flag and glue policy, so Meson/Ninja response-file links obey the same contract
as command-line links. Caller files remain unchanged. Long normalized Clang
commands use a private temporary response file, removed after the invocation,
to stay below host argument-size limits. The SDK also expands any remaining
lld response files, including nested `@file` references, using LLVM's
POSIX response-file tokenization rules. Expansion uses an iterative work stack,
not a nesting cutoff: the driver inspects chains accepted by LLVM and rejects
missing or recursive response files before the real link. To bound hostile or
accidental input, it also rejects an expansion after 4,096 file expansions,
1,048,576 examined tokens, or 64 MiB of decoded response text. These are
explicit resource limits; exhausting one never falls back to the 8 MiB floor.
This keeps quoted or escaped paths distinct from linker options and prevents
object filenames containing `stack-size=` from changing the stack. Bare
`stack-size=<bytes>` tokens, `-z=stack-size=<bytes>`, and options after `--` are
not stack requests. Caller response-file contents are never rewritten.
The SDK accepts LLVM's UTF-8, UTF-16LE-BOM, and UTF-16BE-BOM response
encodings, inside Kandelo as on the build machine.
Invalid spellings stay visible to LLVM so it can reject them; a valid stack
larger than 1 GiB, the SDK's limit for a stack, fails in the driver
instead of being silently replaced by the floor. An explicit request below
8 MiB is honoured verbatim rather than silently raised, with a warning on
stderr naming the hazard; programs such as SpiderMonkey that explicitly need
16 MiB retain that larger reservation the same way. The floor and scanner
live in `crates/kandelo-cc/src/flags.rs`, shared by both SDK builds.

### How much memory a program may use

A program may use as much memory as its host allows. Node allows just under
4 GiB (`maxProgramMemoryBytes`), which is all a 32-bit program can address; browsers allow
1 GiB, or 256 MiB where address space is short. macOS, Linux and the BSDs
don't limit a program by default either. `getrlimit(RLIMIT_AS)` reports the
limit that applies.

To give a program less, link it with a lower limit in bytes, a multiple of
65,536:

```
cc -Wl,--max-memory=1073741824 -o small small.c
```

Programs linked before this became the default carry a limit of 1 GiB until
they are linked again.

### Files linked automatically

When linking an executable (not compile-only), the SDK adds:
- `libc/glue/channel_syscall.c` — syscall dispatcher
- `libc/glue/compiler_rt.c` — compiler builtins: binary128 `long double`
  arithmetic, complex multiply and divide, 128-bit integer division,
  conversions of `__int128` and of binary16 (`__fp16`), `__builtin_powi`, and
  the libatomic calls for atomic objects wider than 8 bytes or not naturally
  aligned, which use address-hashed locks shared by a process's threads
- `libc/glue/cxxrt_entry.cpp` — the C++ runtime's entries (see "C++
  exceptions"), when the link includes libc++abi: the C++ driver adds it, a
  C++ shared library needs it, or the caller names `-lc++abi` or
  `libc++abi.a`
- `sysroot/lib/crt1.o` — C runtime startup
- `libc/glue/dlopen.c` — the dynamic loader, a lazy member a program gets
  when it calls `dlopen`, `dlsym`, `dlclose` or `dlerror`
- `libc/glue/cxxrt.c` — a minimal C++ runtime (`operator new`/`delete`,
  `__cxa_pure_virtual`) for C++ code linked without libc++ and libc++abi,
  as a lazy member (`--start-lib`) after the caller's inputs and the C++
  libraries, so it supplies only what nothing earlier defined. Its throwing
  `operator new` aborts on failure, since there is no exception runtime to
  throw `std::bad_alloc`.
- `sysroot/lib/libc.a` — musl libc

A command that only prints its jobs (`-###`) compiles nothing: the SDK
neither compiles this glue nor builds the compiler plugin. It still runs the
`-###` traces that choose the link's SDK flags, so it prints the link a real
run would make. The printed link names the glue objects in the link's own
temporary directory, where a real link compiles them, as Clang's own `-###`
names the temporary objects of its compile jobs. While Clang prints, that
directory holds empty files in their place, because Clang checks that a
link's inputs exist; it is removed afterwards. Printing a real link's paths,
rather than the glue sources, keeps the output the command a link runs, which
is what a tool that reads `-###` output expects. The compile jobs name the
compiler plugin where a compile builds it. `--version`, `-v`, `-dumpversion`,
`-dumpmachine` and the `-print-*` options, given no inputs, compile nothing
either.

The injected glue and startup objects precede user linker inputs, and the final
musl archive follows them. The SDK preserves user source, object, archive, and
`-l` ordering between those boundaries. This also makes an explicit `-lc`, as
emitted by some Autoconf projects, equivalent to the automatically linked libc
without pulling musl's syscall definitions ahead of Kandelo's glue overrides.

The glue sources are compiled with the SDK's own flags, not the link's, so
most links compile them with the same command. The driver keeps the objects
in `$XDG_CACHE_HOME/kandelo/sdk-glue`, or `~/.cache/kandelo/sdk-glue` when
`XDG_CACHE_HOME` is unset, and later links copy them instead of compiling.
An entry's key covers the SDK identity (the glue sources and headers, libc,
`crt1.o`, the ABI contract, the LLVM directory and the driver), the clang
and plugin files, the exact compile command and the include-path variables
clang reads, so any change compiles the glue again. Without a writable cache
directory the glue is compiled on every link. A link delegated from a guest
(see [Running SDK tools natively](#running-sdk-tools-natively)) uses its
delegation service's own cache instead, so the links of one machine share
their glue.

### stdio read buffering

Kandelo's musl reads a regular file opened read-only through a larger
buffer than upstream musl. The stream starts with musl's 1 KiB `BUFSIZ`
buffer. Once it has read more than that, it calls `fstat` and switches to
a buffer sized to what is left of the file, up to 63 KiB. Each guest
syscall is a round trip between workers, about 40 µs, so a program that
reads a file a few bytes at a time would otherwise spend most of its time
on 1 KiB refills. On a regular file, an `fseek` that lands inside the
buffered bytes moves within the buffer. A seek outside them makes the next refill 4 KiB, and
refills double from there while reading stays sequential. All of a
process's allocated read buffers together stay within 1 MiB; a stream
past that keeps upstream behavior. A file of 1–2 KiB costs one more
syscall (the `fstat`) than with upstream musl. Pipes, terminals,
devices, `r+`/`a+` streams and streams given a buffer with `setvbuf` keep
upstream behavior. `BUFSIZ` and the `FILE` layout do not change.
`libc/musl-overlay/src/internal/kandelo_stdio_impl.h` describes the
policy, and
[the 2026-12-06 measurement](measurements/2026-12-06-stdio-read-buffer.md)
records the syscall counts behind it.

### No STREAMS headers

The sysroot leaves out musl's `<stropts.h>` and `<sys/stropts.h>`, and
`isastream()` with them, so configure finds both headers absent. They
declare System V STREAMS, which Kandelo does not implement.
STREAMS was always optional in POSIX, which marked it obsolescent in
POSIX.1-2008 and removed it in POSIX.1-2024; glibc dropped the header in
2.30, and Linux, macOS and the BSDs never had it. Code that finds the
header assumes STREAMS work. Ruby's pty extension, for example, pushes the
`ptem` and `ldterm` modules onto every new pseudo-terminal when `I_PUSH`
is defined and the target is not Linux, so `PTY.open` failed. Without the
header, such code takes the path it takes on glibc: pseudo-terminals come
from `posix_openpt`, and descriptors pass over Unix sockets with
`SCM_RIGHTS`.

### Sysroot platform libraries

`scripts/build-musl.sh` also installs Kandelo's platform graphics
libraries into the selected sysroot: `sysroot` for wasm32posix and
`sysroot64` for wasm64posix. Pass `--arch wasm64posix` to select the
latter; the default remains wasm32posix. Both widths provision libdrm
through its normal architecture-specific package recipe. `--core-only`
skips libdrm and libgbm when the resolver needs to check libc without
recursively resolving libdrm; it still installs the GL driver. The paths
below use the default sysroot:

| Library | pkg-config name | Purpose |
|---------|-----------------|---------|
| `sysroot/lib/libdrm.a` | `libdrm` | DRM/KMS wrapper entry points and ioctl packing |
| `sysroot/lib/libgbm.a` | `gbm` | GBM device and buffer-object helpers |
| `sysroot/lib/libEGL.a` | `egl` | The Rust EGL 1.5 and OpenGL ES 2.0 driver (`crates/kandelo-gl`) |
| `sysroot/lib/libGLESv2.a` | `glesv2` | The same archive as `libEGL.a` |

The GL libraries are installed with every wasm32 sysroot, `--core-only`
and `--ensure` included, so a fresh worktree's sysroot links GL programs
with no further step and a program needs no package dependency for them.
`scripts/build-gl-driver.sh` builds the driver with
`crates/kandelo-gl/build-archive.sh` and installs it under both names: a
program's ordinary `-lEGL -lGLESv2` (from `egl.pc` and `glesv2.pc`) takes
every member from one copy, because wasm-ld keeps the first archive that
names a symbol. Shared libraries use the driver through the `kandelo-gl`
package instead ([the GL driver as a shared library](#the-gl-driver-as-a-shared-library)).

The driver is a sysroot layer of its own, not part of the musl core. Its
freshness stamp, `sysroot/.kandelo-gl.input-hash`, covers the driver's
Cargo closure through `cargo xtask workspace-closure-sha --crates
kandelo-gl --recipe crates/kandelo-gl/build-archive.sh`, the installer,
the target spec, the pkg-config writer and the Khronos headers the recipe
checks the archive against. A driver edit therefore rebuilds only this
layer, never libc, and the driver is not a global package toolchain input.
A package that links the driver, or whose library adds `-lEGL -lGLESv2` to
its consumers' links, declares the driver's inputs in its `build.toml`:

```toml
inputs = [
  # ...
  "cargo:kandelo-gl",
  "crates/kandelo-gl/build-archive.sh",
  "sdk/rust/wasm32-unknown-kandelo.json",
  "scripts/build-gl-driver.sh",
  "scripts/write-graphics-pkgconfig.sh",
]
```

Package keys fold their dependencies' keys, so a consumer of `sdl2` or
`wlroots`, which declare these inputs, is re-keyed through that dependency
and need not repeat them. The packages that ship the sysroot,
`kandelo-sdk` and `kandelo-sdk-browser-bundle`, declare them too. A driver
edit re-keys these packages and their dependents and no others. The
resolver refuses a program output that imports `kandelo.kgpu.v2`, the
driver's one host import, unless its package or a package it depends on
declares `cargo:kandelo-gl`: without the declaration a driver change would
leave the program's cached build current with the old driver linked in.

The driver is wasm32 only: `sysroot64` has no GL archive, and a wasm64
`-lEGL` fails to link ("unable to find library -lEGL").
`scripts/test-sysroot-gl.sh` checks these properties.

The driver is the only GL in the SDK: the Rust GPU switch deleted the C
`libEGL` and `libGLESv2` stubs. It serves only processes in the memory group that has the GPU, so
a GL program draws when it runs in that group; anywhere else `eglInitialize`
fails with one `EOPNOTSUPP` line. An EGL window on a GBM surface renders
directly into each frame's kgpu buffer object, which libgbm hands out
through its window hooks (see "Windows, EGLImages and zero on fault" in
[the architecture](architecture.md#windows-eglimages-and-zero-on-fault)).
CPU-facing WRITE/LINEAR/CURSOR windows cannot supply EGL render targets and
are refused at surface creation.

Each GBM device retains its own close-on-exec alias of the caller's DRM
file. `gbm_device_get_fd` still returns the caller's original descriptor.
Buffer objects and GBM surfaces hold independent device references, so
withdrawing the public device and reusing the caller's descriptor cannot
redirect their DRM operations. The private alias closes when the final
owner retires.

Programs should reference these through the matching SDK pkg-config
wrapper (`wasm32posix-pkg-config`, or `wasm64posix-pkg-config` for libdrm
and GBM), for example:

```bash
wasm32posix-cc -D_DEFAULT_SOURCE \
  $(wasm32posix-pkg-config --cflags libdrm gbm egl glesv2) \
  app.c \
  $(wasm32posix-pkg-config --libs gbm libdrm egl glesv2) \
  -lm -o app.wasm
```

These libraries are part of the sysroot contract. They are not standalone
package dependencies and they are not outputs of the kernel package. A package
that links against them should declare the package's resulting executable or
VFS image as its output, and include the relevant sysroot/glue sources and
build scripts in `build.toml.inputs` so binary cache keys change when the
library ABI or implementation changes. Their pkg-config metadata derives its
prefix from the `.pc` file location, so copying or mounting the complete
sysroot at a different host path preserves the emitted include and library
paths.

### Pthread slot limit

Executable builds also declare the process's pthread concurrency limit through the exported `__wasm_posix_thread_slots` function:

- `--kandelo-thread-slots=N` or `--wasm-posix-thread-slots=N` emits an explicit declaration. `N` may be `-1` to use the host default, `0` to allow no pthreads, or a positive exact concurrent pthread count.
- If the flag is omitted, the SDK emits `0` only when it can conservatively prove the link has no thread creation, dynamic libraries, `dlopen`, or uncertain runtime pthread use.
- Otherwise the SDK emits `-1`, so the host uses its configured default. The built-in default is 1024, an intentionally arbitrary high limit meant to avoid pthread availability problems for most programs now that slots are reserved on demand. Hosts can lower or raise it by creating the kernel worker with `defaultThreadSlots`.

The count is a resource limit, not a static memory slab reservation. The kernel reserves each pthread control slot when a thread is created and reuses the slots of exited threads within the same process. Beyond the limit `pthread_create()` fails with `EAGAIN`.

### How system calls reach the kernel

An executable's syscall glue, wasm32 or wasm64, writes each request into the thread's channel and hands it to the host through the `kandelo.syscall-submit.v2` import ([program extensions](program-extensions.md)). The host decides how it travels: over the channel to the kernel Worker, or, by default for a wasm32 program, through the Worker's own [in-thread kernel](in-thread-kernel.md). Nothing in the build selects the path.

### Flags silently ignored

These flags are common in build systems but irrelevant for Wasm (the
[`elf-link-flags`](sdk-workarounds.md#elf-link-flags) workaround):
- `-fuse-ld=lld` (the SDK always links with its own lld)
- `-lpthread` (pthread symbols are provided by musl's `libc.a`)
- `-fPIE`, `-pie` (no position-independent executables in Wasm)
- `-lrt`, `-lresolv`, `-lm`, `-lcrypt`, `-lutil` (all in musl libc.a)
- `-Wl,-Bsymbolic`, `-Wl,-z,noexecstack`, `-Wl,-z,text`, `-Wl,-z,relro`,
  `-Wl,-z,now`, `-Wl,-z,nocopyreloc`
- `-Wl,-rpath-link,*`, and `-Wl,-soname,*` for a program
- `-Wl,--no-undefined`, `-Wl,-z,defs`, `-Wl,-z,lazy`,
  `-Wl,--allow-shlib-undefined`, `-Wl,--no-allow-shlib-undefined`
- `-Wl,--enable-new-dtags`, `-Wl,--disable-new-dtags`, `-Wl,--eh-frame-hdr`,
  `-Wl,--sort-common`, `-Wl,--copy-dt-needed-entries`,
  `-Wl,--no-copy-dt-needed-entries`
- `-Wl,--start-group`, `-Wl,--end-group` (wasm-ld rejects them; like ELF lld it
  resolves archive members regardless of command-line order)
- `-lgcc_s` (no shared libgcc; intrinsics come from the compiler runtime)

## Autoconf Projects

The compiler drivers preserve `-pthread` so Clang supplies its standard
thread-aware compilation semantics, including defining `_REENTRANT`. The
separate `-lpthread` link flag remains an accepted no-op because Kandelo's musl
provides pthread symbols through `libc.a`.

Use `wasm32posix-configure` to run `./configure` with the correct cross-compilation settings:

```bash
cd /path/to/project
wasm32posix-configure
make
```

This sets:
- `CC=wasm32posix-cc`
- `CXX=wasm32posix-c++`
- `AR=wasm32posix-ar`
- `RANLIB=wasm32posix-ranlib`
- `NM=wasm32posix-nm`
- `STRIP=wasm32posix-strip`
- `--host=wasm32-unknown-kandelo-musl`
- `--build` (auto-detected from host system)

It leaves `CFLAGS`, `CXXFLAGS` and `LDFLAGS` as you set them. As in any
autoconf build, configure applies its default `-g -O2` only when `CFLAGS`
is unset; an exported empty `CFLAGS` means no optimization. Build with
optimization, since a program built at `-O0` runs noticeably slower. For a
project that doesn't use autoconf, set the level yourself, for example
`-DCMAKE_BUILD_TYPE=Release` for CMake, `--buildtype=release` for Meson,
or `-O2` in `CFLAGS` for a plain Makefile.

The wasm64 wrapper selects `wasm64-unknown-kandelo-musl`. For a project
that invokes `configure` directly, `wasm32posix-configure --print-host`
reports the same host name without running configure. Bash's normal
`host_os` configuration supplies `$OSTYPE`. Both architectures use the
Kandelo musl sysroot and their corresponding LLVM Wasm code-generation
target.

The host name gives the kernel and the C library, `kandelo-musl`, as GNU
config names Linux systems `linux-gnu` and `linux-musl`. Autoconf and
gnulib tell a musl C library only from a host matching `*-musl*`, so
gnulib's musl-specific code and test expectations apply on Kandelo. A
host case written for the kernel alone should match `*-kandelo*`.
`config.sub` also accepts the older `wasm32-unknown-kandelo` and
`wasm32-kandelo` spellings and writes them in full as
`wasm32-unknown-kandelo-musl`.

The package source staging helper adds Kandelo recognition to bundled
GNU `config.guess` and `config.sub` in the private source copy. For other
source checkouts with older helper scripts, run
`python3 sdk/src/refresh-gnu-config.py /path/to/source` before configuring.
Refresh any copies introduced later by a source overlay or by host
Autotools before configuring for Kandelo.

`sdk/config.site` sets gnulib's display name to `Kandelo`. GNU coreutils
prints it for `uname -o`, and the kernel returns `Kandelo` as the `uname(2)`
sysname at run time.

Some upstream build systems tie a platform name to specific behavior.
CPython still selects its WASI cross-build profile, and the legacy
SpiderMonkey shell uses Mozilla's Linux-musl profile. The newer
SpiderMonkey core recipe has a Kandelo profile. The deferred Erlang and
Qt recipes still use their WASI and Linux profiles, respectively. Perl
targets Kandelo and retains `linux` in `$^O` for CPAN compatibility.
FFmpeg selects `--target-os=none` to probe individual capabilities.
OpenSSL selects its `linux-generic32` or `linux-generic64` build profile
according to the selected address width.

The driver replaces a caller's `--target` when it names this same target:
the `wasm32-unknown-kandelo-musl` host name and its older
`wasm32-unknown-kandelo` spelling, the `wasm32-unknown-linux-musl` and
`wasm32-linux-musl` musl compatibility tuples from configure scripts, and
`wasm32-kandelo-musl`, the short Kandelo target name that the D, Swift and
Zig toolchains pass when they compile C and C++ runtime sources. The `wasm64` spellings work the same way for `wasm64posix-cc`.

The wrapper also loads `sdk/config.site`. That file is authoritative for
shared target facts that cross-compilation cannot discover reliably, including
functions present in the Kandelo musl sysroot. It says a header or function is
absent only when Kandelo refuses it (below). Add reusable sysroot availability
facts to `config.site` instead of duplicating them across packages. An explicitly exported
`CONFIG_SITE` overrides the SDK default.

The developer SDK image installs the same file at
`/usr/lib/kandelo/wasm32posix/config.site`. A build inside Kandelo that points
`CONFIG_SITE` there skips every check the file answers; configure otherwise
starts a guest process for each check, and each compile or link check costs
seconds. Inside Kandelo configure runs natively and `WASM_POSIX_TARGET_ARCH`
is unset, which the file reads as wasm32, the arch of Kandelo's own compiler.
Every answer must therefore hold for a native build as well as a cross build.

An answer belongs in `config.site` only when it is a fact about Kandelo, the
same for every package that asks: header presence (what the compiler finds),
function availability (what links, `AC_CHECK_FUNC`'s test), type sizes and
alignments, and measured run-test results. Answers that depend on the package,
its build directory, its options, its own headers and libraries, compiler flags
or the user's environment stay out: `ac_cv_path_*`, `ac_cv_prog_*`,
`ac_cv_lib_*`, `ac_cv_search_*`, declarations that feature macros select, and
compiler identity. A library's presence (`ac_cv_lib_crypto_*`) is a fact about
one build, and a recipe that needs it sets it itself.

`config.site` never answers "no" for a header or function the bare SDK lacks.
Configure finds that absence itself, and its link or header check is cheap in
a cross build. A preset "no" would override whatever the package supplies: a
dependency (`termcap.h` and `tgetent` come from ncurses for bash, `zlib.h`
from zlib), an opt-in SDK library (`-lkandelo-mprotect`,
`-lkandelo-ucontext-unsupported`), or a declared fiction. The only "no" left
is for a function configure's check would wrongly find: `process_vm_readv`
links, but the kernel returns ENOSYS. It is listed under `hand_answer` in
`sdk/autoconf-probes.toml` with that reason, and `check-sdk` rejects any "no"
the bare SDK gives anyway. Inside Kandelo each such check starts a guest
process, so a package that asks for many absent functions configures more
slowly there; that cost does not justify a wrong answer.

Run-test answers are measured, not written by hand. A run-test compiles a
small program and runs it to learn how the target behaves, which a cross build
cannot do, so Autoconf and gnulib fall back to guesses tuned for Linux and
glibc. A wrong guess either hides a Kandelo bug (gnulib trusts a broken
function) or swaps in a replacement built on Linux-only behavior. GNU
`chmod -R` failed on every file and symlink for that reason: gnulib guessed
that `fchmodat` was broken and used an emulation that needs Linux `O_PATH`
symlink descriptors. `xtask autoconf-probes update` runs the configure
scripts of the packages in `sdk/autoconf-probes.toml` with every test program
executed on Kandelo itself (a booted kernel, the canonical rootfs, an
unprivileged user, a fresh directory in tmpfs), and writes the answers into the
generated block of `config.site`. A measured variable may appear only in that
block, and package recipes must not export their own value for it.

The same configure runs compute SDK facts: `ac_cv_header_*`, `ac_cv_func_*`
link checks, `ac_cv_sizeof_*` and `ac_cv_alignof_*`. The tool drops every
hand-written fact from the measurement's copy of `config.site`, so configure
computes each one live. A header or function answer counts only when it is
"yes" and the bare SDK gives the same answer: the header is in the compiler's
include path, or the function links with `AC_CHECK_FUNC`'s test program and no
library but the SDK's. That excludes a "yes" that came from the package's own
headers or libraries (ncurses' `-I../include`, nano's `-lncursesw`). It also
excludes every "no": a header or function the bare SDK lacks can come from the
asking package's dependencies, as `termcap.h` and `tgetent` come from ncurses
for bash, so a "no" describes one build, not Kandelo. A variable excluded once
is excluded for every package. A size every measuring package
agrees on counts. Checks that reuse the prefixes for something else
(`ac_cv_func_getpgrp_void`, `ac_cv_header_stat_broken`) are not link or header
checks and are not recorded as facts. Facts that `config.site` does not answer
by hand go into the generated block after the run-test answers; a hand-written
fact is compared with what the runs measured instead.

The generated block records a digest of what it was measured on: the package
toolchain inputs (SDK, libc, build environment), the kernel's Cargo closure,
the Node host, the probe harness, the hand-written answers in `config.site`
that the measurement keeps (not the SDK facts it drops, comments or the block
itself), and the manifest's packages and lists other than `hand_answer`. A measured
"no" (`gl_cv_func_getcwd_succeeds_beyond_4k=no`) is true of that Kandelo and
may stop being true when the kernel or libc improves, so
`scripts/autoconf-probes.sh check-sdk` fails once the digest no longer
matches, until the block is measured again. The canonical rootfs the probes
run in is not part of the digest.

Run `scripts/autoconf-probes.sh check` after changing the kernel, libc or SDK.
It measures again (both targets, two hours or more, so run it under
`scripts/agent-job`) and fails when the block no longer matches, or when a
hand-written answer disagrees with what Kandelo measures: either a regression,
or a fix whose new answer should be reviewed and committed with
`scripts/autoconf-probes.sh update`. `scripts/autoconf-probes.sh check-sdk`
checks every header and function answer in the file, generated or hand-written,
against the bare SDK in a few minutes, rejects a "no" the bare SDK gives
anyway, and compares the block's measured inputs with the current ones; it
needs only the SDK and both sysroots.
A hand-written answer that deliberately differs is listed under `hand_answer`
in `sdk/autoconf-probes.toml` with its reason (`sigsetjmp` is a macro, so it
never links by that name; `process_vm_readv` links but the kernel returns
ENOSYS). A variable whose answer depends on the package but whose name a shared
answer would fill is listed under `package_dependent`.
`scripts/autoconf-probes.sh measure PACKAGE` compares one package's answers
with `config.site`. Add a package to the manifest when its configure script has
run-tests or SDK checks the others lack. A manifest entry's `env` is
configure's environment as the build script sets it; a value may name
`${WASM_POSIX_DEP_<NAME>_DIR}` for a library in the package's `depends_on`,
which the tool resolves per target as a build does. A package is measured only
on targets every such library lists in its `arches` (nano needs ncurses, built
for wasm32 only), and its answers apply only there. A measured "no" is still
the truth: gnulib then uses its replacement, and the underlying gap belongs in
[POSIX status](posix-status.md) or a fix.

Two kinds of variable stay out of the block. One measured only on some targets
(gnulib skips the `calloc (0, n)` test on wasm32 because it replaces `calloc`
there anyway) keeps a hand-written fallback below the block. One whose test
changed between gnulib versions, so packages disagree on the same Kandelo, is
listed under `version_dependent` in the manifest with the reason. A third kind
is never recorded at all: a test that passes or fails on timing (gnulib's
`pthread_sigmask` unblock test races a background `sleep 1; kill` against
its own `sleep 2`), listed under `timing_dependent`. A recipe
that writes its own site file and sets `CONFIG_SITE` (Ruby, Erlang) bypasses
`config.site` entirely and is not covered.

An availability answer must agree with the kernel as well as the sysroot. For
example, `config.site` reports `mremap` and `madvise` present because they link
and the kernel implements them; the limits that remain (`mremap` refuses to
grow a `MAP_PRIVATE` file mapping, and `madvise` refuses advice it cannot carry out) are listed
in [POSIX status](posix-status.md).

Dynamic loading needs no preset. Musl's `libc.a` carries weak `dlopen`/`dlsym`
stubs that only report that dynamic loading is unsupported, but the SDK links
its loader ahead of them into any program that calls the dlfcn functions, so a
configure result of `none required` selects working functions.

### Example: building dash

```bash
cd /tmp
git clone https://git.kernel.org/pub/scm/utils/dash/dash.git
cd dash
autoreconf -i
wasm32posix-configure --enable-static
make
# Output: src/dash (Wasm binary)
```

## CMake Projects

Use the SDK's cross toolchain, `sdk/cmake/kandelo-toolchain.cmake` for wasm32
or `sdk/cmake/kandelo-wasm64-toolchain.cmake` for wasm64. Both set
`CMAKE_SYSTEM_NAME=Kandelo` and `UNIX=1`. CMake discovers the target's
pointer size and gives executables a `.wasm` suffix.

```bash
KANDELO_REPO=/path/to/kandelo
source "$KANDELO_REPO/sdk/activate.sh"
export WASM_POSIX_SYSROOT="$KANDELO_REPO/sysroot"
cmake -S . -B build -DCMAKE_TOOLCHAIN_FILE="$KANDELO_REPO/sdk/cmake/kandelo-toolchain.cmake"
cmake --build build
```

For wasm64, select the wasm64 toolchain and set `WASM_POSIX_SYSROOT` to
`"$KANDELO_REPO/sysroot64"` or your private wasm64 sysroot.

The toolchains link CMake's `try_compile` probes as executables. The SDK
reports an unresolved function as a link error, so CMake's function and
library checks can distinguish available symbols from missing ones. Run
probes still require an emulator or a verified target answer.

The SDK is the sole owner of the executable link contract used by recipes.
Recipes that use these toolchains declare the entry file,
`kandelo-toolchain-common.cmake`, and `Platform/Kandelo.cmake` in their build inputs.

### Example: building Redis

```bash
cd /tmp
curl -LO https://github.com/redis/redis/archive/7.2.7.tar.gz
tar xzf 7.2.7.tar.gz
cd redis-7.2.7

# Redis uses plain Makefile, not CMake
make CC=wasm32posix-cc AR=wasm32posix-ar RANLIB=wasm32posix-ranlib \
     MALLOC=libc SERVER_CFLAGS=
# Then run `wasm-fork-instrument` on the linked output (see "Fork
# instrumentation" below). No special LDFLAGS are needed — the tool
# auto-discovers fork-path functions; there's no onlylist to pass.
```

See `packages/registry/redis/build-redis.sh` for the complete build script.

## Meson Projects

The dev shell provides `meson`, and the SDK ships one cross file per target
that points Meson at the target instead of the build machine:

```bash
source sdk/activate.sh   # or run inside scripts/dev-shell.sh
PKG_CONFIG_PATH=<dep-prefix>/lib/pkgconfig \
  meson setup --cross-file sdk/meson/wasm32posix.ini build
ninja -C build
```

| Cross file | Wrappers | `cpu_family` / `cpu` | Data model | Sysroot |
|---|---|---|---|---|
| `sdk/meson/wasm32posix.ini` | `wasm32posix-*` | `wasm32` | ILP32 | `sysroot` |
| `sdk/meson/wasm64posix.ini` | `wasm64posix-*` | `wasm64` | LP64, memory64 | `sysroot64` |

Both use the SDK wrappers as their `[binaries]`, so the compile and link
contract is the same as every other build path. They declare
`system = 'linux'`, `endian = 'little'` and the `cpu_family` above (the same
musl/POSIX identity `sdk/config.site` and the CMake toolchains use; it does
not define `__linux__`), set `needs_exe_wrapper = true`, build static
libraries, and disable `b_lundef`/`b_asneeded`/`b_pie`. They deliberately do
not set `sys_root`: Meson would export `PKG_CONFIG_SYSROOT_DIR`, which
corrupts the absolute-prefix `.pc` files. The two files differ only in the
wrapper names and the cpu identity; everything architecture-specific beyond
that comes from the wrapper.

Meson has no cross-file property for pointer width. `cc.sizeof()` and
`cc.alignment()` are compile-only probes through the wrapper, so under
`wasm64posix.ini` they report 8 for `long`, `size_t` and pointers without
running anything. A wasm64 executable links against `sysroot64`, imports a
shared 64-bit (`i64`) `env.memory`, and exports `__abi_version` like a wasm32
program. Build that sysroot first with
`scripts/build-musl.sh --arch wasm64posix`.

A package recipe should not name either file. `kandelo_package_prepare_build_roots`
selects the one that matches the resolver's target architecture as
`$KANDELO_PACKAGE_MESON_CROSS_FILE` (see "Recipes build only in their work
root" in `docs/package-management.md`).

Two options keep dependency resolution on the package path:

- `prefer_static = true` — Kandelo has no shared libraries, so every
  `dependency()` lookup is static and pkg-config runs with `--static`. That
  pulls each package's `Requires.private`/`Libs.private` (cairo needs pixman,
  fontconfig needs libxml2), so `PKG_CONFIG_PATH` must cover the full
  transitive dependency closure, not just the direct dependencies. A
  package recipe gets that closure from the resolver as
  `WASM_POSIX_DEP_PKG_CONFIG_PATH` (see `packages/registry/cairo` and
  `packages/registry/pango`), and declares `meson`/`ninja` as
  `[[host_tools]]`.
- `wrap_mode = 'nofallback'` — a `dependency()` that misses fails the
  configure instead of silently downloading and building an upstream
  subproject (Meson "wrap") in place of the resolver-provided package.

Meson's feature probes are link tests. They report missing functions as
missing because every executable link is strict: the SDK leaves undefined only
the imports the host provides (`libc/glue/kandelo-host-imports.txt`), so a bare
`cc.has_function()` is truthful.

Meson and Ninja also run inside Kandelo, for native builds there without a
cross file; see [GNU build tools](#gnu-build-tools).

## Fork instrumentation (`wasm-fork-instrument`)

**Persistence warning:** user-built forking programs cannot currently be
upgraded automatically. Fork instrumentation is versioned but not yet stable;
an incompatible Kandelo release may require rebuilding your program with the
current SDK. Keep your source and build instructions. Failed admission
preserves the executable rather than rewriting it. See
[staged fork compatibility](persistent-program-compatibility.md#staged-fork-compatibility).

Programs that call `fork()` or fork-like APIs need the in-tree
`wasm-fork-instrument` tool to save/restore the Wasm call stack across fork.
Fork-like APIs include `vfork()`, `_Fork()`, shell pipelines, command
substitution, `system()`, `popen()`, and helper processes implemented through
fork.

This step is mandatory for fork-using programs. Do not use Binaryen Asyncify,
do not tolerate missing instrumentation, and do not publish binaries that
export legacy `asyncify_*` symbols.

### Where instrumentation runs

**Inside Kandelo,** the SDK instruments a fork-capable executable as it
links it, so a build can link a program that forks and run it straight
away, as `make` does with its test and helper programs. It does the same
for a program that uses [guest-local continuations](../sdk/kandelo/continuation/README.md)
but cannot fork, because they suspend through the same code. The result is
the same bytes `wasm-fork-instrument program.wasm -o program.wasm` writes
with its default options: the driver and that command run one library pipeline
(`fork_instrument::pipeline::prepare_executable`). A link the build
machine runs for the guest ([Running SDK tools natively](#running-sdk-tools-natively))
does the same in the native driver, to the same bytes. Shared modules, and
executables that can load them, are also prepared at link inside Kandelo,
with the settings a plugin host needs rather than the command's defaults
(`prepare_dynamic_link` in `crates/kandelo-cc/src/driver.rs`; see
[With dynamic loading](#with-dynamic-loading-dlopen)).

`KANDELO_CC_DEFER_FORK_INSTRUMENTATION=1` leaves a fork-capable executable
as wasm-ld wrote it instead, as the build machine's SDK does; the program
cannot run until something instruments it. A value other than `1` or empty
is an error. Package builds inside Kandelo set it
([Building inside Kandelo](package-management.md#building-inside-kandelo)),
because `install_local_binary` instruments their programs with the
recipe's fork settings and needs raw programs for
[fork optimization profiles](package-management.md#fork-optimization-profiles). The
SDK's rustc sets it too, because it instruments the programs it links itself,
keeping their names and source lines.

**On the build machine,** the SDK leaves a fork-capable program as wasm-ld
wrote it: a package recipe may run passes before instrumentation (local-root
spills, shared-memory derivation, fork profiles), and `install_local_binary`
instruments the result. Outside the package system, run the instrumenter
yourself:

```bash
# Compile normally
wasm32posix-cc program.c -o program.wasm

# Do not run wasm-opt here. The SDK leaves a fork-capable link unoptimized
# on purpose: its kandelo.calltypes facts describe the functions as linked
# (see "Compiler facts for fork instrumentation").

# Apply fork instrumentation. Auto-discovers fork-path functions via
# call-graph analysis from the kernel.kernel_fork import — no onlylist
# file needed. The wrapper builds the tool if tools/bin is absent.
"$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" program.wasm -o program.wasm.instr
mv program.wasm.instr program.wasm
```

Do not run `wasm-opt` on the result: the code that resumes a fork is
generated from exact offsets the tool recorded
([on-demand resume](fork-instrumentation.md#on-demand-resume)).

In a program that can fork, the tool emits seven `wpk_fork_*` exports that
the host runtime drives during fork. Programs that use neither fork nor guest-local continuations can skip
this step entirely, but a program that reaches `kernel_fork` without
complete `wpk_fork_*` instrumentation is invalid.

See [`docs/fork-instrumentation.md`](fork-instrumentation.md) for the
exported ABI, save-buffer format, and the dispatch-scheme decisions.

## Inspecting build output

In the dev shell, `cargo xtask wasm-indirect-call-report FILE.wasm [FILE.wasm ...]`
produces one JSON record per linked module. Add `--show-compatible` before the
paths to include the compatible targets for auditing. Each record counts indirect-call
groups (caller, table and expected type), groups with a resolved target, and
resolved paths. Several paths can reach the same group. A finding gives
the caller and target function indices, table slot, expected and actual Wasm
type indices, and the evidence for the slot. Findings are informational.

The prototype recognizes a literal slot, a literal final argument carried
through one direct call, and an immediate store and reload at the same
constant address. A finding describes what happens if execution follows that
path with the table's initial binding. Exported tables can be changed by the
embedding host, and another thread can replace a value in shared memory.
The report skips dynamic-linker, imported and guest-written tables. Callbacks
stored on a heap list, including Toybox's exit handlers, can remain unresolved.
A module with zero findings can still trap.

Two overlapping samples of packaged wasm32 executables at `d4b37e705b`
were deduplicated by content within each sample. The registry sample includes
every published program of at most 2 MiB present when the sample was taken.

| Sample | Executables | Indirect-call groups | Groups with a resolved target | False positives / verified compatible paths |
| --- | ---: | ---: | ---: | ---: |
| Partial shell build | 40 | 1,323 | 25 | 0 / 25 |
| Registry build, programs up to 2 MiB | 126 | 126,633 | 71 | 0 / 246 |

Independent WABT disassembly and table dumps confirmed the slot, caller and
target type for every resolved path. Neither sample produced a mismatch,
so precision among naturally occurring alerts is unknown. A separate SDK-built
terminal test guest produced one finding. Correcting its handler parameter
removed the finding at that same table slot.

SDK output is WebAssembly, not ELF. The Kandelo shell carries two sets of
tools for reading it: LLVM's binary tools (`objdump`, `nm`, `ar`, `size`,
`strip`, `llvm-readobj`, ..., from the `clang` package) and `wasm-tools`.
On the build machine the dev shell provides the same LLVM tools as
`llvm-objdump`, `llvm-nm` and so on; `wasm-tools` is only in the Kandelo
shell. Which to use depends on the file:

| Task | Use | Notes |
|---|---|---|
| Symbols and relocations of a `cc -c` object | `objdump -t`, `objdump -r`, `nm` | `wasm-tools dump` decodes the same linking records, but as raw entries |
| Members of an archive | `ar t`, `nm` | |
| Section list | `objdump -h` or `wasm-tools objdump` | Both list every custom section, including `kandelo.*` |
| Disassembly of a program that was not fork-instrumented | `objdump -d` or `wasm-tools print -p` | |
| Disassembly of a fork-instrumented program | `wasm-tools print -p` | See below |
| A side module's `dylink.0` (memory and table sizes and its other entries) | `wasm-tools dump` | The LLVM tools name the section but do not decode it |
| Whether a module is valid | `wasm-tools validate` | |
| Remove debug information | `strip` | See below |

**`objdump -d` is incomplete on fork-instrumented programs.** LLVM's Wasm
disassembler knows only the instructions LLVM generates. Fork
instrumentation runs after the link and adds valid instructions LLVM never
emits, such as `ref.null noexn`, `ref.as_non_null`, `table.init` and
`elem.drop`; `objdump -d` prints each as `<unknown>` and continues.
`bash.wasm`, for example, has 160 of them. The program is valid and runs;
only the listing is incomplete. `wasm-tools print -p` decodes every
instruction and prints each one's byte offset as a comment, so the same
offsets can be compared with `objdump` output. Object files from `cc -c`
are not instrumented, so `objdump` reads them completely.

**Stripping.** `strip` (`llvm-objcopy` in strip mode) removes debug, `name`
and `producers` sections. It keeps `dylink.0` and the `kandelo.*` sections,
which name the libraries a file needs and hold its ABI stamp and fork data, so
a stripped program or shared library loads as before. The build machine's own
`llvm-strip` removes them; pass it `--strip-debug`.
`wasm-tools strip` removes every custom section except `name` by default,
including the ABI stamp and the fork-instrumentation metadata. The kernel
then runs the program as an unstamped legacy binary, with a warning. Use
`strip` unless you mean to remove Kandelo's sections.

There is no plain `readelf`. On Wasm, `llvm-readobj` answers ELF questions
such as `readelf -d` (`NEEDED`, `SONAME`) with empty output and exit 0, so a
script that runs `readelf` would conclude a program has no dependencies.
`llvm-readobj` and `llvm-readelf` are installed for explicit use.

## Environment Variables

| Variable | Purpose |
|----------|---------|
| `WASM_POSIX_LLVM_DIR` | Path to LLVM bin directory |
| `WASM_POSIX_SYSROOT` | Override sysroot path (default: `<repo>/sysroot`) |
| `WASM_POSIX_GLUE_DIR` | Override glue directory (default: `<repo>/libc/glue`) |
| `WASM_POSIX_CALLTYPES_PLUGIN` | Use this prebuilt KandeloCallTypes plugin instead of building one; it must be built for the same compiler |
| `WASM_POSIX_SDK_ROOT` | The SDK directory the native driver keeps its plugin cache and `config.site` in (default: the `sdk/` directory holding `.build/bin/kandelo-cc`) |
| `KANDELO_CC_DEFER_FORK_INSTRUMENTATION` | `1`: a link inside Kandelo leaves a fork-capable executable uninstrumented, for the package installer (see [Where instrumentation runs](#where-instrumentation-runs)) |

## Go Programs

See [Build and run a Go program](go.md) for experimental pure-Go
cross-compilation and in-guest builds.

## Running Programs

### Node.js

```bash
# Using the example runner (handles fork, exec, threads)
npx tsx examples/run-example.ts program.wasm [args...]

# Or use the host API directly
node --experimental-strip-types your-script.ts
```

### Browser

See the [Porting Guide](porting-guide.md) for preparing browser-facing package images.

## Tips

- **Use `-pthread` when the build requires it**: The SDK forwards it to Clang
  for standard compiler semantics such as `_REENTRANT`; pthread symbols still
  come from musl's `libc.a`.
- **Use `-O2` or `-Os`**: Unoptimized Wasm is significantly slower and larger.
- **Check build script examples**: `packages/registry/` contains complete build scripts for 12 real-world libraries including autoconf, CMake, and plain Makefile projects.
- **For fork support**: Run `scripts/run-wasm-fork-instrument.sh` as the final
  post-link step. Without complete `wpk_fork_*` exports, fork-using programs
  are invalid.
- **For DRM/KMS/EGL/GLES programs**: Rebuild the selected sysroot with
  `scripts/dev-shell.sh bash scripts/build-musl.sh --arch wasm32posix`
  (or `--arch wasm64posix`) if `libdrm`, `libgbm`,
  `libEGL`, or `libGLESv2` is missing. `./run.sh setup` (and the deprecated
  `build.sh` delegator) checks musl freshness, which covers the GL driver,
  and refreshes libdrm and libgbm through their own build stamps. EGL and
  GLES are wasm32 only.
- **Memory limit**: Default max memory is 1GB (16384 pages). Processes start with a smaller computed shared memory and grow on demand up to `maxMemoryPages`.

## Compile inside the base shell

The `browser-main-shell` product registers the compiler tools as lazy
references in `shell.kandelo-disk`. Opening a compiler or SDK file fetches
`kandelo-sdk.zip` once and materializes the complete toolchain under
`/usr`. Shell startup does not fetch the ZIP. Its compressed byte count
and SHA-256 are recorded in the shell image and verified on download.

The ZIP is the declared output of `kandelo-sdk-browser-bundle@23.1.3`.
It contains the source-built `clang@23.1.3` tools, matching Clang resource
headers, musl and libc++ sysroot, syscall glue, the SDK driver
(`kandelo-cc`) and Binaryen's `wasm-opt`. The five
LLVM tools live in `/usr/lib/llvm/bin`. The driver lives in `/usr/bin`
under every SDK tool name (`wasm32posix-cc`, `wasm32posix-c++`,
`wasm32posix-ar`, ..., `wasm32posix-configure`) and as `cc`, `c89`, `c99`,
`c++`, `clang` and `clang++`. Build tools that look for the platform compiler
as `clang` or `clang++` get the same driver as `cc` or `c++`, respectively.
`cpp` is the C preprocessor, clang's own as on FreeBSD.
The separate `gcc-aliases` package links `gcc` and `g++` to `clang` and
`clang++`, as on macOS, for Makefiles that run GCC by name.
The `ld` command runs `wasm-ld` (see [GNU build tools](#gnu-build-tools)).
This delivery uses the base shell's existing lazy archive mechanism and
requires no separate compiler image.

The archive's sysroot holds only the SDK's declared content: the files in
the musl output receipt (checked against their recorded digests), the
other files `scripts/build-musl.sh` installs, the
[platform graphics libraries](#sysroot-platform-libraries), and libc++
from the declared `libcxx` dependency. Both SDK packages stage the core
sysroot in a private directory. They install the declared `libdrm`
dependency and build `libgbm` there. The `kandelo-sdk` image passes the
`libcxx` output separately. Its image builder,
`images/vfs/scripts/build-kandelo-sdk-vfs-image.sh`, has no default
sysroot: it requires both inputs and refuses a sysroot that still holds
the build machine's musl output receipt, other `.kandelo-*` stamps, or
libc++.

In a shell session:

```sh
cat > /tmp/hello.c <<'C'
#include <stdio.h>
int main(void) { puts("Hello, Kandelo!"); return 0; }
C
cc /tmp/hello.c -o /tmp/hello
/tmp/hello
```

Use `c++ hello.cpp -o hello` for C++. The driver is the build machine's
SDK driver (`crates/kandelo-cc`) built for Kandelo, so a command runs the
same compiler, linker and post-link jobs it would on the build machine:
the Kandelo target flags, the glue compiled into each executable, the
link layout, the compiler facts, and clang's post-link `wasm-opt` for
modules that do not fork, which skips the same Binaryen pass (see
**Links** above). Only toolchain discovery differs: inside
Kandelo the driver uses the fixed `/usr` layout above (overridable with
the same `WASM_POSIX_*` variables), clang has the facts plugin
compiled in (see [Compiler facts for fork instrumentation](#compiler-facts-for-fork-instrumentation)),
and the driver searches the guest's `/usr/local` (below).
`host/test/guest-sdk-equivalence.test.ts` builds one set of commands with
both SDKs and requires identical bytes. The LLVM tools receive the normal
host-side continuation instrumentation before packaging: their linked
code imports `fork`, so untransformed tools fail the runtime's executable
admission checks. The recipe runs Binaryen's full post-instrumentation
optimization on one core, avoiding the small native worker stacks on
macOS.

The `clang` recipe uses the Kandelo CMake platform, a private sysroot,
and verified LLVM sources in resolver-owned work directories. Its
patches select the WebAssembly linker driver and conservatively handle
LLVM's BSD-specific filesystem locality probe. It uses normal libc++
`std::random_device` backed by `/dev/urandom` and normal LLVM file output;
it does not replace entropy with fixed seeds or patch out mmap writeback.

In Kandelo, `cc -shared` applies fork instrumentation so the module can
load in fork-capable programs. The driver also prepares executables that
use the process loader. Rebuild older, uninstrumented plugin hosts to load
newly prepared plugins. A conservative GC finds references by scanning the
stack, and WebAssembly keeps most of them in locals it cannot scan. Add
`-fkandelo-conservative-roots` to the link of each program or shared library
that holds such references: the runtime itself and its extensions, in C or
C++. The link then keeps live 32-bit locals and operand-stack values on the
stack around calls, before fork instrumentation.

The base C/C++ SDK archive does not include the standalone fork instrumenter.
An executable that calls `fork` and does not map plugins still needs explicit
preparation before execution (see
[Fork instrumentation](#fork-instrumentation-wasm-fork-instrument)). The
`wasm-fork-instrument` package now builds for Kandelo. The experimental
[Rust SDK](rust-target.md#cargo-inside-kandelo) bundles it with Cargo and
the compiler entry point, which prepares Rust executable outputs before
Cargo runs build scripts or programs.

The experimental wasm32 Fortran toolchain is built by the optional `flang`
package, and `flang-browser-bundle` stages its output as `flang.zip`. That
archive contains the compiler, the `flang(1)` manual, the static runtime and
the intrinsic modules. The standard shell omits this bundle. A partial shell
carries it when named, and a full build adds it with
`--with-package flang-browser-bundle` or `--with-package-group
compilers-extra`; see
[Optional shell packages](package-management.md#optional-shell-packages).

Programs linked here carry the `kandelo.abi.contract` digest, as programs
linked by the build machine's SDK do: `cc` stamps it on every executable
it links, from `kandelo-abi-contract.txt` in the SDK's glue directory. The
host refuses a program whose digest differs from the running kernel's.
A program built by an SDK that predates link-time stamping lacks the
digest; the host still accepts it with a warning during the digest
rollout.

### Default search directories

Inside Kandelo, `cc` and `c++` search `/usr/local/include` and
`/usr/local/lib` without being asked, as compilers on macOS and Linux do,
so a program builds against what `make install` or Homebrew put under
`/usr/local` with no `-I` or `-L`. `/usr/local` is where Kandelo's locally
installed software goes ([Filesystem layout](filesystem-layout.md)), and
software installed there counts on the compiler finding it: Homebrew
passes no `-I` or `-L` for its `/usr/local` prefix. The headers are system
headers, as with `-isystem`, so warnings in them stay quiet.
`cc -v -E -x c /dev/null` shows the order:

```
#include <...> search starts here:
 /usr/local/include
 /usr/lib/llvm/lib/clang/23/include
 /usr/include
End of search list.
```

The guest's wasm32 sysroot is `/usr`: the C library's headers are in
`/usr/include` and its libraries in `/usr/lib`, as on other Unix systems,
so build systems that look there find them. CMake's `find_path()` and
`find_library()`, for example, search `/usr/include` and `/usr/lib`, not
the compiler's search list.

The caller's `-I` and `-isystem` directories come first, and `-idirafter`
directories last. For C++, libc++'s headers
(`/usr/include/c++/v1`) come before
`/usr/local/include`, as a Unix C++ compiler puts its library's headers
first. The SDK names them itself, after `-nostdinc++`, because clang would
otherwise search them after every `-isystem` directory. A link passes
`-L/usr/local/lib` after the caller's `-L` directories, so wasm-ld searches
it before the sysroot's `lib`.

Libraries come from `/usr/local` first, as headers do, so a program's
header and library come from the same install. macOS and Linux search
`/usr/local/lib` after their own libraries, though they search
`/usr/local/include` first, so a library installed in both places can
compile against the `/usr/local` header and link the system's library.
There, the dynamic loader, which chooses the library a program runs with,
and Homebrew's keg-only formulae, which keep such libraries out of
`/usr/local` on macOS, keep that from mattering. Kandelo links statically,
so the library linked is the one the program runs, and Homebrew applies
its macOS keg-only reasons only on macOS. On Kandelo, libxcrypt, for one,
installs `crypt.h` and `libcrypt.a` into `/usr/local` beside the
sysroot's own, and the two declare different `struct crypt_data` layouts.

`-nostdinc` and `-nostdlibinc` leave out `/usr/local/include`, as they
leave out clang's own directories. `-nostdlib` and `-nodefaultlibs` keep
`/usr/local/lib`, as clang keeps the sysroot's `lib` with them: they leave
out libraries, not directories. A caller who chooses the C++ headers
(`-nostdinc++`, another `-stdlib=`, or `-stdlib++-isystem`) keeps clang's
own handling of them. `cc -print-search-dirs` lists clang's own
directories only, so it shows neither `/usr/local` directory.

Only a build for Kandelo searches them: the driver inside Kandelo, and the
build machine's driver when it [runs a guest's tool
natively](#running-sdk-tools-natively), which searches the guest's
`/usr/local`. A cross build on the build machine searches neither, and
never the build machine's own `/usr/local`.

DWARF from `-g` builds records clang's resource directory, which is
`/usr/lib/llvm/lib/clang/23` here. The build machine's driver maps its own
resource directory to that path, and so does
[running SDK tools natively](#running-sdk-tools-natively), so `-g` debug
information names the same clang header paths on both systems.

Running the build machine's jobs costs time inside Kandelo: a link runs
several clang processes (job traces and the link itself), and the first
link with a new glue command also compiles the glue (see [Files linked
automatically](#files-linked-automatically)). On a Node host, linking a
small program took about 2 seconds with the glue cached and 5 to 6
seconds without it, where compiling a file took about half a second.
The base shell image has no `pkg-config` program, so
`wasm32posix-pkg-config` reports that it cannot start one (exit status
127).

Node and Chromium pass the full sequential compiler acceptance. Firefox
passes the C++ containers/entropy case in a fresh shell, but repeated LLVM
launches in one session can exhaust its executable-code arena. Its engine
reports `failed to allocate executable memory for module`, and the shell
reports an I/O error before the compiler starts. This is compiled native
code, separate from the guest linear-memory budget. The browser test records
this exact failure as a boundary and separately tests fresh-session C++.
The cache currently retains only 16 MiB of modules briefly; the LLVM tools
are larger, so sharing/reclamation for repeated large tool launches remains
follow-up work. See [Firefox executable-code limit](browser-support.md#firefox-executable-code-limit).

WebKit has reached its native Wasm call-stack limit while Clang
instantiates the templates used by `<random>`. The `clang -cc1` compile job
dies with SIGSEGV, the driver exits 1, and the worker reports
`Maximum call stack size exceeded` inside `clang::Sema`. This stack is
separate from the C stack in linear memory. The browser test checks the
program's exit status and output on a successful compile. It records only
the paired driver and worker diagnostics as evidence of the stack limit.

Compiler acceptance boots the actual base shell on Node and in a browser.
`host/test/clang-in-guest.test.ts` checks deferred image entries and one
SDK download, then compiles/runs `int main(void)`, argc/argv main,
nonstandard `void main`, mmap writeback, small C++, and C++ containers/entropy.
An archive case compiles an object, exercises `llvm-ar`, `llvm-ranlib`,
and `llvm-nm` through the guest wrappers, then links and runs its caller.
`apps/browser-demos/test/kandelo-compiler.spec.ts` runs the same guest
programs and checks browser ZIP requests. The `void main` adapter is a
compatibility extension; portable C programs should return `int`.

## GNU build tools

The shell (and every image built on it) and the build image that package
builds boot carry the GNU build tools, so a project that ships
`configure.ac` and `Makefile.am` builds inside Kandelo with the usual
commands:

```sh
autoreconf -fi
./configure
make
make check
```

| Package | Commands |
|---|---|
| `autoconf` 2.73 | `autoconf`, `autoreconf`, `autoheader`, `autom4te`, `autoscan`, `autoupdate`, `ifnames` |
| `automake` 1.20 | `automake`, `aclocal` |
| `libtool` 2.6.2 | `libtoolize`, `libtool` |
| `autoconf-archive` | The `AX_*` macros in `/usr/share/aclocal` |
| `gettext` 1.0 | `autopoint`, `gettextize`, `msgfmt`, `xgettext`, `msgmerge`, the other `msg*` programs, `gettext`, `ngettext`, `envsubst` |
| `pkgconf` 3.0.10 | `pkgconf`, `pkg-config` |
| `bison` 3.8.2 | `bison` (`yacc` stays Berkeley yacc) |
| `gperf` 3.3 | `gperf` |
| `texinfo` 7.3 | `makeinfo`/`texi2any`, `texindex`, `install-info` |
| `help2man` 1.49.3 | `help2man` |
| `meson` 1.12.1 | `meson` |
| `ninja` 1.13.2 | `ninja` |

The list is `images/vfs/manifests/shell/shell.kandelo-manifest`. In the shell each tool
is a lazy file or archive, fetched on first use; the build image holds
them resident, together with Perl, Python and `tar`, `gzip`, `bzip2` and
`xz`.
Autoconf, Automake, help2man and `texi2any` are Perl and m4 programs and
run `/usr/bin/perl` and `/usr/bin/m4`. Texinfo's Perl runs without its
optional XS modules: Kandelo's Perl is built without dynamic loading, and a
package patch keeps Texinfo from requiring `DynaLoader` when XS is off.

Each package's manual pages are a `<package>-docs` lazy archive in the
shell (`man autoreconf`, `man msgfmt`, `man pkg-config`, `man meson`); the
build image carries no manual pages. Ninja has no upstream page; its page
is made with help2man from what `ninja --help` prints inside Kandelo. Libtool's pages are made from what `libtool`,
`libtoolize` and `libtool-next-version` print running inside Kandelo,
because upstream's describe the maintainer's x86_64 Linux build. The
Autoconf Archive installs macros, not commands, and has none.
`/usr/bin/gettext.sh` is a function library, not a command, so it has no
page either (`packages/registry/gettext/README.md`).

**Build identity.** Inside Kandelo, `uname` reports the machine `wasm32`
or `wasm64` and the system `Kandelo`. Automake and Libtool install the
refreshed GNU config scripts. Their `config.guess` returns
`wasm32-unknown-kandelo-musl` or `wasm64-unknown-kandelo-musl`, and their
`config.sub` accepts those names and the older `-unknown-kandelo` ones.
`autoreconf -fi` updates the auxiliary scripts in a project. With the
same build and host identity, configure runs its probes inside Kandelo.
For a project whose host checks still require the musl compatibility
tuple, pass both `--build=wasm32-unknown-linux-musl` and
`--host=wasm32-unknown-linux-musl` (use `wasm64` when appropriate).

**Meson and Ninja.** A Meson project builds natively with
`meson setup build`, `ninja -C build` (or `meson compile -C build`),
`meson test -C build` and `meson install -C build`. Meson is Python: its
package is in `/usr/lib/meson`, outside Python's own tree, and
`/usr/bin/meson` runs it with `/usr/bin/python3`.
`host_machine.system()` is `kandelo` both inside Kandelo and when using
the SDK's cross files. `cpu_family()` reports the selected Wasm architecture.
Executables are unsuffixed: Meson's `.js` convention for Emscripten
applies only to system names starting with `wasm`. `library()` builds a shared
library, which programs of the project are linked against, and `meson install`
gives both the `install_rpath` the project asks for (a package patch teaches
Meson the Wasm format). `shared_module()` builds a side module that `dlopen()` loads, and an executable's
`export_dynamic: true` exports its symbols to it. Kandelo reports one
online processor, so Ninja runs two jobs and `meson test` one test at a
time unless told otherwise. `packages/registry/meson/README.md` and
`packages/registry/ninja/README.md` have the detail.

**Libtool** builds [shared libraries](#programs-that-share-libraries) with
versioned file names and sonames, as on Linux and the BSDs, and static ones
beside them unless a project says otherwise. With both, a program links the
static one unless it asks for the shared (`-fkandelo-link=shared`) or the
library's default is shared. `configure` reports the dynamic linker as
`Kandelo libc`. A `-module` library is a side module that `dlopen()` loads. A
program's `-export-dynamic` becomes `-Wl,--export-dynamic`, so its plugins can
call it and the libc it links (see
[Plugin modules](#plugin-modules-and-the-programs-that-load-them)). The shipped
`libtool.m4` recognizes the Kandelo host and the Linux-musl compatibility
host. A release tarball whose bundled `libtool.m4` predates this builds static
libraries only; `autoreconf -fi` updates it.

**`ld`** is `/usr/bin/ld`, a script that runs the SDK's `wasm-ld`. It
is not a symlink because LLD picks which linker to be from the name it
runs as, and Kandelo's LLD has only the WebAssembly one; the script's
comment (in `images/vfs/scripts/build-kandelo-sdk-zip.sh`) has the
detail. Configure scripts look for an `ld` on PATH (libtool's
`LT_PATH_LD`, and gnulib's `lib-ld.m4` behind gettext and
`AC_LIB_LINKFLAGS`) and stop without one; they use it only for
relocatable links (`ld -r`) and to classify the linker. Link programs
with `cc`: a direct `ld` link does not add the syscall glue, ABI stamp
and fork instrumentation the SDK driver adds.

**pkg-config** searches `/usr/local/lib/pkgconfig`, `/usr/local/share/pkgconfig`,
`/usr/lib/pkgconfig`, `/usr/share/pkgconfig` and the guest SDK sysroot's
`lib/pkgconfig` and `share/pkgconfig`, so it finds what `make install`
puts under `/usr/local` and the libraries `cc` links against. The SDK's
`wasm32posix-pkg-config` runs it too.

`host/test/guest-autotools.test.ts` builds a project that uses every one
of these tools (an Autoconf Archive macro, Libtool, a Bison grammar, a
gperf table, a Texinfo manual, a help2man page and a pkg-config module)
with `autoreconf -fi`, `./configure`, `make` and `make check` in the build
image. `host/test/guest-meson.test.ts` configures a Meson project (header,
function and size probes, a static library and an executable linked
against it), builds it with Ninja, and runs `meson test` and
`meson install` there. In the browser,
`apps/browser-demos/test/kandelo-build-systems.spec.ts` (tagged `@slow`)
builds one C project with CMake, Meson and Ninja, and autotools in the
base shell, each tool fetched on first use, and runs each build's program.

## CMake inside Kandelo

The shell (and every image built on it) and the build image carry CMake
4.5 (`cmake`, `ctest`, `cpack`; the `cmake` package), so a CMake project
configures, builds, tests and packages inside Kandelo with the usual
commands, using the guest `cc`/`c++` and GNU `make`:

```sh
cmake -S . -B build
cmake --build build
ctest --test-dir build
```

The programs are in `images/vfs/manifests/shell/shell.kandelo-manifest` with the GNU build
tools; `/usr/share/cmake-4.5` (Modules, Templates and the Help files that
`cmake --help-*` reads) is the lazy archive `cmake-data.zip`, and their
manual pages, `cmake(1)`, `ctest(1)`, `cpack(1)` and the `cmake-*(7)`
references, are `cmake-docs`.

**System name.** Kandelo's `uname` reports sysname `Kandelo`, which CMake
takes as `CMAKE_SYSTEM_NAME` and `CMAKE_HOST_SYSTEM_NAME`: the name cross
builds with
`sdk/cmake/kandelo-toolchain.cmake` already use, and
`CMAKE_SYSTEM_PROCESSOR` is `wasm32`. The build is native
(`CMAKE_CROSSCOMPILING` is false), so `try_run()` and
`check_c_source_runs()` run their tests inside Kandelo. Kandelo is not
Linux to CMake either: projects that branch on `Linux` take their generic
Unix path.

**Shared libraries** work as on other Unix systems. `add_library(... SHARED)`
builds a versioned library with a soname, programs link against it and find it
through their run path, and `cmake --install` replaces the build tree's run
path with the one the project asks for. `add_library(... MODULE)` builds a side
module, `lib<name>.so`, that `dlopen()` loads. `ENABLE_EXPORTS` on an
executable links it with `-Wl,--export-dynamic` so its modules can call it, and
`CMAKE_DL_LIBS` is empty: `dlopen` is in libc (see
[Plugin modules](#plugin-modules-and-the-programs-that-load-them)). A package
patch adds the platform module and teaches CMake to edit run paths in Wasm
files.

**C++ exceptions** need no flag: the SDK enables them for every C++
compile (see [C++ exceptions](#c-exceptions)), so `try`/`catch` works in a
CMake project as written.

**Packages.** `find_package()` and `pkg_check_modules()` search `/usr/local`
and `/usr`, and pkg-config finds the guest SDK's libraries (see above).
`cpack` writes archives (`TGZ` and the other archive generators) through
CMake's libarchive. `file(DOWNLOAD)`, `FetchContent` and `ExternalProject` use
the `libcurl` package (with OpenSSL). They need a machine with a network:
on the Node host that means `enableTcpNetwork`, and without one, name
lookup fails ("Could not resolve hostname"). Guest package builds
(`runGuestBuild`) have no network, so a project built there must not
download at configure time.

`ccmake`, `cmake-gui` and `cmake --debugger` are not built
(`packages/registry/cmake/README.md`). `host/test/guest-cmake.test.ts`
configures, builds, tests and packages a C and C++ project with a static
library, a pkg-config module, configure checks that run, a `SHARED` library,
`ctest` and `cpack`, in the build image.

## Running SDK tools natively

A Node host can run a guest's SDK compiler, linker, archiver and symbol
lister as the build machine's native SDK tool. A build inside Kandelo then
runs configure, make, shells and every program it builds in the guest, and
only the compile and link steps leave it. Both SDKs run the same driver
(`crates/kandelo-cc`) against the same sysroot, so the outputs are the same
bytes. The difference is time: each in-guest clang start costs seconds (see
[Compile inside the base shell](#compile-inside-the-base-shell)).

Measured on an Apple Silicon Mac with the Node host (December 2026), in
one run, a small program's link took 4.4 s in the guest and 0.62 s
delegated, of which 0.51 s is the native link itself; a compile took
0.38 s and 0.15 s. In three runs of GNU hello 2.12.2, `./configure` took
657 s, 1,191 s and 713 s in the guest and 248 s, 392 s and 282 s
delegated, and `make` 74 s, 149 s and 88 s, and 39 s, 57 s and 39 s. The
later runs were on a busy machine, so the absolute times say little;
delegated, configure was 2.5 to 3.0 times faster and make 1.9 to 2.6
times. What remains is mostly starting
guest processes, about 78 ms each: delegated, configure still starts 2,716
of them (shells, `sed`, the test programs it builds), and each delegated
call starts one. Those runs predate the sandbox described below, which
added about 5 ms to each delegated call on macOS (`sandbox-exec`). On
Linux it is a few system calls before the tool starts (Landlock); that
has not been measured.

This is SDK tool delegation. It is off by default and only the host
operator can turn it on. The browser host has no such service.

### Turning it on

With `NodeComputer`, name the native driver:

```ts
import { NodeComputer } from "@kandelo/host";

const host = new NodeComputer({
  extraMounts: [{ mountPoint: "/build", hostPath: workspace }],
  sdkToolDelegation: {
    driver: "/path/to/kandelo/sdk/.build/bin/kandelo-cc",
    onDecision: (decision) => log(decision), // why each run ran where it did
  },
});
await host.start({ from: image });
```

`driver` is `kandelo-cc` built for the build machine
(`scripts/build-kandelo-cc.sh` installs it at `sdk/.build/bin/kandelo-cc`).
Its environment, by default the host process's, chooses the native LLVM
(`WASM_POSIX_LLVM_DIR`, `LLVM_BIN` or `PATH`), as for the build machine's
SDK. Every delegable tool in `/usr/bin` may run natively:
`cc`, `c89`, `c99`, `clang`, `gcc`, `c++`, `clang++`, `g++` and
`wasm32posix-{cc,c++,ar,ranlib,nm}`, and `kandelo-rustc-wrapper` and
`kandelo-go-tool`, for which the operator also names the native programs (see
[Running rustc natively](#running-rustc-natively) and
[Running Go's tools natively](#running-gos-tools-natively)). `programs` narrows that to the guest
paths it lists. The native driver checks the list when the machine boots,
and the machine refuses to boot if another program is on it. Shells, `uname`, interpreters, `git`,
build drivers and every other program always run in the guest, and so do
`cpp`, `wasm32posix-configure`, `wasm32posix-pkg-config` and
`wasm32posix-strip`.
The build image's `/usr/bin/ar`, `ranlib` and `nm` are LLVM's own programs,
not the SDK driver, so they also run in the guest; a build can use
`AR=wasm32posix-ar RANLIB=wasm32posix-ranlib NM=wasm32posix-nm` instead.

Programs in the guest and on the host can use the mounted directory at the
same time. One thing to know: a guest program that has a file mapped with
`MAP_SHARED` does not notice when the host changes that file, until it maps it
again. See
[Host files that outside programs use too](architecture.md#host-files-that-outside-programs-use-too).

The native tool always runs in an operating system sandbox (see
[Trust boundary](#trust-boundary)): `sandbox-exec` on macOS, and Landlock on
Linux 5.13 or later with Landlock enabled. A build machine without one
delegates nothing; every run stays in the guest, and `onDecision` reports
why. On Windows, run the Node host in WSL 2, whose Linux kernel has
Landlock enabled; `dmesg | grep -i landlock` shows whether a Linux kernel
started it. Landlock's rules may not match files on every filesystem. In a
Linux container under Docker Desktop on macOS, clang could not load the
compiler plugin from a bind mount of a macOS directory (`Permission
denied`), so every delegated compile failed; the same files on the
container's own disk worked. Keep the SDK, its compiler plugin and the
mounts on a local Linux filesystem.

A guest's `chmod`, and the mode of each file it creates, normally stay in
the kernel's memory: the native files stay owner-only and their modes never
change. A directory it creates has the guest's mode natively, but its native
owner always has access. `nativePermissions` also writes the guest's permission bits to the
native files, for a directory that outlives the kernel, such as the [CI
base image](ci-base-image.md)'s `/usr/local`, which becomes the next image
layer. Only the read, write and execute bits pass: the guest still sees
the mount's `uid` and `gid` as every file's owner, the native owner keeps
read and write access (and search on directories), and set-id and sticky
bits stay guest-only. Leave it off for a directory that is yours, such as
a checkout: with it, guest code can make a file it writes there executable
on the host (a Git hook, a script on your `PATH`), or make your existing
files readable or writable by other users.

The [guest build runner](package-management.md#building-inside-kandelo)
turns it on with `kandelo_guest_build --delegate-sdk-tools`, which builds
the checkout's native driver if needed, lists every SDK driver program, and
reports each run that stayed in the guest and a count at the end.

### What decides each run

Every time the guest runs a listed program, the driver asks the host before
doing anything else. The Node host starts the native driver as this
machine's delegation service (`kandelo-cc delegate --service`), which starts
a supervisor (`kandelo-cc delegate`) for each request to make the decision.
The host only relays the connection, reads guest files for the service, and
reports each decision through `onDecision`. The run stays in the guest, exactly as it would without
delegation, when any of these is true:

- The host has no delegation service (the default, and every browser): the
  driver's connection is refused at once.
- The build machine cannot confine the native tool (no `sandbox-exec`, or
  no Landlock).
- The program is not listed, or the driver is a different protocol version.
- A file the command names (inputs, outputs, `-I`, `-L`, `-MF`, `@file`
  response files and the files they name, the working directory) is not on
  a host-backed mount (`extraMounts`), the SDK sysroot or the SDK glue. The
  system's library directory, `-L/usr/lib`, is part of the sysroot; other
  programs' directories inside it, such as `/usr/lib/llvm/lib`, are not. A
  write must go to a writable mount, and a host symlink that leads outside
  its mount is refused.
- The command uses something only the guest can resolve or that changes how
  the toolchain itself runs: `-fplugin=`, `-B`, `--sysroot`, `-Xclang`
  (except for precompiled headers, as CMake makes and uses them),
  `-resource-dir`, `-fuse-ld=`, `-save-temps`, a prefix map whose old
  prefix is relative or off the mounts, an option with a path the driver
  does not know how to translate, an option that writes a
  file the supervisor does not rewrite (`-dependency-file`,
  `--serialize-diagnostics`), clang's long spellings of short options
  (`--output`, `--write-dependencies`), or an `ar` thin archive or plugin.
- An input the command names does not exist. An argument the driver takes
  for an input may be the value of an option it does not know, which could
  be an output; the guest's tool reports a missing input in its own words.
- The command asks about the toolchain (`-v`, `--version`, `-###`,
  `-print-*`, `-dump*`, `--help`): the answer describes the guest's.
- The guest environment sets a toolchain location or search path
  (`WASM_POSIX_LLVM_DIR`, `WASM_POSIX_SYSROOT`, `CPATH`, `COMPILER_PATH`,
  `CCC_*` and similar), or `LIBRARY_PATH` names a directory that is not on
  a host-backed mount.
- A compile or link would search the guest's `/usr/local/include` or
  `/usr/local/lib` (see [Default search
  directories](#default-search-directories)), which holds files, and
  `/usr/local` is not on a host-backed mount. The guest's driver reports
  which of the two hold files; an empty or missing one changes nothing a
  compile finds, so the native tool leaves it out.

Otherwise the native driver runs the tool with every guest path replaced by
its host path, and the guest process becomes its proxy.

### Compiling against files in the image

A build that compiles against software installed in the guest's own disk
names paths there: `-I/usr/local/include`, `-L/usr/local/lib`, or
Homebrew's `/usr/local/Cellar/<formula>/<version>/include`. Those paths are
not on a host-backed mount, so every such run stays in the guest. Once
`/usr/local/include` or `/usr/local/lib` holds files, so does every compile
and link, since `cc` searches them unasked. Serve the tree from the host
instead, with `seedFromImage`:

```ts
extraMounts: [
  { mountPoint: "/usr/local", hostPath: prefix, uid: 1000, gid: 1000, seedFromImage: true },
  { mountPoint: "/build", hostPath: workspace, uid: 1000, gid: 1000 },
],
```

When `hostPath` does not exist, `init()` first boots the same image with
no mounts, copies its `/usr/local` into a new directory beside `hostPath`
and renames that directory into place. An existing `hostPath` is mounted
as it is, so the guest's changes to the tree stay in the host directory
from one boot to the next, and the image keeps its own copy unchanged.

A host-backed mount presents every existing entry as owned by its `uid`
and `gid`, with the native permission bits. The copy keeps only what the
mount can present again, and `init()` fails, creating nothing, rather than
change what the guest sees:

- Every entry must be owned by the mount's `uid` and `gid`. A tree one
  user installed, such as a Homebrew prefix, qualifies. The whole disk
  does not: its system files belong to root and other users, and some
  programs are set-user-ID.
- Set-user-ID and set-group-ID bits, devices, FIFOs and sockets are
  refused.
- Names that differ only in case need a case-sensitive host directory.
  The ncurses terminfo database has such names (`2621A` and `2621a`), and
  the default macOS volume is not case-sensitive;
  `hdiutil create -fs "Case-sensitive APFS" -type SPARSE -size 40g tree`
  makes a volume that is.
- It cannot be combined with a persistent image: the copy is read by a
  second machine, which cannot share the first one's storage.

Some things differ from the image: hard links become separate files,
modification times are the time of the copy, a guest `chmod` or `chown`
lasts until the machine stops, as on every host-backed mount, and an image
the machine saves does not include the tree.

Measured on a busy Apple Silicon Mac (December 2026), `brew test ncurses`
compiles and links the ncurses example programs against the installed
formula. With the build directory on a host-backed mount and delegation
on, it took 42 minutes with `/usr/local` in the image, where 325 of 367
compiler runs stayed in the guest, and 11 minutes with `/usr/local` seeded
from the image, where 7 did (`--version` and similar).

### Building in /tmp

The kernel serves `/tmp` from its own tmpfs, which the host cannot see, so
a build in `/tmp` stays in the guest. Mount a host directory at exactly `/tmp` and the
kernel gives `/tmp` to it instead:

```ts
extraMounts: [
  { mountPoint: "/tmp", hostPath: "/tmp", uid: 1000, gid: 1000 },
],
```

Only `/tmp` can be replaced this way. `/run` and `/dev/shm` hold state
the kernel owns, and a host directory mounted beneath any of them stays
hidden by the tmpfs. On a host-backed `/tmp`, as on every host-backed
mount, permission checks, the sticky bit, `O_EXCL`, FIFOs and AF_UNIX
sockets behave as on the tmpfs, because the kernel implements them over
any filesystem. These differ:

- Entries are presented as owned by the mount's `uid` and `gid`, with the
  native permission bits, including the `/tmp` directory itself; a guest
  `chown` or `chmod` lasts until the machine stops.
- A FIFO or socket is a kernel object with an empty regular file at its
  name on the host. A native program cannot open it, and after the machine
  stops the file stays behind as a regular file.
- Files are on the host's disk, not in the kernel's memory, so a large
  build no longer competes with everything else the machine holds.
  Every file operation goes to the host.
- What the guest leaves in `/tmp` stays in the host directory after the
  machine stops.

### What the guest sees

The guest process keeps its pid and its parent waits for it as usual. It
writes the native tool's standard output and error to its own descriptors,
so pipes, files and terminals work unchanged. Each of its standard streams
that is a terminal is a terminal of the same size for the native tool, so
the compiler colours its diagnostics (standard error) and wraps them to the
window (the width of standard output) as it would in the guest. The
supervisor passes the tool's terminal output through unchanged, and holds
the terminals open until the tool exits so that macOS does not discard
output the tool wrote just before exiting. Standard input is a terminal
only when the command does not read it. When a reader of the guest process's standard output or error goes
away (`cc -E big.c | head`), the native tool's pipe is closed too, so the
tool meets the closed pipe at its next write, as the guest tool would. More
of the tool's output may be buffered on the way than in the guest, so it
can meet the closed pipe later. It reads its standard input
only when the command reads standard input (an input named `-`), so input
meant for a later command is never consumed. SIGHUP, SIGINT, SIGQUIT,
SIGTERM, SIGUSR1 and SIGUSR2 it receives go to the native tool's process
group, unless the guest process started with the signal ignored. When the
tool ends, the guest process exits with its status or dies of the same
signal, so `wait` reports it. If the guest process is killed (SIGKILL), or
the machine is destroyed, the host kills the native tool.

The native tool runs in the guest's working directory with the guest's
umask, and with the guest's `RLIMIT_CPU` and `RLIMIT_FSIZE` where they are
lower than the host's. They apply to the tool alone, not to the supervisor
that relays its output; dependency files and preprocessed output that the
supervisor rewrites after the tool ends are not held to `RLIMIT_FSIZE`. Its environment is built from the operator's, plus
the guest's `SOURCE_DATE_EPOCH`, `TZ`, `LANG`, `LC_*`, `TERM`,
`KANDELO_FICTIONS` and `KANDELO_CC_DEFER_FORK_INSTRUMENTATION`. The
supervisor alone adds `KANDELO_CC_DELEGATED=1`, which makes the native
driver link for the guest: it prepares a program for fork at link as the
guest's driver does ([Where instrumentation runs](#where-instrumentation-runs)),
where a cross build leaves that to the package installer. A host timeout
that ends the guest process ends the native tool too.

A compiler that a signal ends, for example SIGXFSZ when an object passes
`ulimit -f`, fails with the same status either way, because the driver
reports a compiler's death as status 1. Its standard error differs: the
native clang prints LLVM's crash report and stack dump first, and the
guest's clang prints nothing.

Every path the tool writes stays a guest path: diagnostics, preprocessor
line markers, `-M` output, dependency files and `nm` listings are rewritten
from host to guest paths, and debug info and `__FILE__` use prefix maps.
A prefix map the command passes itself (`-ffile-prefix-map=`,
`-fdebug-prefix-map=`, `-fmacro-prefix-map=`, as Homebrew passes
`-ffile-prefix-map=<build directory>=.`) has its old prefix translated to
the host path, and comes after the driver's own maps, so it wins for its
prefix, as in the guest: clang applies the last map that matches.
Dependency rules are then laid out again as clang lays them out, because
clang breaks their lines by the length of the paths they name.
The service compiles against a copy of the guest's own SDK sysroot and glue,
taken from the guest filesystem the first time a run is delegated, and
requires the native clang to be the guest SDK's clang version. Clang's
resource directory is mapped to the guest's, so `-g` objects are also the
same bytes.

Delegated links reuse the SDK glue objects an earlier delegated link
compiled (see [Files linked automatically](#files-linked-automatically)).
The cache belongs to the delegation service: it is in the service's
private directory beside the SDK copy, holds only what that machine's
delegated links compiled, and is removed with it when the machine is
destroyed or its host process ends. The supervisor names it to the native tool in a variable the
tool's environment gets from the supervisor alone, so a guest can neither
set it nor point a tool at another cache. Like the private temporary
directory beside it, no guest path maps to it unless a mount contains the
host's temporary directory.

Files the native tool creates are host files with the guest's umask
applied, so the guest sees the same mode as for a file it created itself.
Their owner is the mount's default owner (`extraMounts` `uid` and `gid`,
root unless set), so give the mount the build user's owner when the build
does not run as root. The [0600 host mode](package-management.md#building-inside-kandelo)
of guest-created files is unchanged; natively created files have their
real mode on the host.

`host/test/sdk-tool-delegation.test.ts` builds C, C++, debug objects,
archives, symbol listings, dependency files, preprocessor output,
diagnostics and response-file builds with delegation off and on and
requires identical bytes, runs the programs in the guest, and checks
fallback, refusals, the sandbox, signals, standard streams, a closed output
pipe, a terminal on standard error and teardown. With
`KANDELO_GNU_HELLO_TARBALL` set to the GNU hello 2.12.2 release tarball it
also compares `./configure && make` of GNU hello.

`host/test/sdk-delegation-service.test.ts` tests the service without a guest
compiler, by playing the guest's filesystem and its `cc`.

`crates/kandelo-cc/tests/delegate_sandbox.rs` tests the sandbox without a
guest: it drives `kandelo-cc delegate` as the service does, with the
real clang and compiler plugin, and checks that a compile succeeds under
the policy the supervisor builds and that a symbolic link, an absolute
`#include` and an `#embed` cannot read a host file outside the mounts.
The targeted PR checks run it, with the supervisor's unit tests, on Linux
(Landlock) and macOS (`sandbox-exec`) whenever a pull request changes
`crates/kandelo-cc`, the compiler plugin or the toolchain that builds them
(`bash scripts/ci-pr-check.sh sdk-sandbox-linux` or `sdk-sandbox-macos`
runs the same check locally).

### Running rustc natively

Cargo can have a guest's Rust crates compiled by the build machine's own
rustc. Two things turn it on:

- The operator names the native compiler in the driver's environment:
  `WASM_POSIX_GUEST_RUSTC=/opt/kandelo/rust/bin/rustc`. It must be an absolute
  path. Without it, every rustc runs in the guest.
- The build sets `RUSTC_WRAPPER=/usr/bin/kandelo-rustc-wrapper`. Cargo then
  starts each rustc through that program, which asks the host to run it and
  runs the guest's rustc when the host refuses.

The native compiler must be built from the same source as the guest's, and
patched to compile in its place. A stock rustc won't do. The patch makes it
answer as a compiler that runs on `wasm32-unknown-kandelo`, and sends back to
the guest the two kinds of build programs a compiler runs itself:

- **Procedural macros.** In the guest these are Kandelo shared libraries.
  `kandelo-rustc-wrapper` loads and runs them, and passes their calls to the
  compiler.
- **The linker.** `kandelo-rustc-wrapper` starts whatever `cc` the guest has on
  its `PATH`. That `cc` may be delegated in turn, as in any other build.

So no code from the build runs outside the guest. The messages are defined in
`crates/kandelo-cc/src/delegate/rustc.rs`.

rustc writes the paths it reads into crate metadata, panic messages and debug
info, and macros can read any of them, so the driver does not translate paths
for it. In addition to the rules in
[What decides each run](#what-decides-each-run), a run stays in the guest
unless all of these hold:

- Every path in the command, the working directory, `TMPDIR` and the guest's
  Rust installation is on a host-backed mount whose host directory has the
  same path. In the [CI base image](ci-base-image.md) the shared directories
  do. With `NodeComputer`, give `extraMounts` entries an equal `mountPoint` and
  `hostPath`.
- The guest's standard library was made by the release that the native
  compiler reports (`rustc --version`, including the text in parentheses).
- The command compiles one source file for `wasm32-unknown-kandelo`, with
  options the driver knows. Incremental compilation stays in the guest.
  Questions about the compiler (`-vV`, `--print`) do too: they take little
  time, and Cargo remembers the answers.

The native compiler gets the guest's whole environment, because `env!` and
macros may read any of it. Only variables that would change how the native
program itself loads or takes jobs are left out (`LD_*`, `DYLD_*`, `GLIBC_*`,
`MALLOC_*`, `MAKEFLAGS`, `MFLAGS`, `CARGO_MAKEFLAGS`).

`host/test/compiler-wrappers.test.ts` runs the wrapper in a guest against a program
that plays the native compiler, and `host/test/sdk-delegation-service.test.ts`
tests the service's side. Neither needs a Rust compiler.

### Running Go's tools natively

The `go` command of a guest can have the build machine run Go's compiler,
assembler and linker. Two things turn it on:

- The operator names the directory of the native tools in the driver's
  environment: `WASM_POSIX_GUEST_GO_TOOLS=/opt/kandelo/go/pkg/tool/linux_amd64`.
  It must be an absolute path. Without it, every tool runs in the guest.
- The build sets `GOFLAGS=-toolexec=/usr/bin/kandelo-go-tool`. The `go` command
  then starts each tool through that program, which asks the host to run it and
  runs the guest's tool when the host refuses.

The native tools must be built from the same source as the guest's, patches
included. They need no patch of their own, because a Go tool builds for the
system that `GOOS` and `GOARCH` name, wherever it runs. The `go` command itself
runs in the guest, and so do the programs it builds and runs, such as tests and
`go generate`.

The tools write the paths they read into their output, so the driver does not
translate paths, as for rustc. A run stays in the guest unless all of these
hold:

- Every path in the command, and in the import, embed and argument files it
  names, is on a host-backed mount whose host directory has the same path. So
  are the working directory and the guest's Go installation.
- The first line of the guest's `VERSION` file is the release that the native
  compiler reports (`compile -V=full`).
- The command builds something for `GOOS=kandelo GOARCH=wasm32`, with options
  the driver knows. Questions about a tool (`-V=full`) stay in the guest.
- A link makes an ordinary program without C code. For one with C code (cgo)
  the linker runs the C compiler, which has to be the guest's.

The native tools get the guest's environment, except for the same variables as
rustc.

The unit tests in `crates/kandelo-cc/src/delegate/go.rs` cover the rules, and
`host/test/compiler-wrappers.test.ts` runs the program in a guest.
`host/test/sdk-delegation-service.test.ts` tests the service's side. None needs
Go.

### Trust boundary

A delegated tool runs as the host user, in a sandbox the supervisor builds
for each run. The sandbox lets it:

- read and write the writable host-backed mounts, and read the read-only
  ones;
- read the native copy of the guest SDK, clang's own headers, the native
  LLVM installation and compiler plugin, the driver itself, and the system
  libraries a native program needs (`/usr/lib` and `/System` on macOS;
  `/usr`, `/lib` and the dynamic loader's files on Linux; the Nix store
  where it exists);
- for rustc and Go's tools, read their own installation, and neither the SDK
  copy nor LLVM;
- write the service's private temporary directory and glue cache, and
  `/dev/null`;
- look up the metadata of any host path. Neither sandbox confines `stat`
  separately from reading a directory, so a guest can learn that a host
  path exists, and its size and times, but not what it holds.

Everything else is refused, including files a command reaches without
naming them: an `#include` or `#embed` of a host path, or a symbolic link
on a mount that leads out of it. The command then fails ("Operation not
permitted", or "file not found"), as it would in the guest, which cannot
see those files either. The compiler plugin is prepared before the sandbox
starts, because the tool may not write the plugin cache.

Within that, a guest reaches the mounts with the host user's permissions,
not the guest user's: through a delegated tool it can read any file on a
mount that the host user can read, whatever the file's guest mode. It
cannot write a read-only mount.

The program list decides which runs are eligible for delegation, not who
may ask. A listed program's guest process names its program when it asks,
and any guest process can send the same request; what it can obtain is a
run of one of the native driver's compile, link, archive and
symbol-listing modes, or of the rustc or Go tools the operator named, confined
as above. A defect in clang, lld or the
driver reached through crafted input runs with those same limits. Enable
delegation for builds whose mounts you would let the host user's compiler
read.

Delegation reads the guest SDK once, the first time it is used: the
headers in `/usr/include`, the libraries and pkg-config files directly in
`/usr/lib`, and the glue. Other directories in `/usr/lib`, such as
`/usr/lib/perl5`, are not copied, so a command that names a path in one
runs in the guest. A build that changes the guest's SDK sysroot
afterwards, for example by installing headers into `/usr/include`,
compiles against the earlier copy natively; do not enable delegation for
such a build. Homebrew and `make install` install into `/usr/local`, which
delegation reads from the guest's mount, not from a copy.

## Experimental memory-group translation

`wasm32posix-shared-memory ordinary.wasm -o grouped.wasm` prepares a separate
memory32 executable for a trusted sharing group. A guest starts a program in a
group with `kandelo-memgroup`, and the kernel finds the prepared build from the
ordinary executable's content
([creating and joining groups](shared-memory-groups.md#creating-joining-and-ending-groups)).
The Node and browser embedding launchers relay a host-launched root's
`memoryGroup` attribute for prepared bytes or installed paths;
an ordinary launch refuses the required `kandelo.memory-group.v3.memory`
import. Path launch keeps
the kernel's retained executable descriptor and credentials. Compatible
`posix_spawn` children of grouped parents use the same checked admission.
Packages may declare a derived ZIP output with `shared_memory_from` in their
own `package.toml`. The normal resolver prepares it through this SDK command,
and the shell installs it as a lazy alternative alongside ordinary executables.
See [producer-owned shared-memory outputs](package-management.md#shared-memory-outputs). Cage, Sway
and Sway/SFWBar profiles declare the memory group their launches start in
through `kandelo-memgroup`. Other shell launches keep ordinary execution, and normal computer
file persistence applies. See [the desktop launch contract](shared-memory-groups.md#shell-desktops-and-partial-development-images).
Ordinary programs, including PHP-FPM, keep their existing build and launch
behavior. Persistent writable shared mappings remain unsupported.

`NodeMachine.getMemoryGroupUsage()` and `BrowserMachine.getMemoryGroupUsage()`
provide copied admission and backing accounting without creating a group or
exposing memory. Every size is in bytes. Shared memory is counted once across
aliases; backing extent is capacity, not measured RAM. See [inspection units and lifetime semantics](shared-memory-groups.md#desktop-first-opt-in).

The command uses this checkout's normal SDK program version, ABI stamp and fork
instrumenter, then compiles the checked translation helpers and runs
`crates/shared-memory-instrument`. It retains the ordinary input, refuses stale
stamps and already translated input, and validates the emitted Wasm. A side
module needs `--side-module`, which translates a `cc -shared` library into the
variant a grouped process loads. Stamp the library first
(`cargo xtask stamp-abi-contract`), because the variant records the stamped
bytes' digest; then install the stamped library, and the variant at
`/usr/libexec/kandelo/memory-group/<sha256 of the stamped library>/program.wasm`
as a regular file reached without a symbolic link. The kernel admits it
against those bytes before a grouped `dlopen` loads it. The package resolver
derives these for packages
([side-module variants](package-management.md#shared-memory-outputs)), and a
grouped `dlopen` of a library without an admitted variant fails, naming the
boundary. The versioned memory import changes no function, global or table indices;
fork descriptor identities stay intact. This extension does not change the
frozen program ABI 56 or permit an ordinary host to substitute `env.memory`.

Before translation, the tool checks exact constant-returning markers in the
compiled helpers against every Rust layout declaration. Missing, stale or
malformed markers require a helper rebuild and leave existing output intact.
Every internal helper also needs its exact parameter/result signature, even
when the particular input program does not exercise that helper.
This checks compiled layout agreement without running helper code; it does not
replace the C memory-operation tests or prove arbitrary helper code correct.

`kandelo.memory-group` records artifact version 3, layout 3, thread attachment 2,
cooperative stop 3, execution barrier 1, ordered wait queue 2, source/helper hashes, and the original
logical page limits. Physical memory is group storage; host consumers must use
explicit virtual-memory operations rather than treat its buffer as guest memory.
The translator uses outlined checked accesses. Wrappers share an operation,
alignment and lane while receiving each instruction's original constant offset
as a private argument. A wrapper resolves an access that stays in one virtual
page inline, with the checked helper's own checks (bound root, no address
wrap, the extent by an acquire load of the page count, the entry's rights and
frame, atomic alignment); every other access calls the unchanged checked
helper, which validates the complete effective address and permissions. This
changes no public artifact interface. Other research optimization variants
remain separate.

Bulk copies validate both complete virtual ranges before writing. Contiguous
physical spans use an ordinary Wasm copy. Fragmented ranges can exceed the
per-replica scratch capacity: a page bitmap proves when chunked moves are safe,
while physical alias cycles use a bounded graph walk that preserves source
bytes and repeated destination mappings. If virtual aliases make the visited
bitmap too large, a compact bitmap can track their distinct physical pages.
The walk uses only the existing scratch allocation and scalar locals; scratch
capacity is not a copy-size limit. Very irregular unaligned alias graphs can
still be expensive when neither bitmap fits. Application performance of that
fallback remains unmeasured. Its stop checks do not acknowledge a mapping
barrier while physical cursors remain live.

Passive data initialization also accepts fragmented ranges larger than scratch.
It validates the whole destination and source before page-sized writes, using
the native data segment to check bounds and dropped state. Active segments are
dropped before the original start function runs; attaching a replica replays
neither active data nor start.

The mechanism fixture covers compiled C scalar, split-page, SIMD, atomic, bulk,
growth, alias, initialization and stop behavior in disposable Workers. The
physical pool uses one bitmap for host allocation and translated C growth,
zeroes reused pages before publication and preserves state on allocation refusal.
The matching physical-pool primitive and its standalone tests are included to
check host/C bitmap interoperability. Synthetic grow/retire cycles plateau,
including concurrent C Workers and host allocation. The pool primitive does not establish complete process retirement.

Version 3 adds an exact per-replica control block, a separate `__vm_replica`
global and source-function/loop checkpoints. A reversible execution barrier
does not authorize reclamation: a native waiter can acknowledge that barrier
while its physical target and wait node remain pinned. Pause preserves the
original native timeout and notification order; stop targets the exact replica,
and the returning helper owns node recycling. The exported `__vm_checkpoint`
also permits process-Worker import adapters to check an admitted root/replica
before a host call and in its return/failure path. That check must execute the
native Wasm helper; throwing a JavaScript RuntimeError is catchable by guest
exception handlers. The integrated Node/browser process import adapters bind
this check to the admitted execution generation before and after host calls.
Notifications wake translated guest wait nodes and native kernel listeners on
the physical status word. Native listeners do not consume the guest wake quota
or contribute to its return count. Host publication writes the body and status
before either wake; native listeners are notified after the queue unlocks.
The internal `__vm_worker_wait32` entry accepts a virtual byte address and an
exact root/replica binding for JavaScript-generated IPC. It translates and
checks the address, then uses the same queue and pause/stop checkpoints as a
source Wasm wait. A worker must bind this entry to its admitted replica; native
JavaScript waits on physical payload words cannot substitute for guest waits.
The integrated runtime binds those entries to exact kernel-authorized replicas.
Its grouped fork, exec, pthread, exit and destruction paths own their execution
and wait retirement fences. The translator's mechanism tests alone do not prove
that lifecycle contract; normal SDK/runtime tests exercise it separately.

Historical dynamic physical-growth experiments after peer Worker termination
fail on WebKit. The current JavaScriptCore backend provisions the complete
admitted group extent before launching participants; it does not raise the
group's capacity or allocation budget. Other browser engines grow as needed.
The developer desktop is usable within its bounded contract, but the combined
release gates, total-browser resource costs and remaining object/graphics
semantics are not complete. See [the shared-group contract](shared-memory-groups.md)
and [current validation and limits](https://github.com/Automattic/kandelo/blob/fb798e1ea88a065b343fcb06a28b0def9c96bc66/docs/measurements/2026-11-20-shared-memory-desktop-current.md).
