#!/usr/bin/env bash
#
# Build kandelo-sdk.kandelo-disk. packages/registry/kandelo-sdk/build-kandelo-sdk.sh
# is the supported caller; it sets every input this builder requires:
#   WASM_POSIX_SYSROOT      a sysroot staged by stage-sdk-sysroot.sh (the
#                           checkout's shared sysroot/ is refused)
#   KANDELO_SDK_LIBCXX_DIR  the libcxx package output
#   KANDELO_SDK_DRIVER      kandelo-cc.wasm
#   KANDELO_SDK_RUSTC_WRAPPER  kandelo-rustc-wrapper.wasm
#   KANDELO_SDK_WASM_OPT    wasm-opt.wasm
# and KANDELO_SDK_VFS_OUT, the output path.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$REPO_ROOT"

fail() {
  echo "build-kandelo-sdk-vfs: $*" >&2
  exit 1
}

require_input() {
  [ -e "$1" ] || fail "required SDK $2 missing: $1"
}

: "${WASM_POSIX_SYSROOT:?WASM_POSIX_SYSROOT is required (use stage-sdk-sysroot.sh)}"
: "${KANDELO_SDK_LIBCXX_DIR:?KANDELO_SDK_LIBCXX_DIR is required}"
: "${KANDELO_SDK_DRIVER:?KANDELO_SDK_DRIVER is required}"
: "${KANDELO_SDK_RUSTC_WRAPPER:?KANDELO_SDK_RUSTC_WRAPPER is required}"
: "${KANDELO_SDK_WASM_OPT:?KANDELO_SDK_WASM_OPT is required}"
sysroot="$WASM_POSIX_SYSROOT"
libcxx="$KANDELO_SDK_LIBCXX_DIR"
glue="${WASM_POSIX_GLUE_DIR:-$REPO_ROOT/libc/glue}"
require_input "$sysroot/lib/libc.a" "sysroot libc"
if [ -e "$sysroot/.kandelo-musl.outputs.json" ]; then
  fail "SDK sysroot $sysroot still holds the musl output receipt; stage it with images/vfs/scripts/stage-sdk-sysroot.sh"
fi
for stamp in "$sysroot"/.kandelo-*; do
  if [ -e "$stamp" ] || [ -L "$stamp" ]; then
    fail "SDK sysroot $sysroot holds a build-machine stamp: $stamp"
  fi
done
for path in lib/libc++.a lib/libc++abi.a lib/libunwind-module.a include/c++/v1; do
  [ ! -e "$sysroot/$path" ] || fail "staged SDK sysroot already contains undeclared libc++ content: $sysroot/$path"
  require_input "$libcxx/$path" "libc++ runtime"
done
require_input "$KANDELO_SDK_DRIVER" "driver"
require_input "$KANDELO_SDK_RUSTC_WRAPPER" "rustc wrapper"
require_input "$KANDELO_SDK_WASM_OPT" "wasm-opt"
require_input "$REPO_ROOT/sdk/config.site" "config.site"
require_input "$glue/kandelo-link-imports.txt" "link allowance"
for name in channel_syscall.c compiler_rt.c cxxrt.c cxxrt_entry.cpp dlopen.c dynsym.c \
  loader-internal.h kandelo-loader-wire.h; do
  require_input "$glue/$name" "$name glue source"
done
musl_license="$REPO_ROOT/libc/musl/COPYRIGHT"
if [ ! -f "$musl_license" ]; then
  musl_license="$REPO_ROOT/sdk/kandelo/licenses/MUSL-COPYRIGHT"
fi

guest_clang="$(sed -nE 's/^version = "([0-9.]+)"$/\1/p' packages/registry/clang/package.toml)"
[ -n "$guest_clang" ] || fail "missing Clang version in packages/registry/clang/package.toml"
resource="${CLANG_RESOURCE_DIR:-}"
if [ -z "$resource" ]; then
  resource="$(clang --print-resource-dir)"
  [ -n "$resource" ] || fail "clang --print-resource-dir returned an empty path"
  host_clang="$(clang --version | sed -nE '1s/.*clang version ([0-9.]+).*/\1/p')"
  [ "$host_clang" = "$guest_clang" ] ||
    fail "the build machine's clang is ${host_clang:-unknown}, the guest clang $guest_clang; set CLANG_RESOURCE_DIR to supply matching headers"
fi
require_input "$resource" "Clang resource headers"
[ -d "$resource" ] || fail "Clang resource headers must be a directory: $resource"
require_input "$musl_license" "musl copyright"

output="${KANDELO_SDK_VFS_OUT:-$REPO_ROOT/apps/browser-demos/public/kandelo-sdk.kandelo-disk}"
maximum_mb="${KANDELO_SDK_VFS_MB:-256}"
[[ "$maximum_mb" =~ ^[0-9]{1,9}$ ]] || fail "invalid KANDELO_SDK_VFS_MB: $maximum_mb"
mkdir -p -- "$(dirname "$output")"
stage="$(mktemp -d "$(dirname "$output")/.kandelo-sdk-vfs.XXXXXX")"
trap 'chmod -R u+w -- "$stage"; rm -rf -- "$stage"' EXIT
mkdir -p "$stage/resources"
cp -LR -- "$resource" "$stage/resources/${guest_clang%%.*}"

if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
  xtask=("$WASM_POSIX_XTASK_BIN")
else
  host_target="$(rustc -vV | awk '/^host: / {print $2}')"
  [ -n "$host_target" ] || fail "rustc did not report its host target"
  xtask=(cargo run --locked --quiet -p xtask --target "$host_target" --)
fi
# The standalone SDK has always used Kandelo's fixed reference timestamps.
env -u SOURCE_DATE_EPOCH "${xtask[@]}" vfs-image build \
  'images/vfs/manifests/products/kandelo-sdk.kandelo-manifest#*' images/rootfs \
  --standalone-product --max-size "$((10#$maximum_mb * 1024 * 1024))" --compress \
  --artifact "sysroot=$(realpath -- "$sysroot")" --artifact "libcxx=$(realpath -- "$libcxx")" \
  --artifact "glue=$(realpath -- "$glue")" --artifact "driver=$(realpath -- "$KANDELO_SDK_DRIVER")" \
  --artifact "rustc-wrapper=$(realpath -- "$KANDELO_SDK_RUSTC_WRAPPER")" \
  --artifact "wasm-opt=$(realpath -- "$KANDELO_SDK_WASM_OPT")" --artifact "config-site=$REPO_ROOT/sdk/config.site" \
  --artifact "resource-headers=$(realpath -- "$stage/resources")" --artifact "musl-copyright=$musl_license" \
  -o "$stage/kandelo-sdk.kandelo-disk"
"${xtask[@]}" vfs-image check-layout "$stage/kandelo-sdk.kandelo-disk"
mv -f -- "$stage/kandelo-sdk.kandelo-disk" "$output"
