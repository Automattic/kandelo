#!/usr/bin/env bash
# Ship the `xinit` package's upstream manual pages as xinit-docs.zip, a lazy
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

# The server and directories build-xinit.sh configures.
PAGES="$SRC/kandelo-man"
mkdir -p "$PAGES"
kandelo_man_pages_substitute "$SRC/man/xinit.man" "$PAGES/xinit.1" \
    "__xorgversion__=\"xinit $VERSION\" \"X Version 11\"" \
    __appmansuffix__=1 __miscmansuffix__=7 \
    __bindir__=/usr/bin __configdir__=/etc/X11/xinit \
    __XSERVERNAME__=Xorg '__XCONFIGFILEMAN__=xorg.conf (5)'
kandelo_man_pages_substitute "$SRC/man/startx.man" "$PAGES/startx.1" \
    "__xorgversion__=\"xinit $VERSION\" \"X Version 11\"" \
    __appmansuffix__=1 __miscmansuffix__=7 \
    __xinitdir__=/etc/X11/xinit \
    __XSERVERNAME__=Xorg '__XCONFIGFILEMAN__=xorg.conf (5)'

install_package_man_pages xinit-docs "$PAGES" xinit.1 startx.1
