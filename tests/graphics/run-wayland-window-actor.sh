#!/usr/bin/env bash
set -euo pipefail
repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
mkdir -p "$repo_root/.scratch"
output_dir="$(mktemp -d "$repo_root/.scratch/graphics-wayland-window.XXXXXX")"
trap 'rm -rf "$output_dir"' EXIT
mkdir -p "$output_dir/include/drm"
if [ -n "${2:-}" ]; then
    source_root="$2"
    cp "$source_root"/src/wayland-{client,client-core,util}.h "$output_dir/include/"
    cp "$repo_root"/libc/glue/wayland-egl-include/*.h "$output_dir/include/"
    wayland-scanner client-header "$source_root/protocol/wayland.xml" "$output_dir/include/wayland-client-protocol.h"
    sed -e 's/@WAYLAND_VERSION_MAJOR@/1/g' -e 's/@WAYLAND_VERSION_MINOR@/26/g' \
        -e 's/@WAYLAND_VERSION_MICRO@/0/g' -e 's/@WAYLAND_VERSION@/1.26.0/g' \
        "$source_root/src/wayland-version.h.in" > "$output_dir/include/wayland-version.h"
    cp "$repo_root/libc/musl-overlay/include/gbm.h" "$output_dir/include/"
    cp "$3"/include/drm/*.h "$output_dir/include/drm/"
else
    cp "$repo_root"/sysroot/include/wayland*.h "$repo_root/sysroot/include/gbm.h" "$output_dir/include/"
    cp "$repo_root"/sysroot/include/drm/*.h "$output_dir/include/drm/"
fi
protocol_xml="${1:-$repo_root/sysroot/share/wayland-protocols/stable/linux-dmabuf/linux-dmabuf-v1.xml}"
if [ ! -f "$protocol_xml" ]; then
    echo "Provide the installed wayland-protocols linux-dmabuf-v1.xml as argument 1" >&2
    exit 1
fi
wayland-scanner client-header "$protocol_xml" "$output_dir/include/linux-dmabuf-v1-client-protocol.h"
clang -g -O1 -pthread -fsanitize="${KANDELO_GRAPHICS_SANITIZERS:-undefined}" -fno-sanitize-recover=all -fno-omit-frame-pointer \
    -I"$repo_root/libc/glue" -include "$repo_root/tests/graphics/libc/wayland-window-double.h" \
    -c "$repo_root/libc/glue/drm_owned.c" -o "$output_dir/owned.o"
flags=();if [ "${KANDELO_WAYLAND_WINDOW_BEFORE_DRAIN:-0}" = 1 ];then flags+=(-DKANDELO_WAYLAND_WINDOW_BEFORE_HAS_DRAIN);fi
if [ -n "${KANDELO_WAYLAND_WINDOW_BEFORE:-}" ];then flags+=(-DKANDELO_WAYLAND_WINDOW_BEFORE "-DKANDELO_WAYLAND_WINDOW_SOURCE=\"$KANDELO_WAYLAND_WINDOW_BEFORE\"");fi
clang -g -O1 -pthread -fsanitize="${KANDELO_GRAPHICS_SANITIZERS:-undefined}" -fno-sanitize-recover=all -fno-omit-frame-pointer \
    ${flags[@]+"${flags[@]}"} -I"$output_dir/include" -I"$repo_root/libc/glue" \
    "$repo_root/tests/graphics/libc/wayland-window-actor.c" "$output_dir/owned.o" \
    "$repo_root/tests/graphics/libc/owned-resource-peer.c" "$repo_root/tests/graphics/libc/native-graphics-optional.c" -o "$output_dir/wayland-window"
python3 - "$output_dir/wayland-window" <<'PYTHON'
import subprocess,sys
modes=['exit','self-fork','constructor-exit','resize-exit','reentry']
if not __import__('os').environ.get('KANDELO_WAYLAND_WINDOW_BEFORE'):modes+=['pending','boundary','cached','frame-exit','frame-garbage-exit','frame-peer-origin','self-fork-boundary','constructor-fork','acquire-publication','retarget','dispatch-log','final-handoff','present-log','construct-present-log','nested-constructor-present']
if __import__('os').environ.get('KANDELO_WAYLAND_WINDOW_CASES'):modes=__import__('os').environ['KANDELO_WAYLAND_WINDOW_CASES'].split(',')
for mode in modes:
    result=subprocess.run([sys.argv[1],mode],capture_output=True,text=True,timeout=20)
    print(mode,result.returncode,result.stdout+result.stderr,flush=True)
    if __import__('os').environ.get('KANDELO_WAYLAND_WINDOW_BEFORE'):
        assert result.returncode in [61,63,64,65,66,67,68,69,70,71,72,74,75,76],(mode,result.returncode)
    else:assert result.returncode==0,(mode,result.returncode)
PYTHON
