#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
cd "$REPO_ROOT"
print_fingerprint=0
if [ "${1:-}" = --print-fingerprint ] && [ "$#" -eq 1 ]; then
  print_fingerprint=1
elif [ "$#" -ne 0 ]; then
  echo "Usage: build-php-test-vfs-image.sh [--print-fingerprint]" >&2
  exit 2
fi

if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
  xtask=("$WASM_POSIX_XTASK_BIN")
else
  host_target="$(rustc -vV | awk '/^host: / {print $2}')"
  [ -n "$host_target" ] || { echo "ERROR: rustc did not report its host target" >&2; exit 1; }
  # The release build is the one scripts/package-runtime-file.ts builds for
  # the runtime resolver, so both steps share one binary.
  xtask=(cargo run --release --locked --quiet -p xtask --target "$host_target" --)
fi
# The TypeScript binary resolver names the PHP artifacts and base rootfs.
resolve_runtime() {
  node --import tsx "$REPO_ROOT/scripts/php-test-runtime-json.ts" > "$1"
}

if [ "$print_fingerprint" = 1 ]; then
  runtime="$(mktemp "${TMPDIR:-/tmp}/php-test-runtime.XXXXXX")"
  trap 'rm -f -- "$runtime"' EXIT
  resolve_runtime "$runtime"
  "${xtask[@]}" php-test stage --runtime "$runtime" --print-fingerprint
  exit 0
fi

output="${PHP_TEST_VFS_OUT:-$REPO_ROOT/apps/browser-demos/public/php-test.kandelo-disk}"
mkdir -p -- "$(dirname "$output")"
stage="$(mktemp -d "$(dirname "$output")/.php-test-vfs.XXXXXX")"
stage="$(realpath -- "$stage")"
trap 'rm -rf -- "$stage"' EXIT
resolve_runtime "$stage/runtime.json"
"${xtask[@]}" php-test stage "$stage" --runtime "$stage/runtime.json"

manifest="images/vfs/manifests/products/php-test.kandelo-manifest"
inputs=()
if [ -f "$stage/fpm-path" ]; then
  inputs+=(--manifest-fragment "$manifest#fpm" --artifact "php-fpm=$(cat "$stage/fpm-path")")
fi
if [ -f "$stage/icu-path" ]; then
  inputs+=(--manifest-fragment "$manifest#icu" --artifact "icu-data=$(cat "$stage/icu-path")")
fi
disk="$stage/php-test.kandelo-disk"
env -u SOURCE_DATE_EPOCH "$(cat "$stage/xtask-path")" vfs-image build "$manifest#base" images/rootfs \
  --base "$(cat "$stage/base-path")" --product-overlay --max-size "$(cat "$stage/maximum-bytes")" --compress \
  --artifact "php=$(cat "$stage/php-path")" --artifact "extensions=$stage/extensions" --artifact "phpt=$stage/phpt" \
  ${inputs[@]+"${inputs[@]}"} -o "$disk"
# Audit the finished image with the xtask that built it.
"$(cat "$stage/xtask-path")" vfs-image check-layout "$disk"
mv -f -- "$disk" "$output"
mv -f -- "$stage/metadata.json" "$output.meta.json"
