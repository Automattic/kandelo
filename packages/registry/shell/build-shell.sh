#!/usr/bin/env bash
# Canonical package-system recipe for the browser shell. Every program and
# archive comes from a declared resolver dependency; this wrapper performs no
# package lookup, binary fallback, or network access.
#
# `--selection <file>` composes a PARTIAL shell instead: the rootfs base plus
# only the packages the file lists (`./run.sh partial`, see
# docs/package-management.md "Partial images"). The recipe then requires
# exactly the dependencies its selection names; the canonical shell (no
# selection) requires every dependency in its contract, as before.
#
# `--with-package <name>` (repeatable) composes the canonical shell plus the
# named optional packages (packages/registry/shell/optional-packages.json).
# Only the recipe `xtask local-build --with-package` generates passes it; the
# canonical recipe never does.
set -euo pipefail

usage() {
    echo "build-shell: usage: build-shell.sh [--selection <selection.json> | --with-package <name>...]" >&2
    exit 2
}
SELECTION_FILE=""
OPTIONAL_PACKAGES=()
while [ "$#" -gt 0 ]; do
    [ "$#" -ge 2 ] || usage
    case "$1" in
        --selection)
            [ -z "$SELECTION_FILE" ] || usage
            SELECTION_FILE="$2" ;;
        --with-package)
            [[ "$2" =~ ^[a-z0-9][a-z0-9._-]*$ ]] || usage
            OPTIONAL_PACKAGES+=("$2") ;;
        *) usage ;;
    esac
    shift 2
done
[ -z "$SELECTION_FILE" ] || [ "${#OPTIONAL_PACKAGES[@]}" -eq 0 ] || usage

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"

OUT_DIR="${WASM_POSIX_DEP_OUT_DIR:-}"
WORK_DIR="${WASM_POSIX_DEP_WORK_DIR:-}"
ROOTFS_DIR="${WASM_POSIX_DEP_ROOTFS_DIR:-}"
BASH_DIR="${WASM_POSIX_DEP_BASH_DIR:-}"
TARGET_ARCH="${WASM_POSIX_DEP_TARGET_ARCH:-}"
XTASK_BIN="${WASM_POSIX_XTASK_BIN:-}"
DECLARED_TOOL_PATH="${KANDELO_DEV_SHELL_TOOL_PATH:-}"
DEPENDENCY_CONTRACT_READER="$SCRIPT_DIR/source-rootfs-shell-dependency-contract.mjs"

fail() {
    echo "build-shell: $*" >&2
    exit 2
}

