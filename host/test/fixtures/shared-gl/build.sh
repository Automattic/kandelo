#!/usr/bin/env bash
# build.sh OUT DRIVER
# Build the shared GL driver fixture into the new directory OUT, against the
# kandelo-gl package's lib directory DRIVER.
#
#   shared/   program and libscene.so.1, both linked against the driver
#   static/   the same sources in one program, with the sysroot's driver
#   mixed/    program with the static driver, and the shared libscene.so.1
#             that needs the shared one
#   plugin/   a program that opens libscene.so.1 at run time
#
# <file> is the ordinary build and <file>.grouped its memory-group variant.
# WHY shell: it only runs the SDK's tools, as a package's build system does.
set -euo pipefail
SRC="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$SRC/../../../.." && pwd)"
OUT="$1" DRIVER="$2"
mkdir -p "$OUT/shared" "$OUT/static" "$OUT/mixed" "$OUT/plugin" "$OUT/link"
# Not named CC: the dev shell exports that, and cargo below would use it.
COMPILE="wasm32-kandelo-cc -O2"
finish() { # linked file, output, instrumenter and translator options...
    local linked=$1 out=$2; shift 2
    local side= entry=
    [ "${1:-}" = library ] && { side=--side-module; entry="--entry env.fork"; }
    "$REPO/scripts/run-wasm-fork-instrument.sh" $entry "$linked" -o "$out"
    (cd "$REPO" && cargo xtask stamp-abi-contract "$out")
    wasm32-kandelo-shared-memory $side "$out" -o "$out.grouped" >/dev/null
}

$COMPILE -fkandelo-shared-libraries -fkandelo-link-default=shared -shared "$SRC/scene.c" \
    -Wl,-soname,libscene.so.1 -L"$DRIVER" -lEGL -lGLESv2 -o "$OUT/link/libscene.so"
# -fPIC because program.c takes the address of the libraries' functions.
$COMPILE -fPIC "$SRC/program.c" -L"$OUT/link" -lscene -L"$DRIVER" -lEGL -lGLESv2 -o "$OUT/link/shared"
$COMPILE "$SRC/program.c" "$SRC/scene.c" -lEGL -lGLESv2 -o "$OUT/link/static"
# A link names every library in the process, so it names the shared driver
# too. The archives come first, so the program takes its calls from them.
$COMPILE -fPIC "$SRC/program.c" -L"$OUT/link" -lscene -L"$DRIVER" -fkandelo-link=EGL:static,GLESv2:static \
    -lEGL -lGLESv2 -lkandelo-gl -o "$OUT/link/mixed"
# A program that opens a library carries the libc functions the library and
# its dependencies import (docs/sdk-guide.md, "Plugin modules").
(cd "$REPO" && cargo xtask side-module-imports "$OUT/link/libscene.so" -o "$OUT/link/scene-imports.txt")
exports=$(cat "$OUT/link/scene-imports.txt" "$DRIVER/libkandelo-gl-imports.txt" | grep -v '^e\?gl[A-Z]' |
    sort -u | sed 's/.*/-Wl,-u,& -Wl,--export=&/')
$COMPILE "$SRC/plugin.c" -ldl $exports -o "$OUT/link/plugin"
finish "$OUT/link/libscene.so" "$OUT/shared/libscene.so.1" library &
finish "$OUT/link/shared" "$OUT/shared/program" &
finish "$OUT/link/static" "$OUT/static/program" &
finish "$OUT/link/mixed" "$OUT/mixed/program" &
finish "$OUT/link/plugin" "$OUT/plugin/program" &
for job in $(jobs -p); do wait "$job"; done
