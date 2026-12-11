# shellcheck shell=bash
# The build environment of package recipes that compile Rust for Kandelo.
# Source inside a subshell: these Cargo overrides must not escape to the
# repository's host Cargo (including install_local_binary).
#
# The Rust SDK program does the work (crates/kandelo-rustc,
# src/package_env.rs) and prints the variables it sets.
# WHY shell: recipes source this file so that those variables land in their
# own shell; a program cannot export into its caller.

# Usage: kandelo_package_rust_guest_env REPO WORK
# Export the compiler flags and private Cargo home of every guest Rust build.
# A package that builds a second Kandelo std (rustc ships one) calls this
# directly, before kandelo_package_rust_build_env writes the Cargo config.
kandelo_package_rust_guest_env() {
    local exports
    exports="$(KANDELO_RUSTC_TOOL=kandelo-rust-package-env \
        bash "$1/sdk/src/kandelo-rustc.sh" guest-env "$@")" || return
    eval "$exports"
}

# Usage: kandelo_package_rust_build_env REPO SRC WORK PATCHES
# Also assemble the private Rust sysroot in SRC/.kandelo-rust, keep the
# helper's directories out of SRC's Cargo workspace, pin Cargo.lock's libc
# to the Kandelo fork, vendor the crate graph, and apply the SDK's crate
# ports and PATCHES (<crate>-<version>.patch) as path overrides in
# $CARGO_HOME/config.toml, then build offline.
kandelo_package_rust_build_env() {
    local exports
    exports="$(KANDELO_RUSTC_TOOL=kandelo-rust-package-env \
        bash "$1/sdk/src/kandelo-rustc.sh" build-env "$@")" || return
    eval "$exports"
}
