#!/usr/bin/env bash
# Ship the `xprop` package's upstream manual page as xprop-docs.zip, a lazy
# archive mounted at /usr/. Upstream fills in the version, sections and
# directories with sed; this does the same.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/install-package-man-pages.sh"
kandelo_man_pages_stage_source "$HERE"
SRC="$KANDELO_MAN_PAGES_SOURCE"
VERSION="$WASM_POSIX_DEP_VERSION"

PAGES="$SRC/kandelo-man"
mkdir -p "$PAGES"
kandelo_man_pages_substitute "$SRC/man/xprop.man" "$PAGES/xprop.1" \
    "__vendorversion__=\"xprop $VERSION\" \"X Version 11\"" \
    __appmansuffix__=1 \
    __miscmansuffix__=7

install_package_man_pages xprop-docs "$PAGES" xprop.1
