# shellcheck shell=bash
# Run this checkout's Rust SDK program (crates/kandelo-rustc) as the tool
# named by KANDELO_RUSTC_TOOL. Sourced by sdk/bin/wasm32-kandelo-cargo and
# scripts/build-rust-sysroot.sh, so "$@" is the caller's arguments. Kandelo
# runs the same program, built for the Kandelo target.
#
# WHY shell: this is the entry point that builds the Rust program; it runs
# Cargo, which skips an up-to-date build, then replaces itself with the
# program. Build diagnostics are printed only on failure.
__kandelo_rustc_repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
command -v cargo >/dev/null 2>&1 || {
    echo "$KANDELO_RUSTC_TOOL: cargo is not on PATH; run inside scripts/dev-shell.sh" >&2
    exit 1
}
__kandelo_rustc_host="$(env -u RUSTC rustc -vV | sed -n 's/^host: //p')"
# Its own target directory: the SDK can run inside another Cargo build that
# holds the workspace target directory's lock. A caller's Rust settings are
# for the Kandelo target, not for this build machine program.
__kandelo_rustc_target="$__kandelo_rustc_repo/sdk/.build/kandelo-rustc-target"
if ! __kandelo_rustc_output="$(cd "$__kandelo_rustc_repo" && env \
    -u RUSTFLAGS -u CARGO_ENCODED_RUSTFLAGS -u CARGO_BUILD_RUSTFLAGS \
    -u CARGO_BUILD_TARGET -u CARGO_TARGET_DIR -u CARGO_BUILD_TARGET_DIR \
    -u RUSTC -u RUSTC_WRAPPER -u RUSTC_WORKSPACE_WRAPPER -u KANDELO_GUEST_PROGRAM_ABI_DIGEST \
    cargo build --quiet --release --locked -p kandelo-rustc --bin kandelo-rustc \
        --target "$__kandelo_rustc_host" --target-dir "$__kandelo_rustc_target" 2>&1)"; then
    printf '%s\n' "$__kandelo_rustc_output" >&2
    echo "$KANDELO_RUSTC_TOOL: building crates/kandelo-rustc failed" >&2
    exit 1
fi
exec -a "$KANDELO_RUSTC_TOOL" "$__kandelo_rustc_target/$__kandelo_rustc_host/release/kandelo-rustc" "$@"
