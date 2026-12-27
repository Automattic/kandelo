#!/usr/bin/env bash
# Print the path of an xtask built from this checkout, building it if needed.
# WASM_POSIX_XTASK_BIN names one the caller already prepared.
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/.." && pwd -P)"

if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
    case "$WASM_POSIX_XTASK_BIN" in
        /*) xtask="$WASM_POSIX_XTASK_BIN" ;;
        *) xtask="$repo_root/$WASM_POSIX_XTASK_BIN" ;;
    esac
elif [ -z "${KANDELO_DEV_SHELL_TOOL_PATH:-}" ] &&
    { [ -n "${KANDELO_NIX_BIN:-}" ] || command -v nix >/dev/null; }; then
    # Without Nix, as in some CI jobs, build with the Rust toolchain on PATH.
    # The dev shell prints a banner first.
    xtask="$(bash "$repo_root/scripts/dev-shell.sh" bash "$0" | tail -n 1)"
else
    host="$(rustc -vV | sed -n 's/^host: //p')"
    target="$repo_root/target/program-index-checker"
    # WHY a private target directory and no compiler variables: C build scripts
    # (ring) record CC and friends, and callers set different ones, so a shared
    # directory would rebuild everything, about 100 s, at each change of
    # caller. Here every build after the first is Cargo's no-op.
    (
        cd "$repo_root"
        env -u CC -u CXX -u AR -u CFLAGS -u CXXFLAGS -u CPPFLAGS -u LDFLAGS \
            cargo build --release -p xtask --target "$host" --target-dir "$target" --quiet
    ) >&2
    xtask="$target/$host/release/xtask"
fi

if [ ! -f "$xtask" ] || [ -L "$xtask" ]; then
    echo "prepare-xtask: not a regular file: $xtask" >&2
    exit 1
fi
printf '%s\n' "$xtask"
