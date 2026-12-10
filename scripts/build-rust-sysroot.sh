#!/usr/bin/env bash
# build-rust-sysroot.sh: bring the build machine's private Rust sysroot
# (~/.kandelo/rust, or KANDELO_RUST_DIR) up to date. The Rust SDK program
# (crates/kandelo-rustc, src/sysroot.rs) assembles it and installs itself
# there as rustc-kandelo, the RUSTC for Kandelo builds.
# Usage (inside scripts/dev-shell.sh):
#   scripts/build-rust-sysroot.sh
#   RUSTC=$HOME/.kandelo/rust/rustc-kandelo cargo build --target wasm32-unknown-kandelo-std
set -euo pipefail
KANDELO_RUSTC_TOOL=kandelo-rust-sysroot
. "$(cd "$(dirname "$0")/.." && pwd)/sdk/src/kandelo-rustc.sh"
