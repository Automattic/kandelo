# shellcheck shell=bash
# WHY shell: package recipes are shell scripts and source this. The work is in
# tools/xtask/src/stage_crates.rs.

# Usage: kandelo_stage_crates REPO CRATE DIRECTORY [--default-profile]
# Copy CRATE and the workspace crates that it is built from, by Cargo's own
# metadata, into a workspace of their own in DIRECTORY. The recipe's build.toml
# names them all with one input, "cargo:CRATE".
kandelo_stage_crates() {
    local xtask
    xtask="$(bash "$1/scripts/prepare-xtask.sh")" || return
    "$xtask" stage-crates "$@"
}
