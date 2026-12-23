#!/usr/bin/env bash
# Build gnutls 3.8.14 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# Left out: smart cards (p11-kit), TPM chips and compressed certificates,
# which need libraries or devices Kandelo does not have, and international
# domain names. Upstream carries its own copy of the Unicode functions.
# The header for tracing with an outside auditor (off by default) labels
# events with the caller's return address, which WebAssembly does not have.
# This is its own value for "no label".
PKG_CPPFLAGS="-DCRAU_AUTO_CONTEXT=CRAU_ORPHANED_CONTEXT"
kandelo_upstream_configure \
    --with-included-unistring --without-p11-kit --without-idn \
    --without-tpm --without-tpm2 \
    --without-zlib --without-brotli --without-zstd \
    --disable-hardware-acceleration \
    --disable-tools --disable-cxx --disable-libdane \
    --disable-doc --disable-tests --disable-nls \
    --with-default-trust-store-file=/etc/ssl/certs/ca-certificates.crt
kandelo_upstream_make
kandelo_upstream_install_library
