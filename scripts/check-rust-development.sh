#!/usr/bin/env bash
# The guest Rust development lane: `xtask check-rust-development`
# (tools/xtask/src/check_rust_development.rs). Run inside
# scripts/dev-shell.sh after building the SDK and fixture packages:
#   scripts/check-rust-development.sh <node|browser> SDK.zip NATIVE-FIXTURES.zip CRATE-PORT-FIXTURES.zip
set -euo pipefail
repo="$(cd "$(dirname "$0")/.." && pwd)"
host="$(rustc -vV | sed -n 's/^host: //p')"
cd "$repo"
exec cargo run --quiet --locked -p xtask --target "$host" -- check-rust-development "$@"
