#!/usr/bin/env bash
# Package-system build wrapper for the canonical base rootfs image.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"

if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    require_resolver_root() {
        local env_name="$1" value="$2"
        case "$value" in
            /*) ;;
            *)
                echo "ERROR: $env_name must be an absolute path" >&2
                exit 2
                ;;
        esac
        if [ ! -d "$value" ] || [ -L "$value" ]; then
            echo "ERROR: $env_name must name a real directory: $value" >&2
            exit 2
        fi
    }

    require_resolver_root WASM_POSIX_DEP_OUT_DIR "$WASM_POSIX_DEP_OUT_DIR"
    require_resolver_root \
        WASM_POSIX_DEP_WORK_DIR \
        "${WASM_POSIX_DEP_WORK_DIR:-}"

    repo_real="$(cd "$REPO_ROOT" && pwd -P)"
    out_real="$(cd "$WASM_POSIX_DEP_OUT_DIR" && pwd -P)"
    work_real="$(cd "$WASM_POSIX_DEP_WORK_DIR" && pwd -P)"
    validate_checkout_root() {
        local label="$1" root="$2"
        local cache_base="${WASM_POSIX_SOURCE_ONLY_CACHE_ROOT:-}"
        local compiled_cache="${WASM_POSIX_BINARY_CACHE_ROOT:-}"
        case "$root/" in
            "$repo_real/"*) ;;
            *) return 0 ;;
        esac
        # 2026-11-28: A fresh local build allocates both private recipe roots
        # inside its compiled cache. Admit that tree under .scratch so source
        # inputs stay read-only and the resolver can build without a shared cache.
        case "$cache_base/" in
            "$repo_real/.scratch/"?*)
                if [ "${WASM_POSIX_RESOLUTION_POLICY:-}" = source-only-v1 ] &&
                   [ "$compiled_cache" = "$cache_base/source-only-v1/compiled" ] &&
                   [ -d "$compiled_cache" ] &&
                   [ "$(cd "$compiled_cache" && pwd -P)" = "$compiled_cache" ] &&
                   [[ "$out_real/" == "$compiled_cache/"?* && "$work_real/" == "$compiled_cache/"?* ]]; then
                    return 0
                fi
                ;;
        esac
        echo "ERROR: resolver $label root must be outside the source checkout or in its isolated SourceOnly cache" >&2
        return 2
    }
    validate_checkout_root output "$out_real"
    validate_checkout_root work "$work_real"
    case "$out_real/" in
        "$work_real/"*)
            echo "ERROR: resolver output root must not be nested under its work root" >&2
            exit 2
            ;;
    esac
    case "$work_real/" in
        "$out_real/"*)
            echo "ERROR: resolver work root must not be nested under its output root" >&2
            exit 2
            ;;
    esac

    VFS="$out_real/rootfs.kandelo-disk"
    ROOTFS_OUT="$VFS" \
        ROOTFS_PACKAGE_MANIFEST="$work_real/rootfs-packages.kandelo-manifest" \
        ROOTFS_BINARIES_DIR="$work_real/rootfs-binaries" \
        ROOTFS_SKIP_PACKAGE_RESOLVE=1 \
        ROOTFS_STAGE_RESOLVER_BINARIES=1 \
        ROOTFS_SEALED_BUILD=1 \
        bash "$REPO_ROOT/scripts/build-rootfs.sh"
else
    bash "$REPO_ROOT/scripts/build-rootfs.sh"
    VFS="$REPO_ROOT/host/wasm/rootfs.kandelo-disk"
    [ -f "$VFS" ] || { echo "ERROR: $VFS not produced by builder" >&2; exit 1; }

    source "$REPO_ROOT/scripts/install-local-binary.sh"
    install_local_binary rootfs "$VFS"

    mkdir -p "$REPO_ROOT/local-binaries"
    cp "$VFS" "$REPO_ROOT/local-binaries/rootfs.kandelo-disk"
    echo "  installed $REPO_ROOT/local-binaries/rootfs.kandelo-disk"
fi

[ -f "$VFS" ] && [ ! -L "$VFS" ] || {
    echo "ERROR: exact rootfs.kandelo-disk was not produced: $VFS" >&2
    exit 1
}
