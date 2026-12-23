#!/usr/bin/env bash
# The C compiler of the X server build: wasm32posix-cc, with two link rules.
#
# WHY: the server and its modules use the same libraries (pixman, libdrm, GBM,
# EGL, epoxy). Elsewhere those are shared libraries, loaded once. Kandelo's are
# static, and Meson would link a private copy into every module, each with its
# own state. So the server is the one process-wide provider:
#
#   - a module (-shared) leaves library symbols undefined, and dlopen() binds
#     them to the server's;
#   - the server links and exports every library symbol its modules use. The
#     flags are in $XORG_MODULE_SYMBOLS, written by build-xorg-server.sh.
set -euo pipefail

shared=0
output=""
previous=""
for argument in "$@"; do
    [ "$argument" = -shared ] && shared=1
    [ "$previous" = -o ] && output="$argument"
    previous="$argument"
done

arguments=()
for argument in "$@"; do
    if [ "$shared" = 1 ]; then
        # Libraries come as -lNAME or as an absolute path; the build's own
        # archives (glamor) are relative and belong in the module.
        case "$argument" in
            -l*|/*.a) continue ;;
        esac
    fi
    arguments+=("$argument")
done
if [ "$output" = hw/xfree86/Xorg ] && [ -s "${XORG_MODULE_SYMBOLS:-}" ]; then
    arguments+=("@$XORG_MODULE_SYMBOLS")
fi
exec wasm32posix-cc "${arguments[@]}"
