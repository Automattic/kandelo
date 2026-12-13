#!/bin/bash
# Sourced by the conformance runners (run-libc-tests.sh, run-posix-tests.sh,
# run-sortix-tests.sh) to stamp each test program they compile with this
# checkout's kandelo.abi.contract digest.
#
# WHY: the package build engine, scripts/build-programs.sh, and Vitest's
# global setup already stamp what they build. The runners compile their test
# programs a fourth way, and the host reports an unstamped guest as a "legacy
# binary [that] predates the ABI-contract-digest rollout" — false for a program
# compiled seconds earlier — and skips the ABI digest check for it.
#
# Call abi_contract_stamp_prepare once from the runner's main shell. It reuses
# the resolver's prepared xtask or builds the release tool for local runs.
# Every parallel worker then uses that same tool for stamping.

abi_contract_stamp_prepare() {
    local tool="${WASM_POSIX_XTASK_BIN:-}" host
    if [ -z "$tool" ]; then
        host="$(rustc -vV | sed -n 's/^host: //p')"
        if [ -z "$host" ]; then
            echo "Error: could not determine the Rust host target." >&2
            return 1
        fi
        (cd "$REPO_ROOT" && cargo build --release -p xtask --target "$host" --quiet) || return 1
        tool="$REPO_ROOT/target/$host/release/xtask"
    fi
    if [ ! -f "$tool" ] || [ ! -x "$tool" ]; then
        echo "Error: prepared xtask not found or not executable at $tool" >&2
        return 1
    fi
    export KANDELO_ABI_STAMP_XTASK="$tool"
}

abi_contract_stamp() {
    if [ -z "${KANDELO_ABI_STAMP_XTASK:-}" ]; then
        echo "Error: abi_contract_stamp_prepare was not called" >&2
        return 1
    fi
    "$KANDELO_ABI_STAMP_XTASK" stamp-abi-contract "$@" >/dev/null
}
export -f abi_contract_stamp
