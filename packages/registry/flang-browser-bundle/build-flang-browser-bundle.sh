#!/usr/bin/env bash
# Stage the flang package's output as flang.zip, rooted for a lazy mount at
# /usr: bin/flang, its target runtime and intrinsic modules under
# lib/kandelo/fortran, flang(1) and the license.
set -euo pipefail

script_dir="$(cd "$(dirname "$0")" && pwd -P)"
repo="$(cd "$script_dir/../../.." && pwd -P)"

fail() {
    echo "build-flang-browser-bundle: $*" >&2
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
require_real_directory WASM_POSIX_DEP_FLANG_DIR "${WASM_POSIX_DEP_FLANG_DIR:-}"
flang_dir="$WASM_POSIX_DEP_FLANG_DIR"
for member in flang.wasm lib/kandelo/fortran/libflang_rt.runtime.a \
    lib/kandelo/fortran/libflang-complex-builtins.a lib/kandelo/fortran/mod/iso_c_binding.mod \
    share/licenses/flang/LICENSE.TXT share/man/man1/flang.1; do
    [ -f "$flang_dir/$member" ] && [ ! -L "$flang_dir/$member" ] || fail "missing regular flang output: $member"
done

stage="$(mktemp -d "$WASM_POSIX_DEP_WORK_DIR/flang-stage.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/bin" "$stage/lib/kandelo" "$stage/share/licenses/flang" "$stage/share/man/man1"
cp "$flang_dir/flang.wasm" "$stage/bin/flang"
cp -R "$flang_dir/lib/kandelo/fortran" "$stage/lib/kandelo/fortran"
cp "$flang_dir/share/licenses/flang/LICENSE.TXT" "$stage/share/licenses/flang/LICENSE.TXT"
cp "$flang_dir/share/man/man1/flang.1" "$stage/share/man/man1/flang.1"

source "$repo/scripts/wasm-artifact-guards.sh"
wasm_require_fork_instrumentation_if_needed "$stage/bin/flang"
wasm_drop_build_only_sections "$stage/bin/flang"
chmod 0755 "$stage/bin/flang"

archive="$WASM_POSIX_DEP_WORK_DIR/flang.zip"
bash "$repo/images/vfs/scripts/create-deterministic-zip.sh" "$stage" "$archive"

export WASM_POSIX_INSTALL_LOCAL_MIRROR=0 WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
source "$repo/scripts/install-local-binary.sh"
install_local_binary flang-browser-bundle "$archive" flang.zip
