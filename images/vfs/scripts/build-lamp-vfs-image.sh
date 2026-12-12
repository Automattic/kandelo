#!/usr/bin/env bash
# Build the dinit-based WordPress and MariaDB browser image from the shell.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
cd "$REPO_ROOT"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/package-build-roots.sh"
output="${1:-$REPO_ROOT/apps/browser-demos/public/lamp.kandelo-disk}"

if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
  xtask=("$WASM_POSIX_XTASK_BIN")
else
  host_target="$(rustc -vV | awk '/^host: / {print $2}')"
  [ -n "$host_target" ] || { echo "ERROR: rustc did not report its host target" >&2; exit 1; }
  xtask=(cargo run --locked --quiet -p xtask --target "$host_target" --)
fi
for package in shell mariadb nginx php dinit msmtpd kernel; do
  key="WASM_POSIX_DEP_$(tr '[:lower:]' '[:upper:]' <<< "$package")_DIR"
  if [ -z "${!key:-}" ]; then
    if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
      echo "ERROR: the LAMP image recipe requires $key" >&2
      exit 1
    fi
    dependency="$("${xtask[@]}" build-deps resolve "$package")"
    export "$key=$dependency"
  fi
done

mkdir -p -- "$(dirname "$output")"
stage="$(mktemp -d "$(dirname "$output")/.lamp-vfs.XXXXXX")"
stage="$(realpath -- "$stage")"
trap 'kandelo_package_remove_private_tree "$stage"' EXIT
guest_stage="$SCRIPT_DIR/stage-wordpress-build.ts"
node --import tsx "$guest_stage" sources "$stage" "$WASM_POSIX_DEP_MARIADB_DIR/share/mysql"
mkdir "$stage/empty"
plan=(
  'images/vfs/manifests/products/lamp.kandelo-manifest#*' images/rootfs
  --base "$WASM_POSIX_DEP_SHELL_DIR/shell.kandelo-disk" --shell-derived --reuse-inherited
  --artifact "nginx=$WASM_POSIX_DEP_NGINX_DIR/nginx.wasm" --artifact "php-fpm=$WASM_POSIX_DEP_PHP_DIR/php-fpm.wasm"
  --artifact "msmtpd=$WASM_POSIX_DEP_MSMTPD_DIR/msmtpd.wasm" --artifact "dinit=$WASM_POSIX_DEP_DINIT_DIR/dinit.wasm"
  --artifact "dinitctl=$WASM_POSIX_DEP_DINIT_DIR/dinitctl.wasm"
  --artifact "wordpress-source=$(cat "$stage/wordpress-source-path")"
  --artifact "mariadbd=$WASM_POSIX_DEP_MARIADB_DIR/mariadbd.wasm"
)
for name in wp-template wp-init wp-config smtp-plugin admin-email-plugin admin-rehash secrets-script secrets-placeholder mysql-benchmark bootstrap-sql; do
  plan+=(--artifact "$name=$stage/$name")
done
"${xtask[@]}" vfs-image build "${plan[@]}" --artifact "mysql-data=$stage/empty" \
  --artifact "opcache=$stage/empty" -o "$stage/prewarm.kandelo-disk"
node --import tsx "$guest_stage" state "$stage/prewarm.kandelo-disk" "$WASM_POSIX_DEP_PHP_DIR/php.wasm" "$WASM_POSIX_DEP_PHP_DIR/php-fpm.wasm" \
  "$WASM_POSIX_DEP_KERNEL_DIR/kandelo-kernel.wasm" "$stage" "$WASM_POSIX_DEP_MARIADB_DIR/mariadbd.wasm"

disk="$stage/lamp.kandelo-disk"
"${xtask[@]}" vfs-image build "${plan[@]}" --artifact "mysql-data=$stage/mysql-data" \
  --artifact "opcache=$stage/opcache" --compress -o "$disk"
node --import tsx scripts/check-image-layout.ts --build-reader --require-demo-config --require-session lamp "$disk"
mv -f -- "$disk" "$output"
