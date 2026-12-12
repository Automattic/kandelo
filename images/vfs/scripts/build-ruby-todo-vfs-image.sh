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
if [ -z "${WASM_POSIX_DEP_RUBY_DIR:-}" ]; then
  if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    echo "ERROR: the Ruby todo image recipe requires WASM_POSIX_DEP_RUBY_DIR" >&2
    exit 1
  fi
  WASM_POSIX_DEP_RUBY_DIR="$("${xtask[@]}" build-deps resolve ruby)"
fi
export WASM_POSIX_DEP_RUBY_DIR

VFS_DIR="$REPO_ROOT/apps/browser-demos/public"
if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
  : "${WASM_POSIX_DEP_WORK_DIR:?resolver VFS builds require WASM_POSIX_DEP_WORK_DIR}"
  VFS_DIR="$WASM_POSIX_DEP_WORK_DIR"
fi
mkdir -p -- "$VFS_DIR"
stage="$(mktemp -d "$VFS_DIR/.ruby-todo-vfs.XXXXXX")"
trap 'rm -rf -- "$stage"' EXIT
vfs="$stage/ruby-todo-vfs.kandelo-disk"
env -u SOURCE_DATE_EPOCH "${xtask[@]}" vfs-image build \
  'images/vfs/manifests/products/ruby-todo.kandelo-manifest#*' images/rootfs \
  --standalone-product --resolver-artifacts --max-size 268435456 --compress \
  --artifact "todo-app=$REPO_ROOT/images/vfs/ruby-todo-app" \
  --artifact "services=$REPO_ROOT/images/rootfs/etc/services" -o "$vfs"
node --import tsx scripts/check-image-layout.ts --build-reader --require-demo-config --require-session ruby-todo-vfs "$vfs"

if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
  export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
  export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
fi
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary ruby-todo-vfs "$vfs"
mv -f -- "$vfs" "$VFS_DIR/ruby-todo-vfs.kandelo-disk"
