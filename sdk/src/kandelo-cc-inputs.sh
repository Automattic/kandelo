# shellcheck shell=bash
# Content identity of the build machine's SDK driver (crates/kandelo-cc).
#
# Sourced by sdk/src/kandelo-cc.sh, which checks it on every SDK tool run,
# and by scripts/build-kandelo-cc.sh, which records it beside the driver it
# installs. One cksum process over the driver's sources: cheap enough to run
# per compile, and independent of mtimes, so a checkout, rebase or restored
# cache can never make an old driver look current. The driver crate keeps a
# flat src/ directory so this list stays a glob.
#
# Bash expands those globs in LC_COLLATE order. A package build that sets
# LC_ALL=C then disagrees with a stamp written by the dev shell, the wrapper
# rebuilds the driver on every compiler invocation, and the parallel installs
# delete the release binary out from under each other. Sort in the C locale
# before cksum so the stamp does not depend on the caller's collation.
kandelo_cc_inputs_stamp() {
    local repo_root="$1"
    local file
    local sorted
    local -a files
    local -a ordered
    files=(
        "$repo_root/Cargo.toml"
        "$repo_root/Cargo.lock"
        "$repo_root/rust-toolchain.toml"
        "$repo_root/crates/kandelo-cc/Cargo.toml"
        "$repo_root/crates/kandelo-cc/src/"*.rs
        "$repo_root/crates/program-abi/Cargo.toml"
        "$repo_root/crates/program-abi/src/"*.rs
        "$repo_root/crates/wasm-artifact/Cargo.toml"
        "$repo_root/crates/wasm-artifact/src/"*.rs
        "$repo_root/sdk/src/kandelo-cc-inputs.sh"
        "$repo_root/scripts/build-kandelo-cc.sh"
    )
    sorted=$(printf '%s\n' "${files[@]}" | LC_ALL=C sort) || return 1
    ordered=()
    while IFS= read -r file; do
        [ -n "$file" ] || continue
        ordered+=("$file")
    done <<EOF
$sorted
EOF
    cksum "${ordered[@]}"
}
