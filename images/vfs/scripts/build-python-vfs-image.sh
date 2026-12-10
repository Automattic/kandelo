#!/usr/bin/env bash
#
# Build a Python stdlib VFS image for the browser demo.
# Produces: apps/browser-demos/public/python.kandelo-disk
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"

cd "$REPO_ROOT"

output="${1:-${KANDELO_PYTHON_VFS_OUT:-apps/browser-demos/public/python.kandelo-disk}}"
case "$output" in
    *.kandelo-disk|*.vfs.zst) ;;
    *) echo "ERROR: Python image output must end in .kandelo-disk or .vfs.zst" >&2; exit 1 ;;
esac
if [ -d "$output" ]; then
    echo "ERROR: Python image output is a directory: $output" >&2
    exit 1
fi

xtask=()
if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
    xtask=("$WASM_POSIX_XTASK_BIN")
else
    host_target="$(rustc -vV | awk '/^host: / {print $2}')"
    [ -n "$host_target" ] || { echo "ERROR: rustc did not report its host target" >&2; exit 1; }
    xtask=(cargo run --locked --quiet -p xtask --target "$host_target" --)
fi
if [ -z "${WASM_POSIX_DEP_CPYTHON_DIR:-}" ]; then
    if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
        echo "ERROR: the Python image recipe requires WASM_POSIX_DEP_CPYTHON_DIR" >&2
        exit 1
    fi
    WASM_POSIX_DEP_CPYTHON_DIR="$("${xtask[@]}" build-deps resolve cpython)"
fi
export WASM_POSIX_DEP_CPYTHON_DIR

mkdir -p -- "$(dirname -- "$output")"
stage="$(mktemp -d "$(dirname -- "$output")/.python-vfs.XXXXXX")"
trap 'rm -rf -- "$stage"' EXIT

# Standalone Python has always used Kandelo's reference epoch even in a sealed
# build that supplies a different SOURCE_DATE_EPOCH for other products.
env -u SOURCE_DATE_EPOCH "${xtask[@]}" vfs-image build \
    images/vfs/manifests/products/python.kandelo-manifest images/rootfs \
    --standalone-product --resolver-artifacts --max-size 268435456 --compress \
    -o "$stage/python.kandelo-disk"
node --import tsx scripts/check-image-layout.ts --build-reader --require-demo-config "$stage/python.kandelo-disk"
mv -f -- "$stage/python.kandelo-disk" "$output"
ls -lh -- "$output"
