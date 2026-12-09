#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$repo_root"

if [ -z "${KANDELO_DEV_SHELL_TOOL_PATH:-}" ]; then
    exec bash scripts/dev-shell.sh bash "$repo_root/scripts/test-wasmtime-smoke.sh" "$@"
fi

if [ "$#" -ne 1 ]; then
    echo "Usage: $0 <freshly built wasm32 kernel.wasm>" >&2
    exit 2
fi

work="$(mktemp -d "${TMPDIR:-/tmp}/kandelo-wasmtime-smoke.XXXXXX")"
trap 'rm -- "$work/guest.wasm" "$work/rootfs.kandelo-disk" "$work/stdout" "$work/stderr" 2>/dev/null || true; rmdir -- "$work"' EXIT
host_target="$(rustc -vV | sed -n 's/^host: //p')"
wasm32posix-cc -O2 crates/host-native/smoke.c -o "$work/guest.wasm"
cargo build --locked -p host-native --target "$host_target"
runner="${CARGO_TARGET_DIR:-target}/$host_target/debug/host-native"
"$runner" image "$work/rootfs.kandelo-disk"
"$runner" run "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm"
status=0
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" \
    --env 'KANDELO_BUILD_TEST=guest environment' -- build-guest 'arg with spaces' \
    > "$work/stdout" 2> "$work/stderr" || status=$?
if [ "$status" -ne 7 ] || [ "$(cat "$work/stdout")" != 'arg with spaces' ] || \
    [ "$(cat "$work/stderr")" != 'guest environment' ]; then
    echo "Wasmtime build guest returned unexpected output or exit status $status" >&2
    cat "$work/stdout" "$work/stderr" >&2
    exit 1
fi
echo "Wasmtime build guest preserved arguments, environment, output streams and exit status"
status=0
"$runner" exec "$1" "$work/rootfs.kandelo-disk" "$work/guest.wasm" -- terminate-guest || status=$?
if [ "$status" -ne 143 ]; then
    echo "Wasmtime build guest did not report SIGTERM (status $status)" >&2
    exit 1
fi
echo "Wasmtime build guest reported the kernel's signal exit status"
