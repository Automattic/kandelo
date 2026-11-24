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
(`83eb12448e4323abbf81b0153dced2faff02d22f`):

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
   runtime build's host SDK.
4. `swift-6.4.2-kandelo-abi.patch` reserves only the null representation as
   an extra inhabitant of a pointer, because Kandelo can place functions at
   low table indices and data at low addresses. It stages the static
   executable link arguments under `lib/swift_static/kandelo`. For the
   Kandelo triple, the Clang importer adds the target part of the C SDK's
   compile contract (`-D__unix__`, `-matomics`, `-mbulk-memory`,
   `-fno-trapping-math`), so Swift objects carry the same Wasm features and
   link into shared-memory programs. Wasm exception handling is left to C++
   objects; Swift code does not unwind.
5. `swift-6.4.2-kandelo-runtime.patch` selects Kandelo's `<endian.h>` in the
   runtime and adds `os(Kandelo)` to the `Musl` overlay's signal, semaphore
   and `timespec`/`timeval` conversions, which match musl's values.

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
