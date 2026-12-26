#!/usr/bin/env bash
# Stage the swift package's output as swift.zip, rooted for a lazy mount at
# /usr: bin/swift-frontend finds its standard library in ../lib/swift.
set -euo pipefail

script_dir="$(cd "$(dirname "$0")" && pwd -P)"
repo="$(cd "$script_dir/../../.." && pwd -P)"

fail() {
    echo "build-swift-browser-bundle: $*" >&2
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
require_real_directory WASM_POSIX_DEP_SWIFT_DIR "${WASM_POSIX_DEP_SWIFT_DIR:-}"
swift_dir="$WASM_POSIX_DEP_SWIFT_DIR"
for member in swift-frontend.wasm share/swift/swiftc-target.args \
    share/licenses/swift/LICENSE.txt share/licenses/swift/LLVM-LICENSE.TXT \
    share/licenses/cmark/COPYING; do
    [ -f "$swift_dir/$member" ] && [ ! -L "$swift_dir/$member" ] || fail "missing regular swift output: $member"
done
for tree in lib/swift lib/swift_static; do
    require_real_directory "swift $tree" "$swift_dir/$tree"
done

stage="$(mktemp -d "$WASM_POSIX_DEP_WORK_DIR/swift-stage.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/bin" "$stage/lib" "$stage/share"
cp "$swift_dir/swift-frontend.wasm" "$stage/bin/swift-frontend"
cp -R "$swift_dir/lib/swift" "$swift_dir/lib/swift_static" "$stage/lib/"
cp -R "$swift_dir/share/swift" "$swift_dir/share/licenses" "$stage/share/"

source "$repo/scripts/wasm-artifact-guards.sh"
frontend="$stage/bin/swift-frontend"
wasm_require_no_legacy_asyncify "$frontend"
wasm_require_approved_reserved_env_imports "$frontend"
wasm_require_fork_instrumentation_if_needed "$frontend"
wasm_drop_build_only_sections "$frontend"
abi="$(wasm_extract_abi_version "$frontend")"
current_abi="$(wasm_current_abi_version "$repo")"
[ "$abi" = "$current_abi" ] || fail "bin/swift-frontend has ABI '$abi', expected $current_abi"
chmod 0755 "$frontend"

archive="$WASM_POSIX_DEP_WORK_DIR/swift.zip"
bash "$repo/images/vfs/scripts/create-deterministic-zip.sh" "$stage" "$archive"

export WASM_POSIX_INSTALL_LOCAL_MIRROR=0 WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
source "$repo/scripts/install-local-binary.sh"
install_local_binary swift-browser-bundle "$archive" swift.zip
