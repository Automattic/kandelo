# Rust profiler runtime

This component builds LLVM's instrumentation runtime and Rust's upstream
`profiler_builtins` crate for `wasm32-unknown-kandelo-std`. It supplies the
runtime that `-C instrument-coverage` expects to find in the target sysroot.
`rust-profiler-runtime-bundle` installs it for the shell and standalone SDK.

The LLVM source is the exact submodule pinned by the SDK's Rust compiler.
The wrapper crate and its source list come from the same pinned compiler's
immutable `rust-src` component. The build checks that compiler commit,
uses the target by name, and verifies that every C/C++ archive member is a
wasm32 object. Upstream's Wasm platform guards select the implementation;
no Linux or WASI platform identity is injected.

Rust's wrapper crate links `core`, and rustc accepts it only beside the
exact `core` it was compiled against. The recipe therefore builds it against
the `rust-std.zip` of the `rustc` package, the std it is installed with. Its native
archive is bundled into the rlib through ordinary rustc static linking.
The separate C archive is also available for explicit SDK integration.

`host/node/test/rust-coverage-in-guest.test.ts` and its browser counterpart build
an ordinary Cargo project with `-C instrument-coverage` inside Kandelo, on
Node, Chromium, Firefox and WebKit. The matching guest LLVM 23.1.8 tools merge
the profiles written at normal process exit, report them as JSON, text and
HTML, and reject corrupt ones. Crash and abort flushing has not been validated.
