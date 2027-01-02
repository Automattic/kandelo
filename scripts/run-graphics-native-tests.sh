#!/usr/bin/env bash
# Run the native tests of the graphics libraries: our GBM, the ownership of DRM
# files, and our changes to the Wayland client library (tests/graphics/run-*).
# They compile the libraries' C for your computer, with a fake kernel behind
# them, so they need no package, no sysroot and no browser.
#
#   scripts/run-graphics-native-tests.sh [name ...]    for example: gbm-unit
#
# Without a name it runs all. The tools and the sources of libdrm and Wayland
# come from our locked nixpkgs, which has the same releases as our packages.
# The targeted PR check graphics-native runs this. WHY a list from the files and
# not from here: a new tests/graphics/run-*.sh must not wait for somebody to
# name it.
set -euo pipefail
cd "$(dirname "$0")/.."

if [ -z "${KANDELO_GRAPHICS_NATIVE_TOOLS:-}" ]; then
    export KANDELO_GRAPHICS_NATIVE_TOOLS=1
    exec nix shell --inputs-from . nixpkgs#clang nixpkgs#llvm nixpkgs#wayland-scanner.bin nixpkgs#python3 \
        --command bash "scripts/$(basename "$0")" "$@"
fi

mkdir -p .scratch
work="$(mktemp -d "$PWD/.scratch/graphics-native.XXXXXX")"
trap 'rm -rf "$work"' EXIT
locked() { nix build --inputs-from . --no-link --print-out-paths "nixpkgs#$1"; }
wayland="$(locked wayland.src)"
libdrm="$(locked libdrm.src)"
protocols="$(locked wayland-protocols)"
# The Wayland library calls listeners through libffi.
CPATH="$(locked libffi.dev)/include"
LIBRARY_PATH="$(locked libffi.out)/lib"
export CPATH LIBRARY_PATH
python3 - "$wayland" libwayland "$libdrm" libdrm "$work" <<'PY'
import hashlib, pathlib, sys, tarfile, tomllib
*sources, work = sys.argv[1:]
for archive, package in zip(sources[::2], sources[1::2]):
    manifest = tomllib.loads(pathlib.Path(f"packages/registry/{package}/package.toml").read_text())
    found = hashlib.sha256(pathlib.Path(archive).read_bytes()).hexdigest()
    if found != manifest["source"]["sha256"]:
        sys.exit(f"{package}: our package and nixpkgs have different releases ({archive}). Move both together.")
    with tarfile.open(archive) as tar:
        tar.extractall(f"{work}/{package}", filter="data")
PY
wayland_source="$(echo "$work"/libwayland/wayland-*)"
libdrm_source="$(echo "$work"/libdrm/libdrm-*)"
# The public headers as the libdrm package installs them.
mkdir -p "$work/drm/include/libdrm"
cp "$libdrm_source"/xf86drm.h "$work/drm/include/libdrm/"
cp -R "$libdrm_source"/include/drm "$work/drm/include/drm"
export KANDELO_GBM_LIBDRM_PREFIX="$work/drm"
dmabuf="$protocols/share/wayland-protocols/stable/linux-dmabuf/linux-dmabuf-v1.xml"

if [ $# -eq 0 ]; then
    for script in tests/graphics/run-*; do
        name="$(basename "$script")"
        name="${name#run-}"
        set -- "$@" "${name%.*}"
    done
fi
failed=()
for name in "$@"; do
    script="$(echo "tests/graphics/run-$name".*)"
    [ -f "$script" ] || { echo "No native graphics test $name" >&2; exit 1; }
    arguments=()
    case "$name" in
        wayland-fork-boundary) ;;
        wayland-layout-guard) arguments=("$wayland_source/src") ;;
        wayland-window-*) arguments=("$dmabuf" "$wayland_source" "$work/drm") ;;
        wayland-*) arguments=("$wayland") ;;
    esac
    run=(bash)
    case "$script" in *.py) run=(python3) ;; esac
    if "${run[@]}" "$script" ${arguments[@]+"${arguments[@]}"} > "$work/log" 2>&1; then
        echo "ok      $name"
    else
        cat "$work/log"
        echo "FAILED  $name"
        failed+=("$name")
    fi
done
if [ ${#failed[@]} -gt 0 ]; then
    echo "${#failed[@]} of $# native graphics tests failed: ${failed[*]}" >&2
    exit 1
fi
echo "All $# native graphics tests passed."
