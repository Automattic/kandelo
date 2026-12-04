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
   headers and includes the BSD `fts.h` extension only when the SDK
   supplies it.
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
driver sends executable links to `wasm32posix-cc` and uses Swift's Kandelo
startup object and static library paths. Check target selection and link
planning in the patched driver checkout with
`swift test --filter 'TripleTests|LinkJobTests/linkKandeloExecutable'`.
`build-program.sh` below does not use this driver yet.

## Build the compiler

Check out the release sources with Swift's `utils/update-checkout --clone
--skip-history --tag swift-6.4.2-RELEASE`, apply the patches, and build the
host compiler. On an ARM64 Mac with Xcode:

```sh
swift/utils/build-script --release --assertions --skip-build-benchmarks \
    --skip-ios --skip-tvos --skip-watchos --skip-xros \
    --build-embedded-stdlib=0 --swift-darwin-supported-archs=arm64 \
    --llvm-targets-to-build="AArch64;ARM;WebAssembly" \
    "--extra-llvm-cmake-options=-DBUILTINS_arm64-apple-darwin_COMPILER_RT_FORCE_BUILD_BAREMETAL_MACHO_BUILTINS_ARCHS:STRING=" \
    --bootstrapping=hosttools --build-subdir=kandelo
```

This host build uses Xcode's toolchain, outside `scripts/dev-shell.sh`.
Building the compiler from the dev shell is still to be done.

## Build the runtime and standard library

With the Kandelo wasm32 sysroot built and the `libcxx` package resolved
(`cargo xtask build-deps resolve libcxx --arch wasm32`), run from the dev
shell. The script prints the install tree.

```sh
scripts/dev-shell.sh sdk/swift/build-stdlib.sh "$swift_source" \
    "$swift_source/../build/kandelo" "$libcxx" "$build_dir" "$install_dir"
```

## Build and run a program

`build-program.sh` compiles with the patched `swiftc`, links through
`wasm32posix-cc` with the Swift runtime and libc++, then applies fork
instrumentation and the program ABI stamp.

```sh
scripts/dev-shell.sh sdk/swift/build-program.sh \
    "$swift_source/../build/kandelo/swift-macosx-arm64/bin" "$install_dir/usr" \
    "$libcxx" posix.wasm -parse-as-library -O sdk/swift/test/posix.swift
scripts/dev-shell.sh npx tsx examples/run-wasm.ts posix.wasm
```

`test/posix.swift` checks ARC deinitialization and moves a byte through a
real POSIX pipe. `test/target.swift` checks the platform conditions with
`swift-frontend -typecheck -parse-stdlib -target wasm32-unknown-kandelo-musl`.

## The compiler inside a guest

`build-guest.sh` cross-builds Swift's LLVM and Clang libraries, cmark,
`swift-frontend` and the standard library for Kandelo. It prints its two
outputs: `swift-frontend.wasm`, fork-instrumented and stamped like every
Kandelo program, and `swift-usr.zip`, a `/usr` tree with the standard
library, Clang's builtin headers and `share/swift/swiftc-target.args`. It
needs the host build above from the same patched checkout (its TableGen,
`swiftc` and build tools run on the build machine) and the wasm32 `libcxx`
and `libuuid` packages.

```sh
scripts/dev-shell.sh sdk/swift/build-guest.sh "$checkout" \
    "$checkout/build/kandelo" "$libcxx" "$libuuid" "$work_dir"
```

Swift 6 requires the compiler's Swift-written parts, the SIL optimizer
among them. The host `swiftc` compiles them for Kandelo, using C++ interop,
against the standard library built in the same tree
(`BOOTSTRAPPING_MODE=CROSSCOMPILE`). swift-syntax is not built, so macros
and the Swift-written parser are unavailable. `libSwiftScan`, the dependency
scanner library for the separate `swift-driver`, is not built either.

The guest compiler is the first 32-bit Swift compiler host in this tree:
`swift-6.4.2-kandelo-host.patch` fixes the 64-bit assumptions it hit.

`host/test/fixtures/swift-compiler.ts` builds a guest image with the
compiler, `swift-usr.zip`, the Kandelo C/C++ SDK (`kandelo-sdk.zip` from
`kandelo-sdk-browser-bundle`) and `wasm-fork-instrument`, all as lazy files.
`test/guest-swift.ts` (Node.js) and
`apps/browser-demos/test/swift-in-guest.spec.ts` (Chromium, Firefox and
WebKit) compile `test/posix.swift` with the guest `swift-frontend`, link it
with the guest `wasm32posix-cc` and run it.

```sh
scripts/dev-shell.sh ./node_modules/.bin/tsx sdk/swift/test/guest-swift.ts \
    "$kernel_wasm" "$kandelo_sdk_zip" "$fork_instrument_wasm" \
    "$work_dir/swift-frontend.wasm" "$work_dir/swift-usr.zip"
cd apps/browser-demos
../../scripts/dev-shell.sh env KANDELO_SWIFT_GUEST_DIR="$work_dir" \
    KANDELO_SDK_ZIP="$kandelo_sdk_zip" \
    KANDELO_GUEST_FORK_INSTRUMENT="$fork_instrument_wasm" \
    npx playwright test test/swift-in-guest.spec.ts
```

The dev shell does not pass its caller's environment through, so the test's
inputs go through `env` inside it. The browser test uses a persistent root
filesystem by default; `KANDELO_SWIFT_EPHEMERAL=1`, set the same way, runs
it on an ephemeral one.

Status: the guest compiles, links and runs `test/posix.swift` on Node.js
and in Chromium, Firefox and WebKit, on ephemeral and persistent root
filesystems. Times with an ephemeral root filesystem:

| Host | Compile | Link | Run |
|---|---|---|---|
| Node.js | 5.3 s | 16.3 s | 0.2 s |
| Chromium | 4.9 s | 13.7 s | 0.1 s |
| Firefox | 4.9 s | 20.4 s | 0.2 s |
| WebKit | 7.0 s | 46.7 s | 0.1 s |

Limits:

- `swift-frontend.wasm` imports no fork entry, but it can `dlopen`, so
  `wasm-fork-instrument` keeps every function whose calls may reach a
  loaded library resumable, in case that library forks: 92,408 of its
  112,478 functions. The instrumenter's compiler-facts analysis runs only for
  modules that import `kernel_fork`, so a module that can `dlopen` and does
  not fork gets this full closure (see the analysis table in
  `docs/fork-instrumentation.md`). Instrumentation takes about 30 seconds
  and grows the module from 93 MB to 155 MB. The final `wasm-opt -Os`
  shrinks it to 142 MB and takes about 28 minutes. On macOS it fails with
  `SIGBUS` unless run with `BINARYEN_CORES=1`.
- On a persistent root filesystem, linking needs the kernel change
  "Kernel: Persist large mapping publications in batches". Without it,
  `wasm-ld`'s 46 MB output mapping exhausts the kernel's I/O budget, and
  the link fails with `I/O error`.
- Without `-sdk`, as for `--version`, the compiler warns that it found no C
  library; compiles pass `-sdk /usr/lib/kandelo/wasm32posix/sysroot`.
