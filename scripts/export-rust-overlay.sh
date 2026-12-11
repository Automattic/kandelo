#!/usr/bin/env bash
# export-rust-overlay.sh: capture edits made in the private sysroot's
# rust-src library/ into sdk/rust/std-overlay/. The Rust SDK program does the
# work (crates/kandelo-rustc, src/sysroot.rs).
# Usage (inside scripts/dev-shell.sh):
#   scripts/export-rust-overlay.sh
set -euo pipefail
KANDELO_RUSTC_TOOL=kandelo-rust-export-overlay
. "$(cd "$(dirname "$0")/.." && pwd)/sdk/src/kandelo-rustc.sh"
