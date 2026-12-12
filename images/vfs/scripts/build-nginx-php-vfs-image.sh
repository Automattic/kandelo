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
for package in shell nginx php dinit kernel; do
  key="WASM_POSIX_DEP_$(tr '[:lower:]' '[:upper:]' <<< "$package")_DIR"
  if [ -z "${!key:-}" ]; then
    if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
      echo "ERROR: the Nginx PHP-FPM image recipe requires $key" >&2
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
stage="$(mktemp -d "$VFS_DIR/.nginx-php-vfs.XXXXXX")"
trap 'rm -rf -- "$stage"' EXIT

# Adminer distributes PHP as a single release file. Verify its pinned product
# provenance before supplying the file to the contents manifest.
adminer_input="$(python3 -I - <<'PY'
import tomllib
with open("images/vfs/products/browser-nginx-php.toml", "rb") as source:
    (adminer,) = (entry for entry in tomllib.load(source)["software"]["archive"]
                 if entry["id"] == "adminer")
print(adminer["url"], adminer["sha256"], sep="\t")
PY
)"
IFS=$'\t' read -r adminer_url adminer_sha256 <<< "$adminer_input"
adminer="$stage/adminer.php"
if [ -n "${WASM_POSIX_DEP_ADMINER_DIR:-}" ]; then
  adminer="$WASM_POSIX_DEP_ADMINER_DIR/adminer.php"
else
  curl -fsSL -o "$adminer" -- "$adminer_url"
fi
printf '%s  %s\n' "$adminer_sha256" "$adminer" | shasum -a 256 -c -

plan="images/vfs/manifests/products/nginx-php.kandelo-manifest"
args=(
  --base "$WASM_POSIX_DEP_SHELL_DIR/shell.kandelo-disk" --shell-derived --resolver-artifacts
  --artifact "nginx=$WASM_POSIX_DEP_NGINX_DIR/nginx.wasm"
  --artifact "php-fpm=$WASM_POSIX_DEP_PHP_DIR/php-fpm.wasm"
  --artifact "adminer=$adminer"
)
mkdir -p "$stage/empty-cache"
"${xtask[@]}" vfs-image build "$plan#base" images/rootfs "${args[@]}" \
  --manifest-fragment "$plan#opcache" --artifact "opcache=$stage/empty-cache" -o "$stage/prewarm.kandelo-disk"
node --import tsx "$SCRIPT_DIR/stage-php-opcache.ts" \
  "$stage/prewarm.kandelo-disk" "$WASM_POSIX_DEP_PHP_DIR/php.wasm" "$WASM_POSIX_DEP_PHP_DIR/php-fpm.wasm" \
  "$WASM_POSIX_DEP_KERNEL_DIR/kandelo-kernel.wasm" "$stage/opcache" /srv/www 0

vfs="$stage/nginx-php-vfs.kandelo-disk"
"${xtask[@]}" vfs-image build "$plan#*" images/rootfs "${args[@]}" --compress \
  --artifact "opcache=$stage/opcache" \
  --artifact "dinit=$WASM_POSIX_DEP_DINIT_DIR/dinit.wasm" \
  --artifact "dinitctl=$WASM_POSIX_DEP_DINIT_DIR/dinitctl.wasm" -o "$vfs"
node --import tsx scripts/check-image-layout.ts --build-reader --require-demo-config --require-session nginx-php-vfs "$vfs"

if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
  export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
  export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled
fi
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary nginx-php-vfs "$vfs"
mv -f -- "$vfs" "$VFS_DIR/nginx-php-vfs.kandelo-disk"
