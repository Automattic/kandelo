#!/usr/bin/env bash
# Stage the zig package's output as zig.zip, rooted for a lazy mount at /usr:
# bin/zig finds its standard library in ../lib/zig, as in upstream's install.
set -euo pipefail

script_dir="$(cd "$(dirname "$0")" && pwd -P)"
repo="$(cd "$script_dir/../../.." && pwd -P)"

fail() {
    echo "build-zig-browser-bundle: $*" >&2
    exit 2
}

require_real_directory() {
    local label="$1" path="$2"
    case "$path" in
        /*) ;;
        *) fail "$label must be an absolute resolver-owned directory: $path" ;;
    esac
    [ -d "$path" ] && [ ! -L "$path" ] || fail "$label must be a real directory: $path"
}

[ "${WASM_POSIX_DEP_TARGET_ARCH:-}" = wasm32 ] || fail "bundle supports only wasm32"
require_real_directory WASM_POSIX_DEP_OUT_DIR "${WASM_POSIX_DEP_OUT_DIR:-}"
require_real_directory WASM_POSIX_DEP_WORK_DIR "${WASM_POSIX_DEP_WORK_DIR:-}"
require_real_directory WASM_POSIX_DEP_ZIG_DIR "${WASM_POSIX_DEP_ZIG_DIR:-}"
zig_dir="$WASM_POSIX_DEP_ZIG_DIR"
for member in zig.wasm share/licenses/zig/LICENSE; do
    [ -f "$zig_dir/$member" ] && [ ! -L "$zig_dir/$member" ] || fail "missing regular zig output: $member"
done
require_real_directory "zig standard library" "$zig_dir/lib/zig"

stage="$(mktemp -d "$WASM_POSIX_DEP_WORK_DIR/zig-stage.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/bin" "$stage/lib" "$stage/share/licenses/zig"
cp "$zig_dir/zig.wasm" "$stage/bin/zig"
cp -R "$zig_dir/lib/zig" "$stage/lib/zig"
cp "$zig_dir/share/licenses/zig/LICENSE" "$stage/share/licenses/zig/LICENSE"

source "$repo/scripts/wasm-artifact-guards.sh"
zig="$stage/bin/zig"
wasm_require_no_legacy_asyncify "$zig"
wasm_require_approved_reserved_env_imports "$zig"
wasm_require_fork_instrumentation_if_needed "$zig"
wasm_drop_build_only_sections "$zig"
abi="$(wasm_extract_abi_version "$zig")"
current_abi="$(wasm_current_abi_version "$repo")"
[ "$abi" = "$current_abi" ] || fail "bin/zig has ABI '$abi', expected $current_abi"
chmod 0755 "$zig"

archive="$WASM_POSIX_DEP_WORK_DIR/zig.zip"
bash "$repo/images/vfs/scripts/create-deterministic-zip.sh" "$stage" "$archive"

export WASM_POSIX_INSTALL_LOCAL_MIRROR=0 WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
source "$repo/scripts/install-local-binary.sh"
install_local_binary zig-browser-bundle "$archive" zig.zip
