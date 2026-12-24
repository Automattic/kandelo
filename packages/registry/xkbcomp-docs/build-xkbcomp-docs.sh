#!/usr/bin/env bash
# Ship the `xkbcomp` package's upstream manual page as xkbcomp-docs.zip, a lazy
# archive mounted at /usr/.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/install-package-man-pages.sh"
kandelo_man_pages_stage_source "$HERE"
SRC="$KANDELO_MAN_PAGES_SOURCE"

# The page is a template: upstream's meson build fills in these names.
PAGES="$SRC/kandelo-man"
mkdir -p "$PAGES"
kandelo_man_pages_substitute "$SRC/man/xkbcomp.man" "$PAGES/xkbcomp.1" \
    "@xorgversion@=\"xkbcomp $WASM_POSIX_DEP_VERSION\" \"X Version 11\"" \
    @miscmansuffix@=7 \
    @xkbconfigroot@=/usr/share/X11/xkb

install_package_man_pages xkbcomp-docs "$PAGES" xkbcomp.1
