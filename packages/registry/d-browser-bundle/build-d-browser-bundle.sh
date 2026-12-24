#!/usr/bin/env bash
# Stage the ldc package's output as d.zip, rooted for a lazy mount at /usr:
# ldc2.conf and kandelo-d-link name /usr paths, so the archive works only
# at that mount point.
set -euo pipefail

script_dir="$(cd "$(dirname "$0")" && pwd -P)"
repo="$(cd "$script_dir/../../.." && pwd -P)"

fail() {
    echo "build-d-browser-bundle: $*" >&2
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
require_real_directory WASM_POSIX_DEP_LDC_DIR "${WASM_POSIX_DEP_LDC_DIR:-}"
ldc_dir="$WASM_POSIX_DEP_LDC_DIR"
for member in ldc2.wasm dub.wasm kandelo-d-link.wasm bin/ldc2.conf; do
    [ -f "$ldc_dir/$member" ] && [ ! -L "$ldc_dir/$member" ] || fail "missing regular ldc output: $member"
done
for tree in include/d lib/d share/man/man1 share/licenses; do
    require_real_directory "ldc $tree" "$ldc_dir/$tree"
done

stage="$(mktemp -d "$WASM_POSIX_DEP_WORK_DIR/d-stage.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/bin" "$stage/libexec"
cp "$ldc_dir/ldc2.wasm" "$stage/bin/ldc2"
cp "$ldc_dir/dub.wasm" "$stage/bin/dub"
cp "$ldc_dir/bin/ldc2.conf" "$stage/bin/ldc2.conf"
cp "$ldc_dir/kandelo-d-link.wasm" "$stage/libexec/kandelo-d-link"
cp -R "$ldc_dir/include" "$ldc_dir/lib" "$ldc_dir/share" "$stage/"

source "$repo/scripts/wasm-artifact-guards.sh"
current_abi="$(wasm_current_abi_version "$repo")"
for program in bin/ldc2 bin/dub libexec/kandelo-d-link; do
    wasm="$stage/$program"
    wasm_require_no_legacy_asyncify "$wasm"
    wasm_require_approved_reserved_env_imports "$wasm"
    wasm_require_fork_instrumentation_if_needed "$wasm"
    wasm_drop_build_only_sections "$wasm"
    abi="$(wasm_extract_abi_version "$wasm")"
    [ "$abi" = "$current_abi" ] || fail "$program has ABI '$abi', expected $current_abi"
    chmod 0755 "$wasm"
done

archive="$WASM_POSIX_DEP_WORK_DIR/d.zip"
bash "$repo/images/vfs/scripts/create-deterministic-zip.sh" "$stage" "$archive"

export WASM_POSIX_INSTALL_LOCAL_MIRROR=0 WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
source "$repo/scripts/install-local-binary.sh"
install_local_binary d-browser-bundle "$archive" d.zip
