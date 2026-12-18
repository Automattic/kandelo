#!/usr/bin/env bash
# Build the image package builds boot when they build inside Kandelo.
#
# 1. The canonical rootfs builder, with every package output installed
#    eagerly (no lazy references to resolve at build time).
# 2. The manifest overlays the guest toolchain, interpreters and build
#    tools as resident entries, reusing tool declarations from the shell.
#
# Resolver-only: the image is composed from exact declared dependency
# outputs, so there is no standalone developer mode.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"

for var in WASM_POSIX_DEP_OUT_DIR WASM_POSIX_DEP_WORK_DIR WASM_POSIX_XTASK_BIN \
    SOURCE_DATE_EPOCH; do
    if [ -z "${!var:-}" ]; then
        echo "ERROR: $var is required; build with ./run.sh build kandelo-build-image" >&2
        exit 2
    fi
done
OUT_DIR="$(cd "$WASM_POSIX_DEP_OUT_DIR" && pwd -P)"
WORK_DIR="$(cd "$WASM_POSIX_DEP_WORK_DIR" && pwd -P)"
cd "$REPO_ROOT"

EAGER_ROOTFS="$WORK_DIR/rootfs-eager.kandelo-disk"
# Same sealed settings packages/registry/rootfs/build-rootfs-package.sh
# uses, so the base is the canonical rootfs except for the install mode.
(
    ROOTFS_OUT="$EAGER_ROOTFS" \
        ROOTFS_PACKAGE_MANIFEST="$WORK_DIR/rootfs-packages.kandelo-manifest" \
        ROOTFS_BINARIES_DIR="$WORK_DIR/rootfs-binaries" \
        ROOTFS_SKIP_PACKAGE_RESOLVE=1 \
        ROOTFS_STAGE_RESOLVER_BINARIES=1 \
        ROOTFS_SEALED_BUILD=1 \
        bash "$REPO_ROOT/scripts/build-rootfs.sh" --default-install eager
)
[ -f "$EAGER_ROOTFS" ] || { echo "ERROR: eager rootfs not produced" >&2; exit 1; }

VFS="$OUT_DIR/kandelo-build-image.kandelo-disk"
"$WASM_POSIX_XTASK_BIN" vfs-image build \
    'images/vfs/manifests/build-image.kandelo-manifest#*' images/rootfs \
    --base "$EAGER_ROOTFS" --eager-overlay --created-by build-kandelo-build-image \
    --resolver-artifacts --compress -o "$VFS"
"$WASM_POSIX_XTASK_BIN" vfs-image check-layout --general-purpose "$VFS"
