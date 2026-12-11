# shellcheck shell=bash
# Run this worktree's SDK driver (crates/kandelo-cc) as the tool named by
# WASM_POSIX_INVOKED_AS. Sourced by every sdk/bin wrapper, so "$@" is the
# caller's arguments.
#
# The driver is a native program built from this checkout on first use and
# rebuilt whenever its crate closure or recipe changes
# (scripts/build-kandelo-cc.sh). Build
# diagnostics are printed only on failure: compiler probes inspect both streams.
__kandelo_sdk="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
__kandelo_repo="$(dirname "$__kandelo_sdk")"
__kandelo_cc="$__kandelo_sdk/.build/bin/kandelo-cc"
if [ ! -f "$__kandelo_repo/crates/kandelo-cc/Cargo.toml" ]; then
    echo "${WASM_POSIX_INVOKED_AS:-kandelo-cc}: the SDK driver is built from a Kandelo checkout, and $__kandelo_repo is not one" >&2
    exit 1
fi
# The driver's identity is xtask's closure key (scripts/build-kandelo-cc.sh);
# this per-run check compares the cheap witness over the paths that key
# reads (sdk/src/kandelo-cc-witness.sh) and asks for the key again only
# when the witness moved.
# shellcheck source=kandelo-cc-witness.sh
. "$__kandelo_sdk/src/kandelo-cc-witness.sh"
if [ ! -x "$__kandelo_cc" ] || [ ! -s "$__kandelo_cc.witness" ] ||
    [ "$(kandelo_cc_witness "$__kandelo_repo" "$__kandelo_cc.paths" 2>/dev/null)" != "$(cat "$__kandelo_cc.witness" 2>/dev/null)" ]; then
    if ! __kandelo_build_output="$(bash "$__kandelo_repo/scripts/build-kandelo-cc.sh" --if-stale 2>&1)"; then
        printf '%s\n' "$__kandelo_build_output" >&2
        exit 1
    fi
fi
exec "$__kandelo_cc" "$@"
