#!/usr/bin/env bash
# Build the in-guest D toolchain (LDC's ldc2 with DRuntime and Phobos built
# inside Kandelo, and DUB) and install it into the package output, laid out
# as the /usr tree it runs from. d-browser-bundle stages that output as the
# lazy d.zip.
set -euo pipefail

script_dir="$(cd "$(dirname "$0")" && pwd -P)"
repo="$(cd "$script_dir/../../.." && pwd -P)"
source "$repo/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$script_dir"
kandelo_package_prepare_build_roots "$script_dir" wasm32

# LDC is written in D. Its official release for the build machine compiles
# the build-machine LDC and DUB's man-page generator; nothing from it is
# shipped. Each supported build machine has its own declared source package.
case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) bootstrap_package=ldc-bootstrap-osx-arm64 ;;
    Linux-x86_64) bootstrap_package=ldc-bootstrap-linux-x86_64 ;;
    Linux-aarch64) bootstrap_package=ldc-bootstrap-linux-aarch64 ;;
    *)
        printf 'ERROR: ldc has no LDC bootstrap compiler for %s %s.\n' "$(uname -s)" "$(uname -m)" >&2
        exit 2
        ;;
esac

source "$repo/sdk/activate.sh"
work="$KANDELO_PACKAGE_WORK_DIR"
export WASM_POSIX_DEP_WORK_DIR="$work" WASM_POSIX_GLUE_DIR="$repo/libc/glue"
export WASM_POSIX_SYSROOT
WASM_POSIX_SYSROOT="$(kandelo_package_prepare_private_sysroot d "${WASM_POSIX_SYSROOT:-$repo/sysroot}" libcxx)"
source "$repo/sdk/d/lib.sh"

kandelo_package_stage_primary_source ldc "$work/ldc-pristine" "$work"
kandelo_package_stage_source_dependency llvm-project-source "$work/llvm-pristine" "$work"
kandelo_package_stage_source_dependency dub-source "$work/dub-pristine" "$work"
kandelo_package_stage_source_dependency "$bootstrap_package" "$work/bootstrap" "$work"
bootstrap="$work/bootstrap/bin/ldmd2"

kandelo_d_prepare_llvm_source "$work/llvm-pristine" "$work/llvm-source"
cp "$work/llvm-pristine/llvm/LICENSE.TXT" "$work/llvm-LICENSE.TXT"
rm -rf "$work/llvm-pristine"
kandelo_d_build_native_llvm "$work/llvm-source" "$work/llvm-native"

# The build-machine LDC compiles LDC itself and DUB for the guest. It
# evaluates compile-time `real` in the build machine's long double, which
# is not binary128 on most build machines, so it builds DRuntime and
# Phobos only as a first pass: enough to link a guest ldc2, which then
# builds the shipped DRuntime and Phobos inside Kandelo.
sdk="$work/sdk"
mkdir "$sdk"
kandelo_d_prepare_ldc_source "$work/ldc-pristine" "$sdk/release-src"
kandelo_d_build_host_ldc "$sdk" "$bootstrap" "$work/llvm-native/bin/llvm-config"
kandelo_d_build_host_runtime "$sdk"

guest="$work/guest"
mkdir -p "$guest/first-ldc2"
kandelo_d_build_guest_llvm "$work/llvm-source" "$work/llvm-native/bin/llvm-tblgen" "$guest/llvm-build"
kandelo_d_configure_guest_ldc "$sdk" "$guest/llvm-build" "$guest"
kandelo_d_link_guest_ldc "$guest/ldc-build"
kandelo_d_prepare_guest_ldc "$guest/ldc-build" "$guest/first-ldc2/ldc2" "$guest" no-optimize

# Runs the compile-time binary128 check in the guest ldc2, then replaces
# the first-pass archives in $sdk/runtime-build/lib with the guest-built
# ones. Everything linked after this point links those.
kandelo_d_build_runtime_in_guest "$sdk" "$guest/first-ldc2/ldc2" "$guest/runtime"

usr="$guest/usr"
mkdir -p "$usr/bin"
kandelo_d_link_guest_ldc "$guest/ldc-build"
kandelo_d_prepare_guest_ldc "$guest/ldc-build" "$usr/bin/ldc2" "$guest" optimize
kandelo_d_stage_guest_tree "$sdk" "$usr" "$guest"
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
# LLVM's license goes under ldc/, the package that links LLVM, not under a
# shared llvm/ directory: the SDK image's clang owns that path, and another
# optional compiler built on LLVM (Swift) would collide with it in a shell
# that adds both.
mkdir -p "$licenses"/{ldc,phobos,dub}
install -m 0644 "$work/ldc-pristine/LICENSE" "$licenses/ldc/LICENSE"
install -m 0644 "$work/ldc-pristine/runtime/phobos/LICENSE_1_0.txt" "$licenses/phobos/LICENSE_1_0.txt"
install -m 0644 "$work/llvm-LICENSE.TXT" "$licenses/ldc/LLVM-LICENSE.TXT"
install -m 0644 "$work/dub-pristine/LICENSE" "$licenses/dub/LICENSE"

# The three guest programs are the package's declared outputs; everything
# else in the tree is installed beside them at its /usr path.
out="${WASM_POSIX_DEP_OUT_DIR:?build-ldc.sh runs through the package resolver}"
rm -rf "$out/bin" "$out/include" "$out/lib" "$out/share"
mkdir -p "$out/bin"
cp "$usr/bin/ldc2.conf" "$out/bin/ldc2.conf"
cp -R "$usr/include" "$usr/lib" "$usr/share" "$out/"
[ "$(cd "$usr" && find . -mindepth 1 -maxdepth 2 | LC_ALL=C sort | tr '\n' ' ')" = \
    "./bin ./bin/dub ./bin/ldc2 ./bin/ldc2.conf ./include ./include/d ./lib ./lib/d ./libexec ./libexec/kandelo-d-link ./share ./share/licenses ./share/man " ] ||
    { echo "build-ldc.sh: unexpected entries in the staged /usr tree" >&2; exit 1; }

# sdk/d/lib.sh already fork-instrumented and ABI-stamped these programs;
# `auto` checks that each carries the complete contract it needs.
export WASM_POSIX_INSTALL_LOCAL_MIRROR=0 WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
source "$repo/scripts/install-local-binary.sh"
install_local_binary ldc "$usr/bin/ldc2" ldc2.wasm
install_local_binary ldc "$usr/bin/dub" dub.wasm
install_local_binary ldc "$usr/libexec/kandelo-d-link" kandelo-d-link.wasm
