# Rust SDK entry points

`kandelo-rustc` is the Kandelo SDK's `rustc`, `cargo`, `rustdoc` and
`clippy-driver`, selected by the name it runs as. Kandelo and the build
machine run this same program; `src/layout.rs` is the only place they
differ:

- Inside Kandelo, the experimental `kandelo-rust-sdk` bundle installs it as
  `/usr/bin/kandelo-rustc`, with `rustc`, `wasm32-kandelo-rustc` and `cargo`
  links, in front of the upstream tools in `/usr/libexec`.
- On the build machine, `sdk/bin/wasm32-kandelo-cargo` and
  `scripts/build-rust-sysroot.sh` build it from this checkout
  (`sdk/src/kandelo-rustc.sh`). Its `src/sysroot.rs` assembles the private
  sysroot in `~/.kandelo/rust` (or `KANDELO_RUST_DIR`) and installs the
  program there as `rustc-kandelo`, with the `kandelo-rust.json` layout it
  reads. Cargo runs Kandelo programs through `examples/run-wasm.ts`.

Cargo invokes rustc for version, target and filename probes as well as
compilation. The `rustc` entry point supplies the custom target's sysroot
and unstable-target flag for all of them, and adds the SDK's identity to
`rustc -vV`, so Cargo rebuilds crates when the SDK changes. It reads linked
paths from Cargo's JSON artifact stream, forwarding the compiler's
diagnostics unchanged; direct human-diagnostic invocations use a filename
query. It prepares every linked WebAssembly module with `wasm-fork-instrument`
(names, debug source lines, and fork instrumentation for modules importing
`kernel.kernel_fork`) and stamps the program ABI contract. The instrumenter
performs normal optimization, validation and atomic publication; a failure
propagates to Cargo. `KANDELO_RUSTC_PREPARE=0` skips this preparation for
package recipes, whose install step prepares programs under the package's
fork policy.

The `cargo` entry point sets the C tool defaults for build scripts, selects
the SDK's rustc, and builds registry `libc` and `psm` as the SDK's crate
ports (`src/sdk_crates.rs`; `sdk/rust/README.md`).

It is a workspace crate, like `kandelo-cc`: the `kandelo-rustc` package
stages it with its path dependencies and the workspace lockfile, and builds
it with the shared Rust package environment and libc fork.

See `docs/rust-target.md` for supported workflows and acceptance tests.
