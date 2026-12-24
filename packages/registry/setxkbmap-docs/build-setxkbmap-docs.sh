#!/usr/bin/env bash
# Ship the `setxkbmap` package's upstream manual page as setxkbmap-docs.zip, a lazy
# archive mounted at /usr/. Upstream fills in the version, sections and
# directories with sed; this does the same.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/install-package-man-pages.sh"
kandelo_man_pages_stage_source "$HERE"
SRC="$KANDELO_MAN_PAGES_SOURCE"

PAGES="$SRC/kandelo-man"
mkdir -p "$PAGES"
kandelo_man_pages_substitute "$SRC/man/setxkbmap.man" "$PAGES/setxkbmap.1" \
    __xkbconfigroot__=/usr/share/X11/xkb

install_package_man_pages setxkbmap-docs "$PAGES" setxkbmap.1
