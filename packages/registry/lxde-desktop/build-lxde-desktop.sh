#!/usr/bin/env bash
# The parts of an LXDE system that no upstream project ships, because each
# distribution writes or generates them: how X starts, the font rules, and the
# databases that installing a package brings up to date.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
source "$REPO_ROOT/scripts/upstream-program.sh"
PKG_NAME=lxde-desktop
PKG_STAGE="$KANDELO_PACKAGE_WORK_DIR/stage"
INSTALLED="$KANDELO_PACKAGE_WORK_DIR/installed"
rm -rf "$PKG_STAGE" "$INSTALLED"
mkdir -p "$PKG_STAGE" "$INSTALLED"
if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
fi

cp -R "$SCRIPT_DIR/files/." "$PKG_STAGE/"
chmod 755 "$PKG_STAGE"/etc/X11/xinit/{xinitrc,xserverrc}

# The databases cover the data of every package this one depends on.
for variable in ${!WASM_POSIX_DEP_@}; do
    [[ "$variable" == *_DIR && -d "${!variable}" ]] || continue
    find "${!variable}" -maxdepth 1 -name '*.zip' \
        -exec python3 -m zipfile -e {} "$INSTALLED" \;
done

# /usr/share/mime: what kind of file a name or its first bytes say it is. The
# source packages are already in the archives they came from.
update-mime-database "$INSTALLED/usr/share/mime"
rm -r "$INSTALLED/usr/share/mime/packages"
mkdir -p "$PKG_STAGE/usr/share/applications"
cp -R "$INSTALLED/usr/share/mime" "$PKG_STAGE/usr/share/mime"

# mimeinfo.cache: which programs open each kind.
update-desktop-database "$INSTALLED/usr/share/applications"
cp "$INSTALLED/usr/share/applications/mimeinfo.cache" "$PKG_STAGE/usr/share/applications/"

# The settings GTK keeps with GSettings. Its file and color dialogs end the
# program if their schemas are missing.
SCHEMAS="$PKG_STAGE/usr/share/glib-2.0/schemas"
mkdir -p "$SCHEMAS"
cp "$WASM_POSIX_DEP_GTK3_DIR"/share/glib-2.0/schemas/*.xml "$SCHEMAS/"
glib-compile-schemas --strict "$SCHEMAS"

kandelo_upstream_data lxde-desktop.zip
