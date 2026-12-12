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
for package in shell nginx cpython dinit kernel; do
  key="WASM_POSIX_DEP_$(tr '[:lower:]' '[:upper:]' <<< "$package")_DIR"
  if [ -z "${!key:-}" ]; then
    if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
      echo "ERROR: the Nginx Python image recipe requires $key" >&2
      exit 1
    fi
    output="$("${xtask[@]}" build-deps resolve "$package")"
    export "$key=$output"
  fi
done

VFS_DIR="$REPO_ROOT/apps/browser-demos/public"
if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
  : "${WASM_POSIX_DEP_WORK_DIR:?resolver VFS builds require WASM_POSIX_DEP_WORK_DIR}"
  VFS_DIR="$WASM_POSIX_DEP_WORK_DIR"
fi
mkdir -p -- "$VFS_DIR"
stage="$(mktemp -d "$VFS_DIR/.nginx-python-vfs.XXXXXX")"
trap 'rm -rf -- "$stage"' EXIT

plan="images/vfs/manifests/products/nginx-python.kandelo-manifest"
args=(
  --base "$WASM_POSIX_DEP_SHELL_DIR/shell.kandelo-disk" --shell-derived --reuse-inherited --resolver-artifacts
  --artifact "nginx=$WASM_POSIX_DEP_NGINX_DIR/nginx.wasm"
  --artifact "dinit=$WASM_POSIX_DEP_DINIT_DIR/dinit.wasm"
  --artifact "dinitctl=$WASM_POSIX_DEP_DINIT_DIR/dinitctl.wasm"
)
mkdir -p "$stage/empty-bytecode"
# CPython writes some cache files during startup, before compileall runs.
# Preserve the reference timestamp these files recorded in the old build guest.
env -u SOURCE_DATE_EPOCH "${xtask[@]}" vfs-image build "$plan#*" images/rootfs "${args[@]}" \
  --artifact "bytecode=$stage/empty-bytecode" -o "$stage/prewarm.kandelo-disk"
node --import tsx "$SCRIPT_DIR/stage-python-bytecode.ts" \
  "$stage/prewarm.kandelo-disk" "$WASM_POSIX_DEP_CPYTHON_DIR/python.wasm" \
  "$WASM_POSIX_DEP_KERNEL_DIR/kandelo-kernel.wasm" "$stage/bytecode" /usr/lib/python3.13 /srv/www/notes

vfs="$stage/nginx-python-vfs.kandelo-disk"
"${xtask[@]}" vfs-image build "$plan#*" images/rootfs "${args[@]}" --compress \
  --artifact "bytecode=$stage/bytecode" -o "$vfs"
node --import tsx scripts/check-image-layout.ts --build-reader --require-demo-config --require-session nginx-python-vfs "$vfs"

if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
  export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
  export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
fi
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary nginx-python-vfs "$vfs"
mv -f -- "$vfs" "$VFS_DIR/nginx-python-vfs.kandelo-disk"