require_real_directory() {
    local label="$1"
    local path="$2"
    case "$path" in
        /*) ;;
        *) fail "$label must be an absolute resolver-owned directory: $path" ;;
    esac
    if [[ "/${path#/}/" == *'/../'* || "/${path#/}/" == *'/./'* || \
          "/${path#/}/" == *'//'* ]]; then
        fail "$label must be normalized: $path"
    fi
    if [ ! -d "$path" ] || [ -L "$path" ]; then
        fail "$label must be a real directory: $path"
    fi
}

require_regular_file() {
    local label="$1"
    local path="$2"
    if [ ! -f "$path" ] || [ -L "$path" ]; then
        fail "$label must be a regular non-symlink file: $path"
    fi
}

[ -n "$OUT_DIR" ] || fail "WASM_POSIX_DEP_OUT_DIR is required"
[ -n "$WORK_DIR" ] || fail "WASM_POSIX_DEP_WORK_DIR is required"
[ -n "$ROOTFS_DIR" ] || fail "WASM_POSIX_DEP_ROOTFS_DIR is required"
[ -n "$BASH_DIR" ] || fail "WASM_POSIX_DEP_BASH_DIR is required"
[ "$TARGET_ARCH" = "wasm32" ] ||
    fail "source-rootfs shell composition supports only wasm32"
[ -n "$XTASK_BIN" ] || fail "WASM_POSIX_XTASK_BIN is required"
[ -n "$DECLARED_TOOL_PATH" ] ||
    fail "KANDELO_DEV_SHELL_TOOL_PATH is required; run through scripts/dev-shell.sh"

# WHY: resolver inputs are the whole executable authority. Ambient credentials,
# proxies, and module/package-manager injection could otherwise add an
# undeclared source or network path before the composer starts.
unset GH_TOKEN GITHUB_TOKEN \
    NPM_TOKEN NODE_AUTH_TOKEN NODE_OPTIONS NODE_PATH \
    NPM_CONFIG_USERCONFIG NPM_CONFIG_GLOBALCONFIG NPM_CONFIG_REGISTRY \
    npm_config_userconfig npm_config_globalconfig npm_config_registry \
    ALL_PROXY HTTPS_PROXY HTTP_PROXY NO_PROXY \
    all_proxy https_proxy http_proxy no_proxy

require_regular_file \
    "source-rootfs dependency contract reader" "$DEPENDENCY_CONTRACT_READER"
NODE_BIN="$(PATH="$DECLARED_TOOL_PATH" type -P node || true)"
[ -n "$NODE_BIN" ] || fail "node is not available from KANDELO_DEV_SHELL_TOOL_PATH"
dependency_lines="$(
    PATH="$DECLARED_TOOL_PATH" "$NODE_BIN" "$DEPENDENCY_CONTRACT_READER" \
        --print-resolver-owned
)" || fail "could not read the source-rootfs dependency contract"
EXTENDED_DEPENDENCIES=()
while IFS= read -r dependency; do
    [ -n "$dependency" ] || continue
    EXTENDED_DEPENDENCIES+=("$dependency")
done <<<"$dependency_lines"
[ "${#EXTENDED_DEPENDENCIES[@]}" -gt 0 ] ||
    fail "source-rootfs dependency contract has no resolver-owned dependencies"

# selected NAME: whether this shell carries package NAME.
SELECTED_PACKAGES=""
if [ -n "$SELECTION_FILE" ]; then
    require_regular_file "partial shell selection" "$SELECTION_FILE"
    SELECTION_FILE="$(cd "$(dirname "$SELECTION_FILE")" && pwd -P)/$(basename "$SELECTION_FILE")"
    SELECTED_PACKAGES="$(
        PATH="$DECLARED_TOOL_PATH" "$NODE_BIN" -e '
            const value = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
            if (value.schema !== 1 || !Array.isArray(value.packages)) process.exit(2);
            for (const name of value.packages) {
                if (typeof name !== "string" || !/^[a-z0-9][a-z0-9._-]*$/.test(name)) process.exit(2);
                console.log(name);
            }' "$SELECTION_FILE"
    )" || fail "invalid partial shell selection: $SELECTION_FILE"
fi
selected() {
    [ -z "$SELECTION_FILE" ] && return 0
    printf '%s\n' "$SELECTED_PACKAGES" | grep -qx -- "$1"
}

require_real_directory WASM_POSIX_DEP_OUT_DIR "$OUT_DIR"
require_real_directory WASM_POSIX_DEP_WORK_DIR "$WORK_DIR"
require_real_directory WASM_POSIX_DEP_ROOTFS_DIR "$ROOTFS_DIR"
require_real_directory WASM_POSIX_DEP_BASH_DIR "$BASH_DIR"
for dependency in "${EXTENDED_DEPENDENCIES[@]}" ${OPTIONAL_PACKAGES[@]+"${OPTIONAL_PACKAGES[@]}"}; do
    selected "$dependency" || continue
    dependency_key="$(printf '%s' "$dependency" | tr '[:lower:]-' '[:upper:]_')"
    env_key="WASM_POSIX_DEP_${dependency_key}_DIR"
    dependency_dir="${!env_key:-}"
    [ -n "$dependency_dir" ] || fail "$env_key is required"
    require_real_directory "$env_key" "$dependency_dir"
done

ROOTFS="$ROOTFS_DIR/rootfs.kandelo-disk"
CA_BUNDLE="$WASM_POSIX_DEP_CA_CERTIFICATES_DIR/ca-certificates.zip"
require_regular_file "CA bundle dependency output" "$CA_BUNDLE"
BASH="$BASH_DIR/bash.wasm"
SELECTED_INPUTS=()
if [ -n "$SELECTION_FILE" ]; then
    SELECTED_INPUTS+=(--selection "$SELECTION_FILE")
fi
COMPOSER_INPUTS=(${SELECTED_INPUTS[@]+"${SELECTED_INPUTS[@]}"})
if [ "${#OPTIONAL_PACKAGES[@]}" -gt 0 ]; then
    COMPOSER_INPUTS+=(--optional-packages "$(IFS=,; printf '%s' "${OPTIONAL_PACKAGES[*]}")")
fi
AUDIT="$REPO_ROOT/scripts/check-shell-image.ts"
TSX_LOADER="$REPO_ROOT/node_modules/tsx/dist/loader.mjs"

require_regular_file "rootfs dependency output" "$ROOTFS"
require_regular_file "bash dependency output" "$BASH"
require_regular_file "source-rootfs shell audit" "$AUDIT"
require_regular_file "locked tsx loader" "$TSX_LOADER"

# Every file gets Kandelo's reference date, which the composer uses when no
# date is given (docs/architecture.md, "Kandelo's reference instant").
unset SOURCE_DATE_EPOCH
export TZ=UTC
export LC_ALL=C
export LANG=C

BUILD_DIR="$(mktemp -d "$WORK_DIR/shell.XXXXXX")"
cleanup() {
    rm -rf -- "$BUILD_DIR"
}
trap cleanup EXIT

VFS="$BUILD_DIR/shell.kandelo-disk"
cd "$REPO_ROOT"
"$XTASK_BIN" vfs-image build-shell -o "$VFS" \
    ${COMPOSER_INPUTS[@]+"${COMPOSER_INPUTS[@]}"}

require_regular_file "composed shell VFS" "$VFS"
PATH="$DECLARED_TOOL_PATH" "$NODE_BIN" --import "$TSX_LOADER" "$AUDIT" "$VFS" \
    ${SELECTED_INPUTS[@]+"${SELECTED_INPUTS[@]}"}
if [ -e "$OUT_DIR/shell.kandelo-disk" ] || [ -L "$OUT_DIR/shell.kandelo-disk" ]; then
    fail "resolver output already exists: $OUT_DIR/shell.kandelo-disk"
fi
cp "$VFS" "$OUT_DIR/shell.kandelo-disk"
