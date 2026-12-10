#!/usr/bin/env bash
# The browser starts either the Aria or InnoDB dinit service from this disk.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
cd "$REPO_ROOT"

arch=wasm32
if [ "${1:-}" = --wasm64 ]; then
  arch=wasm64
  shift
fi
if [ "$#" -gt 1 ] || [[ "${1:-}" == --* ]]; then
  echo "Usage: build-mariadb-vfs-image.sh [--wasm64] [OUTPUT]" >&2
  exit 2
fi
default="$REPO_ROOT/apps/browser-demos/public/mariadb.kandelo-disk"
if [ "$arch" = wasm64 ]; then
  default="$REPO_ROOT/apps/browser-demos/public/mariadb-64.kandelo-disk"
fi
output="${1:-$default}"

if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
  xtask=("$WASM_POSIX_XTASK_BIN")
else
  host_target="$(rustc -vV | awk '/^host: / {print $2}')"
  [ -n "$host_target" ] || { echo "ERROR: rustc did not report its host target" >&2; exit 1; }
  xtask=(cargo run --locked --quiet -p xtask --target "$host_target" --)
fi
for package in mariadb bash dash coreutils dinit; do
  key="WASM_POSIX_DEP_$(tr '[:lower:]' '[:upper:]' <<< "$package")_DIR"
  if [ -z "${!key:-}" ]; then
    if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
      echo "ERROR: the MariaDB image recipe requires $key" >&2
      exit 1
    fi
    # Only mariadbd varies by architecture. The standalone builder uses the
    # same wasm32 utilities and supervisor as the legacy browser images.
    dep_arch=wasm32
    if [ "$package" = mariadb ]; then dep_arch="$arch"; fi
    dependency="$("${xtask[@]}" build-deps resolve "$package" --arch "$dep_arch")"
    export "$key=$dependency"
  fi
done

mkdir -p -- "$(dirname "$output")"
stage="$(mktemp -d "$(dirname "$output")/.mariadb-vfs.XXXXXX")"
trap 'rm -rf -- "$stage"' EXIT
tables="$WASM_POSIX_DEP_MARIADB_DIR/share/mysql"
{
  printf 'use mysql;\n'
  cat "$tables/mysql_system_tables.sql"
  printf '\n'
  cat "$tables/mysql_performance_tables.sql"
  printf '\n'
  cat "$tables/mysql_system_tables_data.sql"
  printf '\nCREATE DATABASE IF NOT EXISTS test;\n'
} > "$stage/bootstrap.sql"

disk="$stage/mariadb-vfs.kandelo-disk"
# Preserve the standalone disks' reference timestamps.
env -u SOURCE_DATE_EPOCH "${xtask[@]}" vfs-image build \
  'images/vfs/manifests/products/mariadb.kandelo-manifest#*' images/rootfs \
  --manifest-fragment 'images/vfs/manifests/shell/coreutils-aliases.kandelo-manifest#aliases' \
  --standalone-product --max-size "$((256 * 1024 * 1024))" --compress \
  --artifact "bash=$(realpath -- "$WASM_POSIX_DEP_BASH_DIR/bash.wasm")" \
  --artifact "dash=$(realpath -- "$WASM_POSIX_DEP_DASH_DIR/dash.wasm")" \
  --artifact "coreutils=$(realpath -- "$WASM_POSIX_DEP_COREUTILS_DIR/coreutils.wasm")" \
  --artifact "dinit=$(realpath -- "$WASM_POSIX_DEP_DINIT_DIR/dinit.wasm")" \
  --artifact "dinitctl=$(realpath -- "$WASM_POSIX_DEP_DINIT_DIR/dinitctl.wasm")" \
  --artifact "mariadbd=$(realpath -- "$WASM_POSIX_DEP_MARIADB_DIR/mariadbd.wasm")" \
  --artifact "bootstrap-sql=$(realpath -- "$stage/bootstrap.sql")" \
  --artifact "services=$REPO_ROOT/images/rootfs/etc/services" -o "$disk"
node --import tsx scripts/check-image-layout.ts --build-reader "$disk"
mv -f -- "$disk" "$output"
