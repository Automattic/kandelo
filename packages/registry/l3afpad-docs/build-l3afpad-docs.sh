#!/usr/bin/env bash
# Ship a manual page for l3afpad, the text editor of the LXDE desktop, as
# l3afpad-docs.zip, a lazy archive mounted at /usr/.
#
# The program has no upstream manual page, so this is the third tier of
# docs/porting-guide.md "Shipping man pages": the native build guest runs
# it inside Kandelo for --help and --version, and help2man lays out
# exactly what it printed. The page is dated with the release date of the
# source the program is built from.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$HERE" wasm32
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/install-package-man-pages.sh"
WORK="$KANDELO_PACKAGE_WORK_DIR"
# The resolver passes the package version; a direct run reads the manifest.
VERSION="${WASM_POSIX_DEP_VERSION:-$(python3 -I -c 'import sys, tomllib; print(tomllib.load(open(sys.argv[1], "rb"))["version"])' "$HERE/package.toml")}"
DATE="$(kandelo_man_pages_release_date "$VERSION" 0.8.18.1.11=2015-07-05)"

CAP="$WORK/help-capture"
kandelo_man_pages_capture_native_program l3afpad l3afpad \
    "${WASM_POSIX_DEP_L3AFPAD_DIR:?}/l3afpad.wasm" "$CAP"

PAGES="$WORK/pages"
rm -rf "$PAGES"
SOURCE_DATE_EPOCH="$(kandelo_man_pages_date_epoch "$DATE")" \
    kandelo_man_pages_help2man "$CAP" l3afpad "$PAGES/l3afpad.1" --source="L3afpad $VERSION"
install_package_man_pages l3afpad-docs "$PAGES" l3afpad.1
