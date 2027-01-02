#!/usr/bin/env bash
# Build OpenSSL static libraries with stable guest paths and exact outputs.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
source "$REPO_ROOT/sdk/activate.sh"
OPENSSL_VERSION="$WASM_POSIX_DEP_VERSION"
WORK_DIR="$(kandelo_package_make_work_dir openssl)"
trap 'rm -rf "$WORK_DIR"' EXIT
SRC_DIR="$WORK_DIR/source"
STAGE_DIR="$WORK_DIR/stage"

# shellcheck source=/dev/null

INSTALL_DIR="${WASM_POSIX_DEP_OUT_DIR:-$SCRIPT_DIR/openssl-install}"
SOURCE_URL="$WASM_POSIX_DEP_SOURCE_URL"
SOURCE_SHA256="$WASM_POSIX_DEP_SOURCE_SHA256"
TARGET_ARCH="${WASM_POSIX_DEP_TARGET_ARCH:-wasm32}"

case "$TARGET_ARCH" in
    wasm32)
        SDK_TARGET=wasm32posix
        CONFIGURE_TARGET=linux-generic32
        SYSROOT="${WASM_POSIX_SYSROOT:-$REPO_ROOT/sysroot}"
        ;;
    wasm64)
        SDK_TARGET=wasm64posix
        CONFIGURE_TARGET=linux-generic64
        SYSROOT="${WASM_POSIX_SYSROOT:-$REPO_ROOT/sysroot64}"
        ;;
    *)
        echo "ERROR: OpenSSL supports wasm32 and wasm64, got $TARGET_ARCH" >&2
        exit 1
        ;;
esac
export WASM_POSIX_SYSROOT="$SYSROOT"

CC="$SDK_TARGET-cc"
AR="$SDK_TARGET-ar"
RANLIB="$SDK_TARGET-ranlib"
for tool in "$CC" "$AR" "$RANLIB"; do
    command -v "$tool" >/dev/null || {
        echo "ERROR: $tool not found after sourcing sdk/activate.sh" >&2
        exit 1
    }
done

kandelo_package_stage_primary_source openssl "$SRC_DIR" "$WORK_DIR"

cd "$SRC_DIR"
echo "==> Configuring OpenSSL for $TARGET_ARCH..."
# no-secure-memory: the secure heap (crypto/mem_sec.c) brackets its arena
# with PROT_NONE guard pages, which WebAssembly memory cannot enforce, and
# would link mprotect() into every consumer of libcrypto. Without it,
# CRYPTO_secure_malloc_init() reports the secure heap unavailable (0) and
# OPENSSL_secure_malloc() is ordinary heap memory, as on other platforms
# without one. See README.md.
CC="$CC" AR="$AR" RANLIB="$RANLIB" \
CFLAGS="-O2" \
perl Configure "$CONFIGURE_TARGET" \
    -DHAVE_FORK=0 \
    -DOPENSSL_NO_AFALGENG=1 \
    -DOPENSSL_NO_UI_CONSOLE=1 \
    -DNO_SYSLOG=1 \
    no-asm \
    no-threads \
    no-dso \
    no-shared \
    no-async \
    no-engine \
    no-afalgeng \
    no-ui-console \
    no-tests \
    no-apps \
    no-posix-io \
    no-secure-memory \
    --prefix=/usr \
    --openssldir=/etc/ssl \
    --libdir=lib

# linux-generic targets assume a native compiler driver. Keep their integer
# model but remove host-only compiler switches and any cross prefix.
sed -i.bak \
    -e 's/^CROSS_COMPILE=.*/CROSS_COMPILE=/' \
    -e 's/ -m32 / /g' \
    -e 's/ -m32$//' \
    -e 's/ -m64 / /g' \
    -e 's/ -m64$//' \
    Makefile
rm -f Makefile.bak

echo "==> Building OpenSSL..."
# Generate the templated headers (opensslv.h, the STACK_OF/version macros,
# etc.) as a separate barrier before the parallel library build. OpenSSL's
# Makefile does not fully order generated headers ahead of object
# compilation under -j, so folding build_generated into the parallel lib
# targets lets a .c compile before its headers exist -- the macros then fail
# to expand and openssl/macros.h trips "OPENSSL_API_COMPAT expresses an
# impossible API compatibility level" (with implicit-int cascades). Running
# build_generated first makes the headers exist before any object compiles.
JOBS="$(nproc 2>/dev/null || sysctl -n hw.ncpu)"
make -j"$JOBS" build_generated
make -j"$JOBS" libssl.a libcrypto.a

echo "==> Staging OpenSSL development files..."
make install_dev DESTDIR="$STAGE_DIR"
mkdir -p "$INSTALL_DIR/lib/pkgconfig" "$INSTALL_DIR/include"
cp "$STAGE_DIR/usr/lib/libssl.a" "$INSTALL_DIR/lib/"
cp "$STAGE_DIR/usr/lib/libcrypto.a" "$INSTALL_DIR/lib/"
cp -R "$STAGE_DIR/usr/include/openssl" "$INSTALL_DIR/include/"

cat > "$INSTALL_DIR/lib/pkgconfig/libcrypto.pc" <<PCEOF
prefix=\${pcfiledir}/../..
exec_prefix=\${prefix}
libdir=\${exec_prefix}/lib
includedir=\${prefix}/include

Name: OpenSSL-libcrypto
Description: OpenSSL cryptography library
Version: $OPENSSL_VERSION
Libs: -L\${libdir} -lcrypto
Cflags: -I\${includedir}
PCEOF

cat > "$INSTALL_DIR/lib/pkgconfig/libssl.pc" <<PCEOF
prefix=\${pcfiledir}/../..
exec_prefix=\${prefix}
libdir=\${exec_prefix}/lib
includedir=\${prefix}/include

Name: OpenSSL-libssl
Description: Secure Sockets Layer and cryptography libraries
Version: $OPENSSL_VERSION
Requires.private: libcrypto
Libs: -L\${libdir} -lssl
Cflags: -I\${includedir}
PCEOF

cat > "$INSTALL_DIR/lib/pkgconfig/openssl.pc" <<PCEOF
prefix=\${pcfiledir}/../..
exec_prefix=\${prefix}
libdir=\${exec_prefix}/lib
includedir=\${prefix}/include

Name: OpenSSL
Description: Secure Sockets Layer and cryptography libraries and tools
Version: $OPENSSL_VERSION
Requires: libssl libcrypto
PCEOF

test -f "$INSTALL_DIR/lib/libssl.a"
test -f "$INSTALL_DIR/lib/libcrypto.a"
echo "==> OpenSSL build complete!"
ls -lh "$INSTALL_DIR/lib/libssl.a" "$INSTALL_DIR/lib/libcrypto.a"
