#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
cd "$REPO_ROOT"
stage_inputs="$SCRIPT_DIR/stage-php-test-build.ts"
if [ "${1:-}" = --print-fingerprint ] && [ "$#" -eq 1 ]; then
  exec node --import tsx "$stage_inputs" --print-fingerprint
fi
if [ "$#" -ne 0 ]; then
  echo "Usage: build-php-test-vfs-image.sh [--print-fingerprint]" >&2
  exit 2
fi
output="${PHP_TEST_VFS_OUT:-$REPO_ROOT/apps/browser-demos/public/php-test.kandelo-disk}"
mkdir -p -- "$(dirname "$output")"
stage="$(mktemp -d "$(dirname "$output")/.php-test-vfs.XXXXXX")"
stage="$(realpath -- "$stage")"
trap 'rm -rf -- "$stage"' EXIT
node --import tsx "$stage_inputs" "$stage"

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
# The test image overlays an already resolved rootfs. Use the same
# resolved reader instead of requiring a separate build-tree copy.
node --import tsx scripts/check-image-layout.ts "$disk"
mv -f -- "$disk" "$output"
mv -f -- "$stage/metadata.json" "$output.meta.json"
