#!/bin/bash
set -euo pipefail

# Install sysroot/lib/libdrm.a from the libdrm package and compile
# libc/glue/libgbm_stub.c into sysroot/lib/libgbm.a. Run after
# scripts/build-musl.sh has populated the sysroot with gbm.h from
# libc/musl-overlay/include/. Use --stage SYSROOT LIBDRM_PREFIX to
# populate a private SDK sysroot from a resolved libdrm package.
#
# libdrm is upstream 2.4.134, KMS subset only. The recipe lives at
# packages/registry/libdrm/; the dep-resolver compiles xf86drm.c /
# xf86drmMode.c / xf86drmHash.c / xf86drmRandom.c into libdrm.a and
# stages the UAPI + public headers under a cached prefix. We copy both
# into the sysroot so `-ldrm` resolves and the headers are visible at
# $SYSROOT/include/drm/ and $SYSROOT/include/libdrm/. Copy, not
# symlink: scripts/test-graphics-pkgconfig.sh proves a copied sysroot
# still resolves its graphics flags, and a link into the resolver
# cache would leave that copy dangling.

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ARCH="wasm32-kandelo"
STAGED_SYSROOT=""
LIBDRM_PREFIX=""
while [ $# -gt 0 ]; do
    case "$1" in
        --arch)
            [ $# -ge 2 ] || { echo "Error: --arch requires a value" >&2; exit 1; }
            ARCH="$2"; shift 2 ;;
        --stage)
            [ $# -ge 3 ] && [ -n "$2" ] && [ -n "$3" ] || {
                echo "Error: --stage requires a private sysroot and a libdrm prefix" >&2
                exit 1
            }
            STAGED_SYSROOT="$2"
            LIBDRM_PREFIX="$3"
            shift 3 ;;
        *) echo "Unknown argument: $1" >&2; exit 1 ;;
    esac
done
case "$ARCH" in
    wasm32-kandelo) TARGET_ARCH=wasm32; SYSROOT="$REPO_ROOT/sysroot" ;;
    wasm64-kandelo) TARGET_ARCH=wasm64; SYSROOT="$REPO_ROOT/sysroot64" ;;
    *) echo "Error: unsupported arch '$ARCH'. Use wasm32-kandelo or wasm64-kandelo." >&2; exit 1 ;;
esac
SYSROOT="${STAGED_SYSROOT:-$SYSROOT}"
GLUE_DIR="$REPO_ROOT/libc/glue"

# shellcheck source=build-step-input-hash.sh
source "$REPO_ROOT/scripts/build-step-input-hash.sh"

# Auto-detect LLVM from the declared environment or ordinary PATH.
find_llvm_bin() {
    if [ -n "${LLVM_BIN:-}" ]; then echo "$LLVM_BIN"; return; fi
    for v in 21 20 19 18 17 16 15; do
        if [ -x "/usr/bin/clang-$v" ]; then echo "/usr/bin"; return; fi
    done
    if command -v clang >/dev/null 2>&1; then echo "$(dirname "$(command -v clang)")"; return; fi
    echo "Error: LLVM/clang not found. Set LLVM_BIN or install LLVM." >&2
    exit 1
}

LLVM_BIN="$(find_llvm_bin)"
CC="$LLVM_BIN/clang"
AR="$LLVM_BIN/llvm-ar"

if [ ! -f "$SYSROOT/include/gbm.h" ]; then
    echo "Error: gbm.h missing from $SYSROOT/include." >&2
    echo "Run scripts/build-musl.sh first (installs overlay headers)." >&2
    exit 1
fi

OUT_DIR="$SYSROOT/lib"
PC_DIR="$OUT_DIR/pkgconfig"
STAMP="$SYSROOT/.kandelo-dri-stubs.input-hash"

