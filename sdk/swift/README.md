# Swift on Kandelo

The initial frontend target is `wasm32-unknown-kandelo-musl`. Its Swift
platform condition is `os(Kandelo)`, and its runtime resource name is
`kandelo`. The target uses the existing Kandelo musl sysroot.

Apply `swift-6.4.2-kandelo-target.patch` to upstream Swift
`swift-6.4.2-RELEASE` (`83eb12448e4323abbf81b0153dced2faff02d22f`). With a
frontend built from that source, check target recognition through the
ordinary compiler frontend:

```sh
scripts/dev-shell.sh /path/to/swift-frontend -print-target-info \
    -target wasm32-unknown-kandelo-musl
scripts/dev-shell.sh /path/to/swift-frontend -typecheck -parse-stdlib \
    -target wasm32-unknown-kandelo-musl sdk/swift/test/target.swift
```

Apply `swift-6.4.2-kandelo-musl.patch` to the same Swift source for the
Clang module behind the `Musl` overlay. Swift's static Linux SDK map
requires a split musl header tree. The Kandelo map imports the SDK's
ordinary public musl headers, retaining `bits/alltypes.h`. On Wasm the
umbrella header omits the Linux register and process inspection headers
and includes the BSD `fts.h` extension only when the SDK supplies it.

With the Kandelo wasm32 sysroot built, check the Clang module from the
development shell. `swift_source` is the root of the patched checkout.

```sh
source sdk/activate.sh
printf '#pragma clang module import SwiftMusl\n' | \
    wasm32posix-cc -x c -fsyntax-only -fmodules -fimplicit-modules \
    -fmodule-map-file="$swift_source/stdlib/public/Platform/kandelo-musl.modulemap" -
```

Apply `swift-6.4.2-kandelo-sdk.patch` for the Swift CMake SDK
configuration. Add `KANDELO` to `SWIFT_SDKS` alongside the host SDK and
set `SWIFT_KANDELO_SYSROOT_PATH` to the built Kandelo wasm32 sysroot.
The Kandelo SDK selects static Wasm libraries, POSIX threads, and the
Kandelo module map for the `Musl` overlay.

Apply `swift-6.4.2-kandelo-abi.patch` after the SDK patch. On Kandelo,
Swift's compiler and runtime reserve only the null representation as
an extra inhabitant of function pointers. This allows the Kandelo
linker to keep its normal table layout. The patch also stages the
static executable link arguments under `lib/swift_static/kandelo`.

Apply `swift-driver-6.4.2-kandelo.patch` to upstream Swift Driver
`swift-6.4.2-RELEASE` (`174567a5681a9a949bcd52f821deb8fa65105434`).
The driver sends executable links to `wasm32posix-cc` and uses Swift's
Kandelo startup object and static library paths. To check target
selection and link planning in the patched driver checkout, run:

```sh
swift test --filter 'TripleTests|LinkJobTests/linkKandeloExecutable'
```

The full Swift runtime and standard library build and the compiler
frontend with these patches still need verification. The Kandelo
guest executable also needs the SDK's ordinary post-link ABI stamp
and fork instrumentation before it can be launched.

Build `test/posix.swift` with the Kandelo Swift runtime and Musl module for
the first guest smoke test. It checks ARC deinitialization and transfers a
byte through a real POSIX pipe. The existing D guest checks also provide
cases for subprocess pipes, pthreads and loopback sockets.
