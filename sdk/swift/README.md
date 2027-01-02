# Swift on Kandelo

Status: prototype. A patched Swift 6.4.2 compiler builds the Swift runtime and
the core standard library for Kandelo, and Swift programs link through the
Kandelo C SDK. `test/posix.swift` runs on Node.js, Chromium, Firefox and
WebKit. Concurrency, string processing (`Regex`), Foundation, Swift's test
support modules and C++ interop are not built yet.

The target is `wasm32-unknown-kandelo-musl`. Its Swift platform condition is
`os(Kandelo)`, and its runtime resource name is `kandelo`. It uses the
existing Kandelo musl sysroot and libc++, links statically, and uses POSIX
threads.

## Patches

Apply these patches in order to upstream Swift `swift-6.4.2-RELEASE`
(`83eb12448e4323abbf81b0153dced2faff02d22f`). They add Kandelo as a platform
and change no code generation or runtime behavior:

1. `swift-6.4.2-kandelo-target.patch` recognizes the triple and
   `os(Kandelo)`.
2. `swift-6.4.2-kandelo-musl.patch` adds the Clang module behind the `Musl`
   overlay. Swift's static Linux SDK map requires a split musl header tree;
   the Kandelo map imports the SDK's ordinary public musl headers. On Wasm
   the umbrella header omits the Linux register and process inspection
   headers, and includes the BSD `fts.h` extension and the STREAMS
   `stropts.h` and `sys/stropts.h` headers only when the SDK supplies them.
   Kandelo's SDK ships no STREAMS headers, since it implements no STREAMS.
3. `swift-6.4.2-kandelo-sdk.patch` adds the `KANDELO` CMake SDK: static Wasm
   libraries, POSIX threads and the Kandelo module map. CMake's `Kandelo`
   system name, set by `sdk/cmake/kandelo-toolchain.cmake`, selects it as the
   runtime build's host SDK, and links the compiler built for Kandelo
   against that SDK's runtime. Its `static-executable-args.lnk` lists the
   libraries a Swift executable links and sets the function-table base
   described below.
4. `swift-6.4.2-kandelo-runtime.patch` selects Kandelo's `<endian.h>` in the
   runtime and adds `os(Kandelo)` to the `Musl` overlay's signal, semaphore
   and `timespec`/`timeval` conversions, which match musl's values.
5. `swift-6.4.2-kandelo-host.patch` is needed only to build the compiler to
   run inside Kandelo. Two compiler data structures pack a 3-bit kind into
   pointer bits that a 32-bit host does not have, and one self-test uses a
   64-bit literal. When the Swift-written compiler modules are
   cross-compiled, they now find SwiftShims in the target's resource
   directory instead of also importing the build compiler's copy.

The compiler running inside Kandelo also needs three patches applied to
Swift's `llvm-project` checkout:

- `llvm-project-swift-6.4.2-kandelo.patch`: LLVM's `Error.h` uses `errno`
  without including `<cerrno>`, which matters when Swift imports it as a
  Clang module.
- `llvm-project-swift-6.4.2-kandelo-spawn.patch`: LLVM starts child
  processes with `posix_spawn` only. Its fork fallback, for detached
  processes and memory limits, is otherwise the compiler's only fork path,
  and it would make most of `swift-frontend` resumable at fork. The D SDK
  carries the same change for LDC's LLVM.
- The guest clang package's
  `packages/registry/clang/patches/0004-wasm-path-statvfs.patch`.

Two parts of the target contract live in Kandelo instead of the patches:

- `swiftc-target.args` holds the target part of the C SDK's compile contract
  (`-D__unix__`, `-matomics`, `-mbulk-memory`, `-fno-trapping-math`) as
  `-Xcc` options. Swift takes its Wasm target features from its Clang
  importer, so every Swift compile for Kandelo passes this file; without it,
  the objects cannot link into Kandelo's shared-memory programs. Wasm
  exception handling is left to C++ objects; Swift code does not unwind.
- Swift's runtime treats every value below 4096 as a spare pointer
  representation (`SWIFT_ABI_WASM32_LEAST_VALID_POINTER`), as on WASI.
  Kandelo's data starts at 0x110000, and Swift executables link with
  `--table-base=4096` so that no function pointer is below 4096 either. The
  Kandelo C driver accepts a caller's table base of 3 or more; see
  `docs/sdk-guide.md`.

