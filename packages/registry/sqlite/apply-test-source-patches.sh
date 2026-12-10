#!/usr/bin/env bash
# Apply the test-script changes shared by the SQLite guest image and runners.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"

if [ "$#" -ne 1 ]; then
    echo "Usage: apply-test-source-patches.sh SQLITE_FULL_SOURCE" >&2
    exit 2
fi

SQLITE_FULL="$(realpath -- "$1")"
PATCH_DIR="$SCRIPT_DIR/patches"
echo "==> Applying SQLite testfixture patches..."
for patch_file in "$PATCH_DIR"/*.patch; do
    [ -f "$patch_file" ] || continue
    patch_name="$(basename "$patch_file")"
    if [ "$patch_name" = "0007-testfixture-recover-command-lifetime.patch" ]; then
        continue
    fi
    if kandelo_package_git_apply_patch "$SQLITE_FULL" "$patch_file" check \
        >/dev/null 2>&1; then
        echo "  Applying $patch_name..."
        kandelo_package_git_apply_patch "$SQLITE_FULL" "$patch_file"
    elif (cd "$SQLITE_FULL" && \
        GIT_CEILING_DIRECTORIES="$(dirname "$SQLITE_FULL")" \
        git apply --reverse --check "$patch_file") >/dev/null 2>&1; then
        echo "  $patch_name already applied"
    else
        echo "ERROR: $patch_name does not apply cleanly" >&2
        exit 1
    fi
done
