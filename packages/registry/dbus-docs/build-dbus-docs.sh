#!/usr/bin/env bash
# Ship the `dbus` package's manual pages for the commands the image
# installs as dbus-docs.zip, a lazy archive mounted at /usr/.
#
# Upstream writes its pages in DocBook. configure fills in the templates
# (doc/dbus-daemon.1.xml.in and the others) and doc/Makefile.am runs
# `xmlto man` over the results. This does the same, with the directories build-dbus.sh
# configures dbus with and the dev shell's xmlto, DocBook XSL and DocBook
# DTD (the pages use the DTD's entities). The pages have no date of their
# own, so the release-date.xsl layer dates them with the release date instead of
# the build clock.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
# shellcheck source=/dev/null
source "$REPO_ROOT/scripts/install-package-man-pages.sh"
kandelo_man_pages_stage_source "$HERE"
SRC="$KANDELO_MAN_PAGES_SOURCE"
WORK="$KANDELO_PACKAGE_WORK_DIR"
VERSION="$WASM_POSIX_DEP_VERSION"
DATE="$(kandelo_man_pages_release_date "$VERSION" 1.14.10=2023-09-01)"

# The pages state these directories; fail if dbus stops being configured
# with them.
DBUS_BUILD="$REPO_ROOT/packages/registry/dbus/build-dbus.sh"
for flag in --prefix=/usr --sysconfdir=/etc; do
    grep -qE "^[[:space:]]+$flag \\\\\$" "$DBUS_BUILD" || {
        echo "build-dbus-docs: build-dbus.sh no longer configures $flag" >&2
        exit 1
    }
done

OUT="$SRC/kandelo-man"
mkdir -p "$OUT"
# configure's values: EXPANDED_DATADIR is $prefix/share.
kandelo_man_pages_substitute "$SRC/doc/dbus-daemon.1.xml.in" "$OUT/dbus-daemon.1.xml" \
    "@DBUS_VERSION@=$VERSION" \
    @EXPANDED_DATADIR@=/usr/share \
    @EXPANDED_SYSCONFDIR@=/etc
for page in dbus-send dbus-monitor dbus-run-session; do
    kandelo_man_pages_substitute "$SRC/doc/$page.1.xml.in" "$OUT/$page.1.xml" \
        "@DBUS_VERSION@=$VERSION"
done
(
    cd "$OUT"
    for page in *.1.xml; do
        xmlto -m "$HERE/release-date.xsl" \
            --stringparam "kandelo.release.date=$DATE" man "$page"
    done
)

install_package_man_pages dbus-docs "$SRC" kandelo-man/dbus-daemon.1 \
    kandelo-man/dbus-send.1 kandelo-man/dbus-monitor.1 kandelo-man/dbus-run-session.1
