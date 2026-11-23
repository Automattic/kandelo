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

This stage adds frontend target recognition. The Swift driver and static
Swift runtime and standard library still need Kandelo build support.

Build `test/posix.swift` with the Kandelo Swift runtime and Musl module for
the first guest smoke test. It checks ARC deinitialization and transfers a
byte through a real POSIX pipe. The existing D guest checks also provide
cases for subprocess pipes, pthreads and loopback sockets.
