# shellcheck shell=bash
# Per-compile change check for the build machine's SDK driver
# (crates/kandelo-cc).
#
# The driver's identity is xtask's closure key, `workspace-closure-sha
# --crates kandelo-cc --recipe scripts/build-kandelo-cc.sh`: Cargo's own
# dependency closure of the crate (with the workspace manifest, lock file
# and toolchain pin) and the recipe (Rust GPU slice 8, ruling F16).
# scripts/build-kandelo-cc.sh records that key beside the driver, with the
# list of paths the key reads (`--list`).
#
# Computing the key runs cargo (about a second), too slow for every SDK
# tool run. sdk/src/kandelo-cc.sh instead compares this witness, a cksum of
# every file under the recorded paths, with the one recorded at build time.
# The witness defines nothing: when it differs, build-kandelo-cc.sh
# recomputes the key and rebuilds only if the key moved. It reads content,
# not mtimes, so a checkout, rebase or restored cache cannot make an old
# driver look current, and `find` sees a file added under a crate.
#
# kandelo_cc_witness REPO_ROOT PATHS_FILE
kandelo_cc_witness() {
    local repo_root="$1" paths_file="$2"
    # Configure and Cargo build scripts may change the caller's locale.
    # The file order must be the same in every recipe.
    local LC_ALL=C
    [ -s "$paths_file" ] || return 1
    (
        cd "$repo_root" || exit 1
        # One path per line, repository-relative, from xtask.
        # shellcheck disable=SC2046
        # A path that is gone changes the witness; its error must not reach
        # the caller's stderr, which compiler probes read.
        find $(cat "$paths_file") -type f -print 2>/dev/null | sort | xargs cksum
    ) | cksum
}
