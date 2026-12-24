#!/usr/bin/env bash
#
# Build libffi (libffi.a) — the full libffi port for wasm32-posix-kernel
# (PR20): real type classification in ffi_call plus ffi_closure over a
# static trampoline pool. There is no source tarball to fetch: the port
# is `src/ffi_core.c` + `include/ffi.h` plus the two combinatorial TUs
# `gen-dispatch.sh` emits (the ffi_call signature switch and the closure
# trampoline pool). See include/ffi.h for the design and
# docs/plans/2026-07-14-build-hyprland-class-compositor-plan.md §4.
#
# The three objects stay separate in the archive on purpose: a consumer
# that never creates closures (libwayland) links ffi_core.o +
# ffi_dispatch.o and does not pay for the trampoline pool.
#
# `package.toml`'s sentinel `[source]` block exists to satisfy the
# resolver schema, not to be downloaded.
#
# Honors the dep-resolver build-script contract (see
# docs/package-management.md). When invoked via
# `cargo xtask build-deps resolve libffi`, env vars are set by the
# resolver and the build installs into the shared cache:
#
#     WASM_POSIX_DEP_OUT_DIR  # where to install lib/ + include/

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
INSTALL_DIR="${WASM_POSIX_DEP_OUT_DIR:-$SCRIPT_DIR/libffi-install}"

if ! command -v wasm32posix-cc &>/dev/null; then
    echo "ERROR: wasm32posix-cc not found. Run 'npm link' in sdk/ first." >&2
    exit 1
fi
if ! command -v wasm32posix-ar &>/dev/null; then
    echo "ERROR: wasm32posix-ar not found." >&2
    exit 1
fi

# Empty the output prefix rather than replacing it: the resolver owns
# WASM_POSIX_DEP_OUT_DIR and records its inode identity, so an rm -rf +
# mkdir of the directory ITSELF makes the publish step reject the build
# ("build stage changed identity and was preserved").
mkdir -p "$INSTALL_DIR"
find "$INSTALL_DIR" -mindepth 1 -delete
mkdir -p "$INSTALL_DIR/lib/pkgconfig" "$INSTALL_DIR/include"

BUILD_DIR="$(mktemp -d)"
trap 'rm -rf "$BUILD_DIR"' EXIT

echo "==> Generating dispatch + closure pool..."
bash "$SCRIPT_DIR/gen-dispatch.sh" "$BUILD_DIR"

echo "==> Compiling libffi..."
# Elsewhere ffi_call() reaches a function that takes fewer arguments than the
# call passes, and GObject signals depend on it.
# docs/sdk-workarounds.md#callback-casts.
for tu in ffi_core ffi_dispatch ffi_closure_pool; do
    src="$SCRIPT_DIR/src/$tu.c"
    [ -f "$src" ] || src="$BUILD_DIR/$tu.c"
    wasm32posix-cc -c -O2 -fPIC --kandelo-callback-casts \
        -I"$SCRIPT_DIR/include" \
        -I"$SCRIPT_DIR/src" \
        "$src" -o "$BUILD_DIR/$tu.o"
done

echo "==> Archiving libffi.a..."
wasm32posix-ar rcs "$INSTALL_DIR/lib/libffi.a" \
    "$BUILD_DIR/ffi_core.o" \
    "$BUILD_DIR/ffi_dispatch.o" \
    "$BUILD_DIR/ffi_closure_pool.o"

cp "$SCRIPT_DIR/include/ffi.h" "$INSTALL_DIR/include/ffi.h"

# The pkg-config name upstream libffi installs, so a consumer's
# `Requires.private: libffi` (libwayland's) resolves the archive.
cat > "$INSTALL_DIR/lib/pkgconfig/libffi.pc" <<PCEOF
prefix=$INSTALL_DIR
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: libffi
Description: Library supporting Foreign Function Interfaces
Version: $WASM_POSIX_DEP_VERSION
Libs: -L\${libdir} -lffi
Cflags: -I\${includedir}
PCEOF

echo "==> libffi installed at $INSTALL_DIR"
echo "    lib/libffi.a ($(wc -c < "$INSTALL_DIR/lib/libffi.a") bytes)"
