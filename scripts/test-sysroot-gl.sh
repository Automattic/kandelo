#!/usr/bin/env bash
# The SDK sysroot's libEGL.a and libGLESv2.a are the Rust driver
# (crates/kandelo-gl), so an ordinary `-lEGL -lGLESv2` link reaches it
# (Rust GPU slice 8, ruling F16). Run after
#   scripts/dev-shell.sh bash scripts/build-musl.sh --ensure --core-only
# inside scripts/dev-shell.sh. Checks:
#   - both archives equal crates/kandelo-gl/build-archive.sh's output byte
#     for byte, and egl.pc and glesv2.pc are installed;
#   - sysroot64 has no libEGL.a (the driver is wasm32 only);
#   - programs/kgpu-gl-link.c links with -lEGL -lGLESv2 and its imports pass
#     scripts/check-kgpu-gl-imports.py;
#   - a wasm64 link of the same source fails with "unable to find library
#     -lEGL".
# The driver archive is rebuilt with --out under a private Cargo target
# directory, which takes a few minutes the first time.
set -euo pipefail
: "${KANDELO_DEV_SHELL_TOOL_PATH:?run through scripts/dev-shell.sh}"
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
fail() { echo "test-sysroot-gl: FAIL: $*" >&2; exit 1; }

work="$(mktemp -d "${TMPDIR:-/tmp}/test-sysroot-gl.XXXXXX")"
trap 'rm -rf "${work:?}"' EXIT

sysroot="$REPO_ROOT/sysroot"
for name in libEGL.a libGLESv2.a; do
    [ -f "$sysroot/lib/$name" ] && [ ! -L "$sysroot/lib/$name" ] \
        || fail "sysroot/lib/$name is not a regular file"
done
for name in egl.pc glesv2.pc; do
    [ -f "$sysroot/lib/pkgconfig/$name" ] || fail "sysroot/lib/pkgconfig/$name is missing"
done

# The sysroot copy is built with --out (paths remapped), so a fresh --out
# build in any target directory must produce the same bytes.
CARGO_TARGET_DIR="${KANDELO_TEST_SYSROOT_GL_TARGET:-$REPO_ROOT/target/test-sysroot-gl}" \
    bash "$REPO_ROOT/crates/kandelo-gl/build-archive.sh" --out "$work/libkandelo_gl.a" >/dev/null
for name in libEGL.a libGLESv2.a; do
    cmp -s "$work/libkandelo_gl.a" "$sysroot/lib/$name" \
        || fail "sysroot/lib/$name differs from build-archive.sh's output"
done

if [ -e "$REPO_ROOT/sysroot64/lib/libEGL.a" ] || [ -e "$REPO_ROOT/sysroot64/lib/libGLESv2.a" ]; then
    fail "sysroot64 has a GL archive; the driver is wasm32 only"
fi

source_file="$REPO_ROOT/programs/kgpu-gl-link.c"
"$REPO_ROOT/sdk/bin/wasm32-kandelo-cc" "$source_file" -O2 -lEGL -lGLESv2 -o "$work/kgpu-gl-link.wasm" \
    || fail "kgpu-gl-link.c did not link with -lEGL -lGLESv2"
python3 "$REPO_ROOT/scripts/check-kgpu-gl-imports.py" "$work/kgpu-gl-link.wasm" \
    || fail "kgpu-gl-link.wasm failed the kgpu import check"

if "$REPO_ROOT/sdk/bin/wasm64-kandelo-cc" "$source_file" -O2 -lEGL -lGLESv2 -o "$work/kgpu-gl-link64.wasm" \
    >"$work/wasm64.log" 2>&1; then
    fail "a wasm64 link of kgpu-gl-link.c succeeded"
fi
grep -q "unable to find library -lEGL" "$work/wasm64.log" || {
    cat "$work/wasm64.log" >&2
    fail "the wasm64 link failed for another reason"
}
echo "test-sysroot-gl: PASS"
