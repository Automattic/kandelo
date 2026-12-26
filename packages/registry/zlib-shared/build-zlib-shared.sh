#!/usr/bin/env bash
# Build zlib shared, with the two test programs its Makefile links against it.
# WHY shell: it only runs zlib's configure script and Makefile.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$SCRIPT_DIR"
source "$REPO_ROOT/sdk/activate.sh"
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
WORK_DIR="$(kandelo_package_make_work_dir zlib-shared)"
trap 'rm -rf "$WORK_DIR"' EXIT
SRC_DIR="$WORK_DIR/source"
kandelo_package_stage_primary_source zlib-shared "$SRC_DIR" "$WORK_DIR"
cd "$SRC_DIR"

# Its programs follow the default that the library records.
export CC="wasm32posix-cc -fkandelo-shared-libraries -fkandelo-link-default=shared"
export AR="wasm32posix-ar" RANLIB="wasm32posix-ranlib"
# --uname: configure otherwise asks the build machine. It has no entry for
# Kandelo, so name the library and its symbol list as it does for the BSDs.
LDSHARED="$CC -shared -Wl,-soname,libz.so.1,--version-script,zlib.map" \
    ./configure --uname=Kandelo --prefix=/usr
make -j4 shared

export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary zlib-shared examplesh examplesh.wasm
install_local_binary zlib-shared minigzipsh minigzipsh.wasm
install_local_binary zlib-shared libz.so.1.3.1 libz.so
