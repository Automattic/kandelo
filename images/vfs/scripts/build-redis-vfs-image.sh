#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
cd "$REPO_ROOT"
if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
  xtask=("$WASM_POSIX_XTASK_BIN")
else
  host_target="$(rustc -vV | awk '/^host: / {print $2}')"
  [ -n "$host_target" ] || { echo "ERROR: rustc did not report its host target" >&2; exit 1; }
  xtask=(cargo run --locked --quiet -p xtask --target "$host_target" --)
fi
for package in redis php dinit; do
  key="WASM_POSIX_DEP_$(tr '[:lower:]' '[:upper:]' <<< "$package")_DIR"
  if [ -z "${!key:-}" ]; then
    if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
      echo "ERROR: the Redis image recipe requires $key" >&2
      exit 1
    fi
    output="$("${xtask[@]}" build-deps resolve "$package")"
    export "$key=$output"
  fi
done

source "$REPO_ROOT/scripts/package-build-roots.sh"
# Read the resolver-verified source dependency, including upstream's bundled
# Predis and Twig archives. Standalone callers use the same package resolver.
if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ] || [ "${WASM_POSIX_RESOLUTION_POLICY:-}" = source-only-v1 ]; then
  admin_source="$(kandelo_package_source_dependency_dir phpcacheadmin-source)"
else
  admin_source="$(kandelo_package_source_dependency_dir phpcacheadmin-source 2>/dev/null || true)"
  if [ -z "$admin_source" ]; then
    admin_source="$("${xtask[@]}" build-deps resolve phpcacheadmin-source)"
  fi
fi
# A resolver build writes the image under its own work root so the
# checkout stays untouched; a standalone run writes the browser demo copy.
VFS_DIR="$REPO_ROOT/apps/browser-demos/public"
if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
  : "${WASM_POSIX_DEP_WORK_DIR:?resolver VFS builds require WASM_POSIX_DEP_WORK_DIR}"
  VFS_DIR="$WASM_POSIX_DEP_WORK_DIR"
fi
mkdir -p -- "$VFS_DIR"
stage="$(mktemp -d "$VFS_DIR/.redis-vfs.XXXXXX")"
trap 'rm -rf -- "$stage"' EXIT
vfs="$stage/redis-vfs.kandelo-disk"
env -u SOURCE_DATE_EPOCH "${xtask[@]}" vfs-image build \
  'images/vfs/manifests/products/redis.kandelo-manifest#*' images/rootfs \
  --standalone-product --resolver-artifacts --max-size 134217728 --compress \
  --artifact "admin-source=$admin_source" \
  --artifact "dinit=$WASM_POSIX_DEP_DINIT_DIR/dinit.wasm" \
  --artifact "dinitctl=$WASM_POSIX_DEP_DINIT_DIR/dinitctl.wasm" \
  --artifact "services=$REPO_ROOT/images/rootfs/etc/services" -o "$vfs"
node --import tsx scripts/check-image-layout.ts --build-reader --require-demo-config --require-session redis-vfs "$vfs"

# Mirror into local-binaries/ so the @binaries/ Vite alias resolves for
# pages/redis/main.ts. See sibling build-nginx-vfs-image.sh for rationale.
# A resolver caller owns the declared work and output roots. Keep the
# reviewed checkout read-only and suppress the developer-only local mirror.
if [ -n "${WASM_POSIX_DEP_WORK_DIR:-}" ] && [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
  export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
  export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
fi
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary redis-vfs "$vfs"
mv -f -- "$vfs" "$VFS_DIR/redis-vfs.kandelo-disk"
