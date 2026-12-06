#!/usr/bin/env bash
set -euo pipefail

script_dir="$(cd "$(dirname "$0")" && pwd -P)"
repo="$(cd "$script_dir/../../.." && pwd -P)"
source "$repo/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$script_dir"
kandelo_package_prepare_build_roots "$script_dir" wasm32

# LDC evaluates D's `real` at compile time in the build machine's long
# double, and the guest's real is binary128. Only ARM64 Linux among the
# supported build machines has a binary128 long double, and the bootstrap
# compiler (ldc-bootstrap-linux-aarch64) is its official LDC release. On
# any other machine this build would produce DRuntime and Phobos with
# rounded constants, so stop before staging anything.
if [[ "$(uname -s)" != Linux || "$(uname -m)" != aarch64 ]]; then
    printf 'ERROR: d-browser-bundle builds only on ARM64 Linux, not %s %s.\n' "$(uname -s)" "$(uname -m)" >&2
    printf 'See packages/registry/d-browser-bundle/README.md.\n' >&2
    exit 2
fi

source "$repo/sdk/activate.sh"
work="$KANDELO_PACKAGE_WORK_DIR"
export WASM_POSIX_DEP_WORK_DIR="$work" WASM_POSIX_GLUE_DIR="$repo/libc/glue"
export WASM_POSIX_SYSROOT
WASM_POSIX_SYSROOT="$(kandelo_package_prepare_private_sysroot d "${WASM_POSIX_SYSROOT:-$repo/sysroot}" libcxx)"
source "$repo/sdk/d/lib.sh"

kandelo_package_stage_primary_source d-browser-bundle "$work/ldc-pristine" "$work"
kandelo_package_stage_source_dependency llvm-project-source "$work/llvm-pristine" "$work"
kandelo_package_stage_source_dependency dub-source "$work/dub-pristine" "$work"
kandelo_package_stage_source_dependency ldc-bootstrap-linux-aarch64 "$work/bootstrap" "$work"
bootstrap="$work/bootstrap/bin/ldmd2"

kandelo_d_prepare_llvm_source "$work/llvm-pristine" "$work/llvm-source"
cp "$work/llvm-pristine/llvm/LICENSE.TXT" "$work/llvm-LICENSE.TXT"
rm -rf "$work/llvm-pristine"
kandelo_d_build_native_llvm "$work/llvm-source" "$work/llvm-native"

sdk="$work/sdk"
mkdir "$sdk"
kandelo_d_prepare_ldc_source "$work/ldc-pristine" "$sdk/release-src"
kandelo_d_build_host_sdk "$sdk" "$bootstrap" "$work/llvm-native/bin/llvm-config"

guest="$work/guest"
mkdir "$guest"
kandelo_d_build_guest_tree "$sdk" "$work/llvm-source" "$work/llvm-native/bin/llvm-tblgen" "$guest"
usr="$guest/usr"
kandelo_d_build_dub "$sdk" "$work/dub-pristine" "$usr/bin/dub" \
    "$WASM_POSIX_DEP_LIBCURL_DIR" "$WASM_POSIX_DEP_OPENSSL_DIR" "$WASM_POSIX_DEP_ZLIB_DIR"

# LDC ships no manual pages. DUB generates its pages from its own command
# definitions with scripts/man/gen_man.d, which links DUB's library, so it
# is built for the build machine with the bootstrap compiler.
source "$repo/scripts/install-package-man-pages.sh"
dub_date="$(kandelo_man_pages_release_date "$KANDELO_D_DUB_VERSION" 1.43.0=2026-11-05)"
kandelo_d_build_dub_man_pages "$bootstrap" "$work/dub-pristine" "$work/dub-man" "$dub_date"
mkdir -p "$usr/share/man/man1"
install -m 0644 "$work/dub-man/"*.1 "$usr/share/man/man1/"

licenses="$usr/share/licenses"
mkdir -p "$licenses"/{ldc,phobos,llvm,dub}
install -m 0644 "$work/ldc-pristine/LICENSE" "$licenses/ldc/LICENSE"
install -m 0644 "$work/ldc-pristine/runtime/phobos/LICENSE_1_0.txt" "$licenses/phobos/LICENSE_1_0.txt"
install -m 0644 "$work/llvm-LICENSE.TXT" "$licenses/llvm/LICENSE.TXT"
install -m 0644 "$work/dub-pristine/LICENSE" "$licenses/dub/LICENSE"

bundle="$work/d.zip"
bash "$repo/images/vfs/scripts/create-deterministic-zip.sh" "$usr" "$bundle"

# The bundle's programs are already fork-instrumented and ABI-stamped by
# sdk/d/lib.sh; the archive itself is not a Wasm module.
export WASM_POSIX_INSTALL_LOCAL_MIRROR=0 WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
source "$repo/scripts/install-local-binary.sh"
install_local_binary d-browser-bundle "$bundle" d.zip
