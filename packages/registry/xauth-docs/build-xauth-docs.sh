#!/usr/bin/env bash
# Ship the `xauth` package's upstream manual page as xauth-docs.zip, a lazy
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
kandelo_man_pages_substitute "$SRC/man/xauth.man" "$PAGES/xauth.1" \
    "__xorgversion__=\"xauth $VERSION\" \"X Version 11\"" \
    __appmansuffix__=1 \
    __libmansuffix__=3 \
    __miscmansuffix__=7

install_package_man_pages xauth-docs "$PAGES" xauth.1
