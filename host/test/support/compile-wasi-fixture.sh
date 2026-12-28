#!/usr/bin/env bash
# Compile a C file that brings no libc to a WASI program: compile-wasi-fixture.sh SOURCE OUT
#
# The SDK's compilers make Kandelo programs, so this uses the plain ones of
# the dev shell. A WASI program runs here if it imports a shared memory.
set -euo pipefail
"${LLVM_BIN:?run in the dev shell}/clang" --target=wasm32-unknown-unknown -O2 -Wall -Werror \
    -nostdlib -ffreestanding -fno-builtin -matomics -mbulk-memory \
    -fuse-ld="$LLVM_BIN/wasm-ld" -Wl,--no-entry -Wl,--import-memory -Wl,--shared-memory \
    -Wl,--initial-memory=1048576 -Wl,--max-memory=1073741824 "$1" -o "$2"
