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
Swift runtime and standard library still need Kandelo build support. The
first guest application should use ordinary Swift with ARC and the Musl
module. The existing D guest checks provide POSIX cases for process pipes,
pthreads and loopback sockets. Run the same cases through Swift after the
runtime and its C interop build.
