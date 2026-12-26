#!/usr/bin/env bash
# Assemble a service family image from the exact inputs in its package recipe:
# web-stack from packages on the shell, wordpress-family from its component
# disks.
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

dependency() {
  local package="$1" key
  key="WASM_POSIX_DEP_$(tr '[:lower:]-' '[:upper:]_' <<< "$package")_DIR"
  if [ -z "${!key:-}" ] || [ ! -d "${!key}" ]; then
    echo "ERROR: $family requires the staged $package package" >&2
    return 1
  fi
  realpath -- "${!key}"
}

component() {
  local package="$1" dir
  dir="$(dependency "$package")"
  if [ ! -s "$dir/$package.kandelo-disk" ]; then
    echo "ERROR: $family requires the staged $package disk" >&2
    return 1
  fi
  printf '%s\n' "$dir/$package.kandelo-disk"
}

control="${WASM_POSIX_DEP_SERVICE_ACTIVITY_TOOLS_DIR:?image families require service-activity-tools}/service-activity-control.wasm"
syslogd="${WASM_POSIX_DEP_SYSKLOGD_DIR:?image families require sysklogd}/syslogd.wasm"
for program in "$control" "$syslogd"; do
  [ -s "$program" ] || { echo "ERROR: missing or empty image family program $program" >&2; exit 1; }
done

mkdir -p -- "$(dirname "$output")"
work="$(mktemp -d "$(dirname "$output")/.$family-vfs.XXXXXX")"
work="$(realpath -- "$work")"
trap 'rm -rf -- "$work"' EXIT
plan="images/vfs/manifests/products/$family.kandelo-manifest"

case "$family" in
  web-stack)
    base="$(component shell)"
    dinit="$(dependency dinit)"
    php="$(dependency php)"
    kernel="$(dependency kernel)/kandelo-kernel.wasm"
    source "$root/scripts/package-build-roots.sh"
    admin_source="$(kandelo_package_source_dependency_dir phpcacheadmin-source)"
    # Adminer distributes PHP as a single release file. Verify its pinned
    # product provenance before supplying the file to the manifest.
    adminer_input="$(python3 -I - <<'PY'
import tomllib
with open("images/vfs/products/browser-web-stack.toml", "rb") as source:
    (adminer,) = (entry for entry in tomllib.load(source)["software"]["archive"]
                 if entry["id"] == "adminer")
print(adminer["url"], adminer["sha256"], sep="\t")
PY
)"
    IFS=$'\t' read -r adminer_url adminer_sha256 <<< "$adminer_input"
    adminer="$work/adminer.php"
    curl -fsSL -o "$adminer" -- "$adminer_url"
    printf '%s  %s\n' "$adminer_sha256" "$adminer" | shasum -a 256 -c -
    shell_args=(--base "$base" --shell-derived --resolver-artifacts)
    inputs=(--reuse-inherited --resolver-artifacts --artifact "adminer=$adminer"
      --artifact "admin-source=$admin_source"
      --artifact "todo-app=$root/images/vfs/ruby-todo-app"
      --artifact "dinit=$dinit/dinit.wasm" --artifact "dinitctl=$dinit/dinitctl.wasm")
    components=()

    # Two build-time guests compile what the services would otherwise
    # compile on first request. Each boots only the sections it compiles.
    # PHP-FPM's opcache covers the FPM site; the Redis board runs on the
    # PHP CLI without opcache, so its section is not part of this image.
    mkdir -- "$work/empty-cache" "$work/empty-bytecode"
    "$WASM_POSIX_XTASK_BIN" vfs-image build "$plan#php" images/rootfs "${shell_args[@]}" \
      --artifact "adminer=$adminer" --manifest-fragment "$plan#opcache" \
      --artifact "opcache=$work/empty-cache" -o "$work/prewarm-php.kandelo-disk"
    node --import tsx images/vfs/scripts/stage-php-opcache.ts \
      "$work/prewarm-php.kandelo-disk" "$php/php.wasm" "$php/php-fpm.wasm" \
      "$kernel" "$work/opcache" /srv/www 0
    # CPython writes some cache files during startup, before compileall runs.
    # Preserve the reference timestamp these files recorded in the old build guest.
    env -u SOURCE_DATE_EPOCH "$WASM_POSIX_XTASK_BIN" vfs-image build "$plan#python" images/rootfs \
      "${shell_args[@]}" --reuse-inherited --manifest-fragment "$plan#bytecode" \
      --artifact "bytecode=$work/empty-bytecode" -o "$work/prewarm-python.kandelo-disk"
    node --import tsx images/vfs/scripts/stage-python-bytecode.ts \
      "$work/prewarm-python.kandelo-disk" "$(dependency cpython)/python.wasm" \
      "$kernel" "$work/bytecode" /usr/lib/python3.13 /srv/www/notes
    inputs+=(--artifact "opcache=$work/opcache" --artifact "bytecode=$work/bytecode")
    ;;
  wordpress-family)
    base="$(component lamp)"
    wordpress="$(component wordpress)"
    inputs=(--reuse-inherited --artifact "wordpress=$wordpress")
    components=(--component "lamp=$base" --component "wordpress=$wordpress")
    ;;
  *) echo "ERROR: unknown image family $family" >&2; exit 2 ;;
esac

# Every file in $stage becomes an artifact of the image; the activity list
# is an input to the stage, so it lives beside it.
stage="$work/artifacts"
activities="$work/activities.json"
mkdir -- "$stage"
node --import tsx images/vfs/scripts/image-family-browser-inputs.ts "$family" "$activities" "$stage"
"$WASM_POSIX_XTASK_BIN" image-family stage "$family" "$stage" --activities "$activities" ${components[@]+"${components[@]}"}
for file in "$stage"/*; do
  inputs+=(--artifact "${file##*/}=$file")
done

disk="$work/$family-vfs.kandelo-disk"
"$WASM_POSIX_XTASK_BIN" vfs-image build "$plan#*" images/rootfs \
  --base "$base" --shell-derived --compress "${inputs[@]}" \
  --artifact "control=$(realpath -- "$control")" --artifact "syslogd=$(realpath -- "$syslogd")" -o "$disk"
node --import tsx scripts/check-image-layout.ts --build-reader --require-demo-config --require-session "$family-vfs" "$disk"
mv -f -- "$disk" "$output"