# A sysroot outlives the tree that produced it. `xtask bootstrap sysroot`
# only rebuilds musl when sysroot/lib/libc.a is missing, so a worktree
# provisioned before these sources changed keeps whatever libdrm.a /
# libgbm.a it was first given — and every program that links `-ldrm`
# or `-lgbm` afterwards silently picks up the older entry-point set.
# Before ABI 46 the SDK linked executables with `-Wl,--allow-undefined`,
# so missing entry points did not fail the link: they became `env.*`
# imports the host resolved to a throwing stub, and the program died
# mid-run on the first call (that is how the shipped SDL2 demo ended up
# calling `env.drmAuthMagic`). Links now fail instead, but a stale archive
# would still break every program linking it, so keep the digest check.
#
# Record the digest of the sources these archives are built from, so
# bootstrap can call this script on every sysroot resync and it costs
# nothing when the archives already match the tree.
if [ -z "$STAGED_SYSROOT" ]; then
    ABI_VERSION="$(sed -nE 's/^pub const ABI_VERSION: u32 = ([0-9]+);$/\1/p' \
        "$REPO_ROOT/crates/program-abi/src/lib.rs")"
    if [ -z "$ABI_VERSION" ]; then
        echo "Error: could not read ABI_VERSION from crates/program-abi/src/lib.rs" >&2
        exit 1
    fi
    DRI_INPUT_HASH="$(repo_input_hash "$REPO_ROOT" \
        scripts/build-dri-stubs.sh \
        scripts/write-graphics-pkgconfig.sh \
        scripts/build-step-input-hash.sh \
        "literal:ARCH=$ARCH" \
        packages/registry/libdrm \
        libc/glue \
        libc/musl-overlay/include \
        "literal:ABI_VERSION=$ABI_VERSION")"

    if [ "${KANDELO_BOOTSTRAP_FORCE_REBUILD:-0}" != "1" ] &&
       [ -f "$OUT_DIR/libgbm.a" ] &&
       [ -d "$SYSROOT/include/drm" ] &&
       [ -d "$SYSROOT/include/libdrm" ] &&
       [ -f "$PC_DIR/libdrm.pc" ] &&
       [ -f "$PC_DIR/gbm.pc" ] &&
       build_step_is_current "$OUT_DIR/libdrm.a" "$STAMP" "$DRI_INPUT_HASH"; then
        echo "==> sysroot DRI libraries up to date ($DRI_INPUT_HASH)"
        exit 0
    fi
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$OUT_DIR" "$PC_DIR"

if [ -z "$STAGED_SYSROOT" ]; then
    echo "Resolving libdrm (upstream KMS subset)..."
    HOST_TRIPLE="$(rustc -vV | awk '/^host/ {print $2}')"
    (cd "$REPO_ROOT" && cargo run -p xtask --target "$HOST_TRIPLE" --quiet -- build-deps resolve libdrm --arch "$TARGET_ARCH" >/dev/null)
    LIBDRM_PREFIX="$(cd "$REPO_ROOT" && cargo run -p xtask --target "$HOST_TRIPLE" --quiet -- build-deps path libdrm --arch "$TARGET_ARCH")"
fi
if [ ! -f "$LIBDRM_PREFIX/lib/libdrm.a" ]; then
    echo "Error: resolved libdrm archive missing: $LIBDRM_PREFIX/lib/libdrm.a" >&2
    exit 1
fi
rm -rf "$OUT_DIR/libdrm.a" "$SYSROOT/include/drm" "$SYSROOT/include/libdrm"
cp "$LIBDRM_PREFIX/lib/libdrm.a" "$OUT_DIR/libdrm.a"
cp -R "$LIBDRM_PREFIX/include/drm"    "$SYSROOT/include/drm"
cp -R "$LIBDRM_PREFIX/include/libdrm" "$SYSROOT/include/libdrm"

CFLAGS=(
    --target="$TARGET_ARCH-unknown-unknown"
    --sysroot="$SYSROOT"
    -I"$GLUE_DIR"
    -I"$SYSROOT/include/libdrm"
    -I"$SYSROOT/include/drm"
    -nostdlib
    -O2
    -matomics -mbulk-memory
    -fno-trapping-math
    # SDL and wlroots link this into shared libraries of their own.
    -fPIC
)

echo "Building libgbm.a (libgbm_stub.c)..."
"$CC" "${CFLAGS[@]}" -c "$GLUE_DIR/libgbm_stub.c" -o "$TMP/libgbm_stub.o"
"$AR" rcs "$OUT_DIR/libgbm.a" "$TMP/libgbm_stub.o"

echo "DRI libraries installed:"
ls -la "$OUT_DIR/libdrm.a" "$OUT_DIR/libgbm.a"

bash "$REPO_ROOT/scripts/write-graphics-pkgconfig.sh" dri "$PC_DIR"

if [ -z "$STAGED_SYSROOT" ]; then
    write_build_stamp "$STAMP" "$DRI_INPUT_HASH"
fi
