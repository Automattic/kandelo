# shellcheck shell=bash
#
# Prepare a staged librsvg source tree to build its Rust crates for
# wasm32-unknown-kandelo-std. Sourced by build-librsvg.sh (the library,
# through upstream's meson + cargo-c) and by the rsvg-convert package (the
# program, through cargo).
#
#   librsvg_rust_build_env <repo-root> <src-dir> <work-dir> <dep-pkg-config-path>
#
# The crate graph is every Rust package's (scripts/package-rust-build-env.sh):
# the private sysroot, Cargo.lock's libc moved to the fork, the vendored
# crates and the crates in patches/ overridden, then offline. The overrides
# live in $CARGO_HOME/config.toml: meson runs cargo from its build directory
# with --manifest-path, and cargo finds .cargo/config.toml from its working
# directory, not from the manifest. On top of that it sets pkg-config for the
# gtk-rs -sys crates and librsvg's build script, static, over the dependency
# closure (what librsvg's meson.build sets for a static build).
#
# Also sets LIBRSVG_RUST_TARGET and LIBRSVG_RUSTC (the SDK's rustc, which
# meson must use to query the target).

librsvg_rust_build_env() {
    local repo_root="$1" src_dir="$2" work_dir="$3" dep_pkg_config_path="$4"
    LIBRSVG_RUST_TARGET="wasm32-unknown-kandelo-std"
    # shellcheck source=../../../scripts/package-rust-build-env.sh
    source "$repo_root/scripts/package-rust-build-env.sh"
    kandelo_package_rust_build_env "$repo_root" "$src_dir" "$work_dir" \
        "$repo_root/packages/registry/librsvg/patches" || return 1
    LIBRSVG_RUSTC="$RUSTC"

    export PKG_CONFIG_PATH="$dep_pkg_config_path"
    export PKG_CONFIG="$(command -v wasm32-kandelo-pkg-config)"
    export PKG_CONFIG_ALLOW_CROSS=1
    export PKG_CONFIG_ALL_STATIC=1
    export SYSTEM_DEPS_LINK=static
}
