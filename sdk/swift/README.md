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
Kandelo module map for the `Musl` overlay. The Swift driver still needs
support for linking through `wasm32posix-cc`, and the full runtime and
standard library build still needs verification.

Build `test/posix.swift` with the Kandelo Swift runtime and Musl module for
the first guest smoke test. It checks ARC deinitialization and transfers a
byte through a real POSIX pipe. The existing D guest checks also provide
cases for subprocess pipes, pthreads and loopback sockets.
