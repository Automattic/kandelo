#!/usr/bin/env bash
# Ship the `xdg-utils` package's upstream manual pages as
# xdg-utils-docs.zip, a lazy archive mounted at /usr/: one page for each
# command the package installs.
#
# Upstream writes its pages in DocBook and scripts/Makefile.in runs
# `xmlto man` over them. This does the same with the dev shell's xmlto and
# DocBook XSL. The pages name the DocBook 4.1.2 DTD, which the dev shell
# does not carry, and use none of its entities, so xmlto does not validate
# them. They have no date of their own, so dbus-docs' release-date.xsl
# layer dates them with the release date instead of the build clock.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/install-package-man-pages.sh"
kandelo_man_pages_stage_source "$HERE"
SRC="$KANDELO_MAN_PAGES_SOURCE"
DATE="$(kandelo_man_pages_release_date "$WASM_POSIX_DEP_VERSION" 1.2.1=2024-02-06)"

COMMANDS=(xdg-desktop-icon xdg-desktop-menu xdg-email xdg-icon-resource
    xdg-mime xdg-open xdg-screensaver xdg-settings)
PAGES=()
for command in "${COMMANDS[@]}"; do
    (
        cd "$SRC/scripts/man"
        xmlto --skip-validation -m "$REPO_ROOT/packages/registry/dbus-docs/release-date.xsl" \
            --stringparam "kandelo.release.date=$DATE" man "../desc/$command.xml"
    )
    PAGES+=("scripts/man/$command.1")
done

install_package_man_pages xdg-utils-docs "$SRC" "${PAGES[@]}"
