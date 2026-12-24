#!/usr/bin/env bash
# Ship the `xorg-server` package's upstream manual pages as
# xorg-server-docs.zip, a lazy archive mounted at /usr/: the server, its
# configuration files and the display driver the package installs. Upstream's
# build fills in their templates; this does the same.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/install-package-man-pages.sh"
kandelo_man_pages_stage_source "$HERE"
SRC="$KANDELO_MAN_PAGES_SOURCE"
VERSION="$WASM_POSIX_DEP_VERSION"

# meson.build's values, with the directories kandelo_upstream_meson and
# build-xorg-server.sh configure.
FONT_PATH=
for dir in misc TTF OTF Type1 100dpi 75dpi; do
    FONT_PATH="$FONT_PATH${FONT_PATH:+,\\:}/usr/share/fonts/X11/$dir"
done
VALUES=(
    "@vendorversion@=\"xorg-server $VERSION\" \"X Version 11\""
    "@xorgversion@=\"xorg-server $VERSION\" \"X Version 11\""
    @xservername@=Xorg @xconfigfile@=xorg.conf @xconfigdir@=xorg.conf.d
    @appmansuffix@=1 @libmansuffix@=3 @drivermansuffix@=4 @filemansuffix@=5
    @miscmansuffix@=7 @adminmansuffix@=8
    @projectroot@=/usr @datadir@=/usr/share @mandir@=/usr/share/man
    @sysconfdir@=/etc @logdir@=/var/log @modulepath@=lib/xorg/modules
    @xkbdir@=/usr/share/X11/xkb "@default_font_path@=$FONT_PATH"
)
PAGES="$SRC/kandelo-man"
mkdir -p "$PAGES"
# Each page uses some of the values.
page() { # <template> <page>
    local value used=()
    for value in "${VALUES[@]}"; do
        if grep -qF "${value%%=*}" "$SRC/$1"; then used+=("$value"); fi
    done
    kandelo_man_pages_substitute "$SRC/$1" "$PAGES/$2" "${used[@]}"
    if grep -E '@[A-Za-z_]+@' "$PAGES/$2"; then
        echo "build-xorg-server-docs: $2 still has a placeholder" >&2
        return 1
    fi
}
page man/Xserver.man Xserver.1
page hw/xfree86/man/Xorg.man Xorg.1
page hw/xfree86/man/xorg.conf.man xorg.conf.5
page hw/xfree86/man/xorg.conf.d.man xorg.conf.d.5
page hw/xfree86/drivers/modesetting/modesetting.man modesetting.4

install_package_man_pages xorg-server-docs "$PAGES" \
    Xserver.1 Xorg.1 xorg.conf.5 xorg.conf.d.5 modesetting.4
