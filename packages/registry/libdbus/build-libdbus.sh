#!/usr/bin/env bash
# Build libdbus 1.14.10 for Kandelo through the package resolver.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/upstream-package.sh"

kandelo_upstream_begin
# Kandelo has path AF_UNIX sockets and SO_PEERCRED. The options match the dbus
# package, so both agree on where the session bus is. configure requires Expat
# for the daemon, which this recipe does not build.
kandelo_upstream_configure \
    ac_cv_have_abstract_sockets=no \
    --with-session-socket-dir=/tmp --runstatedir=/run \
    --disable-systemd --disable-selinux --disable-apparmor --disable-libaudit \
    --disable-launchd --disable-kqueue --disable-inotify \
    --disable-traditional-activation --disable-tests --disable-installed-tests \
    --disable-doxygen-docs --disable-xml-docs --disable-ducktype-docs \
    --disable-user-session --without-x
kandelo_upstream_make SUBDIRS=dbus
# Informational, and only true in the guest: `prefix` follows the file.
sed -i.orig '/^original_prefix=/d' "$PKG_BUILD/dbus-1.pc"
kandelo_upstream_install_library SUBDIRS=dbus