Apply `swift-driver-6.4.2-kandelo.patch` to upstream Swift Driver
`swift-6.4.2-RELEASE` (`174567a5681a9a949bcd52f821deb8fa65105434`). The
driver sends executable links to `wasm32-kandelo-cc` and uses Swift's Kandelo
startup object and static library paths. Check target selection and link
planning in the patched driver checkout with
`swift test --filter 'TripleTests|LinkJobTests/linkKandeloExecutable'`.
`build-program.sh` below does not use this driver yet.

## Build the compiler

The optional `swift` package builds everything below through the normal
resolver from pinned tag archives, and `swift-browser-bundle` stages its
output as `swift.zip`; see the
[`swift` README](../../packages/registry/swift/README.md). To build
by hand, unpack `swift`, `llvm-project` and `cmark` (`swift-cmark`) at
`swift-6.4.2-RELEASE` side by side in one directory and apply the patches
with `sdk/swift/apply-patches.sh "$checkout"`.

Swift's compiler is partly written in Swift, so building it needs an existing
Swift compiler. The flake's `swift-bootstrap` package is Swift 6.4.2 from
Nix; it is not part of the dev shell. `build-host.sh` builds Swift's LLVM and
Clang libraries with the dev shell's C++ compiler, then the patched
`swift-frontend` for the build machine, with the bootstrap compiler compiling
its Swift-written parts (Swift's `HOSTTOOLS` bootstrapping). The result only
targets WebAssembly and has no host standard library.

```sh
nix build --out-link .scratch/swift-bootstrap .#swift-bootstrap
scripts/dev-shell.sh sdk/swift/build-host.sh "$checkout" \
    .scratch/swift-bootstrap "$checkout/build"
```

## Build the runtime and standard library

With the Kandelo wasm32 sysroot built and the `libcxx` package resolved
(`cargo xtask build-deps resolve libcxx --arch wasm32`), run from the dev
shell. The script prints the install tree.

```sh
scripts/dev-shell.sh sdk/swift/build-stdlib.sh "$checkout/swift" \
    "$checkout/build" "$libcxx" "$build_dir" "$install_dir"
```

## Build and run a program

`build-program.sh` compiles with the patched `swiftc`, links through
`wasm32-kandelo-cc` with the Swift runtime and libc++, then applies fork
instrumentation and the program ABI stamp.

```sh
scripts/dev-shell.sh sdk/swift/build-program.sh \
    "$checkout/build/swift-host/bin" "$install_dir/usr" \
    "$libcxx" posix.wasm -parse-as-library -O sdk/swift/test/posix.swift
scripts/dev-shell.sh npx tsx examples/run-wasm.ts posix.wasm
```

`test/posix.swift` checks ARC deinitialization and moves a byte through a
real POSIX pipe. `test/target.swift` checks the platform conditions with
`swift-frontend -typecheck -parse-stdlib -target wasm32-unknown-kandelo-musl`.

## The compiler inside a guest

`build-guest.sh` cross-builds Swift's LLVM and Clang libraries, cmark,
`swift-frontend` and the standard library for Kandelo. It prints its
output, `$work_dir/install/usr`, a `/usr` tree with `bin/swift-frontend`
(fork-instrumented and stamped like every Kandelo program), the standard
library, Clang's builtin headers, `share/swift/swiftc-target.args` and the
upstream licenses. It needs `build-host.sh`'s output from the same patched
sources (its TableGen, `swiftc` and build tools run on the build machine)
and the wasm32 `libcxx` and `libuuid` packages. The `swift` package runs
both scripts and installs that tree; `swift-browser-bundle` stages it as
`swift.zip`. By hand, archive the tree the same way:

```sh
scripts/dev-shell.sh sdk/swift/build-guest.sh "$checkout" \
    "$checkout/build" "$libcxx" "$libuuid" "$work_dir"
bash images/vfs/scripts/create-deterministic-zip.sh \
    "$work_dir/install/usr" "$work_dir/swift.zip"
```

Swift 6 requires the compiler's Swift-written parts, the SIL optimizer
among them. The host `swiftc` compiles them for Kandelo, using C++ interop,
against the standard library built in the same tree
(`BOOTSTRAPPING_MODE=CROSSCOMPILE`). swift-syntax is not built, so macros
and the Swift-written parser are unavailable. `libSwiftScan`, the dependency
scanner library for the separate `swift-driver`, is not built either.

The guest compiler is the first 32-bit Swift compiler host in this tree:
`swift-6.4.2-kandelo-host.patch` fixes the 64-bit assumptions it hit.

`host/test/fixtures/swift-compiler.ts` builds a guest image that mounts
`swift.zip` and the Kandelo C/C++ SDK (`kandelo-sdk.zip` from
`kandelo-sdk-browser-bundle`) at `/usr` as lazy archives, with
`wasm-fork-instrument` as a lazy file. `test/guest-swift.ts` (Node.js) and
`apps/browser-demos/test/swift-in-guest.spec.ts` (Chromium, Firefox and
WebKit) compile `test/posix.swift` with the guest `swift-frontend`, link it
with the guest `wasm32-kandelo-cc` and run it.

```sh
scripts/dev-shell.sh ./node_modules/.bin/tsx sdk/swift/test/guest-swift.ts \
    "$kernel_wasm" "$kandelo_sdk_zip" "$fork_instrument_wasm" "$swift_zip"
cd apps/browser-demos
../../scripts/dev-shell.sh env KANDELO_SWIFT_BUNDLE="$swift_zip" \
    KANDELO_SDK_ZIP="$kandelo_sdk_zip" \
    KANDELO_GUEST_FORK_INSTRUMENT="$fork_instrument_wasm" \
    npx playwright test test/swift-in-guest.spec.ts
```

The dev shell does not pass its caller's environment through, so the test's
inputs go through `env` inside it. The browser test uses a persistent root
filesystem by default; `KANDELO_SWIFT_EPHEMERAL=1`, set the same way, runs
it on an ephemeral one.

`apps/browser-demos/test/swift-shell.spec.ts` runs the same program in the
app's own shell, built with the optional compilers, when
`KANDELO_EXTENDED_SHELL=1` is set.

Status: the guest compiles, links and runs `test/posix.swift` on Node.js
and in Chromium, Firefox and WebKit, on ephemeral and persistent root
filesystems, from the `swift-browser-bundle` package's `swift.zip`. Times
in seconds, on an ARM64 Mac; compile and run times are from the ephemeral
runs, and the Node.js test runs only the ephemeral case:

| Host | Compile | Link (ephemeral) | Link (persistent) | Run |
|---|---|---|---|---|
| Node.js | 3.4 | 12.1 | not run | 0.1 |
| Chromium | 3.7 | 12.6 | 24.7 | 0.1 |
| Firefox | 4.3 | 18.2 | 33.1 | 0.1 |
| WebKit | 3.8 | 14.0 | 25.9 | 0.1 |

Limits:

- `swift-frontend` imports no fork entry. Swift's CMake links it with
  `-ldl`, so `build-guest.sh` declares `-Wl,--no-kandelo-fork-for-plugins`:
  the compiler loads no plugin (macros are not built) and starts its tools
  with `posix_spawn`. It can still `dlopen` and start threads, so
  `wasm-fork-instrument` adds its module state and the table guards that
  keep each thread's function table current, but makes no function
  resumable (see "Plugins and fork" in `docs/sdk-guide.md`). This needs the
  fork-instrumentation changes "Fork instrument: Let programs load plugins
  without keeping fork" and "SDK: Let builds declare that plugins never
  fork". Instrumentation, including the instrumenter's final `wasm-opt
  -Os`, turns the 100 MB link output (without its custom sections) into an
  87 MB module.
- LLVM's mapped-memory support calls `mprotect`, which libc.a does not
  define, so the compiler links the SDK's opt-in `-lkandelo-mprotect`, as
  the clang package does. It refuses executable requests; the compiler
  does not JIT.
- On a persistent root filesystem, linking needs the kernel change
  "Kernel: Persist large mapping publications in batches". Without it,
  `wasm-ld`'s 46 MB output mapping exhausts the kernel's I/O budget, and
  the link fails with `I/O error`.
- Without `-sdk`, as for `--version`, the compiler warns that it found no C
  library; compiles pass `-sdk /usr`, the guest's wasm32 sysroot.
