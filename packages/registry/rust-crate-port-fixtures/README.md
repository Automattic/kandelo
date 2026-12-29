# Rust crate-port acceptance sources

This optional fixture-data package prepares an offline Cargo workspace whose
committed `Cargo.lock` selects registry `libc` 0.2.192 and `psm` 0.1.21. The
recipe runs `cargo vendor --locked`; it compiles nothing on the build machine
and writes only under the resolver's work and output roots. The declared
output is `share/kandelo/rust-crate-port-fixtures.zip`; it contains sources
and licenses, and `psm`'s own prebuilt `src/arch/wasm32.o`, which the Kandelo
port does not use.

Guest acceptance (`host/node/test/rust-crate-ports-in-guest.test.ts` and its
browser twin) copies this tree into the persistent VFS and runs
`cargo run --offline --locked -j1`. The SDK's `cargo` builds `libc` and `psm`
as its Kandelo ports from a private lockfile
(`crates/kandelo-rustc/src/sdk_crates.rs`); the program then switches to heap
stacks through `psm`, nested, and checks the frames it left there. The
acceptance also requires the project's `Cargo.lock` to be unchanged.

`psm` builds `cc` as a build dependency. Guest rustc compiles it on WebKit
as well here, so every host builds and runs the program (unlike
`rust-native-fixtures`, for reasons not yet understood). The program
keeps its recursion shallow (32 KiB frames) because each level is also a
call on the browser engine's much smaller native stack.

The vendored set excludes `stacker`: its Windows dependencies would make the
fixture about 79 MB. Host builds cover `stacker` itself with
`programs/rust/stacker-demo`.
