#!/usr/bin/env bash
# Assemble a service family from the exact component disks in its package recipe.
set -euo pipefail
root="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$root"

if [ "$#" -ne 2 ]; then
  echo "Usage: build-image-family.sh web-stack|wordpress-family OUTPUT" >&2
  exit 2
fi
family="$1"
output="$2"
: "${WASM_POSIX_XTASK_BIN:?image families require resolver-supplied xtask}"

component() {
  local package="$1" key
  key="WASM_POSIX_DEP_$(tr '[:lower:]-' '[:upper:]_' <<< "$package")_DIR"
  if [ -z "${!key:-}" ] || [ ! -s "${!key}/$package.kandelo-disk" ]; then
    echo "ERROR: $family requires the staged $package disk" >&2
    return 1
  fi
  realpath -- "${!key}/$package.kandelo-disk"
}

case "$family" in
  web-stack)
    base="$(component nginx-php-vfs)"
    static="$(component nginx-vfs)"
    python="$(component nginx-python-vfs)"
    ruby="$(component ruby-todo-vfs)"
    redis="$(component redis-vfs)"
    inputs=(--artifact "nginx-php-vfs=$base" --artifact "nginx-vfs=$static"
      --artifact "nginx-python-vfs=$python" --artifact "ruby-todo-vfs=$ruby" --artifact "redis-vfs=$redis")
    components=(--component "nginx-php-vfs=$base" --component "nginx-vfs=$static"
      --component "nginx-python-vfs=$python" --component "redis-vfs=$redis")
    ;;
  wordpress-family)
    base="$(component lamp)"
    wordpress="$(component wordpress)"
    inputs=(--artifact "wordpress=$wordpress")
    components=(--component "lamp=$base" --component "wordpress=$wordpress")
    ;;
  *) echo "ERROR: unknown image family $family" >&2; exit 2 ;;
esac
control="${WASM_POSIX_DEP_SERVICE_ACTIVITY_TOOLS_DIR:?image families require service-activity-tools}/service-activity-control.wasm"
syslogd="${WASM_POSIX_DEP_SYSKLOGD_DIR:?image families require sysklogd}/syslogd.wasm"
for program in "$control" "$syslogd"; do
  [ -s "$program" ] || { echo "ERROR: missing or empty image family program $program" >&2; exit 1; }
done

mkdir -p -- "$(dirname "$output")"
work="$(mktemp -d "$(dirname "$output")/.$family-vfs.XXXXXX")"
work="$(realpath -- "$work")"
trap 'rm -rf -- "$work"' EXIT
# Every file in $stage becomes an artifact of the image; the activity list
# is an input to the stage, so it lives beside it.
stage="$work/artifacts"
activities="$work/activities.json"
mkdir -- "$stage"
node --import tsx images/vfs/scripts/image-family-browser-inputs.ts "$family" "$activities" "$stage"
"$WASM_POSIX_XTASK_BIN" image-family stage "$family" "$stage" --activities "$activities" "${components[@]}"
for file in "$stage"/*; do
  inputs+=(--artifact "${file##*/}=$file")
done

disk="$work/$family-vfs.kandelo-disk"
"$WASM_POSIX_XTASK_BIN" vfs-image build "images/vfs/manifests/products/$family.kandelo-manifest#*" images/rootfs \
  --base "$base" --shell-derived --reuse-inherited --compress "${inputs[@]}" \
  --artifact "control=$(realpath -- "$control")" --artifact "syslogd=$(realpath -- "$syslogd")" -o "$disk"
node --import tsx scripts/check-image-layout.ts --build-reader --require-demo-config --require-session "$family-vfs" "$disk"
mv -f -- "$disk" "$output"
