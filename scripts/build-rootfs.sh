#!/usr/bin/env bash
set -euo pipefail

rootfs_default_install=""
if [ "$#" -ne 0 ]; then
    if [ "$#" -ne 2 ] || [ "$1" != "--default-install" ]; then
        echo "usage: scripts/build-rootfs.sh [--default-install <lazy|eager>]" >&2
        exit 2
    fi
    case "$2" in
        lazy|eager) rootfs_default_install="$2" ;;
        *)
            echo 'build-rootfs: --default-install must be either "lazy" or "eager"' >&2
            exit 2
            ;;
    esac
fi

# Build the canonical rootfs.kandelo-disk image from the top-level rootfs.kandelo-manifest +
# images/rootfs/ source tree and the package fragment, with `xtask vfs-image`.
# Output defaults to the compressed host/wasm/rootfs.kandelo-disk artifact.
# Set ROOTFS_OUT to select another output path.

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

# shellcheck source=build-step-input-hash.sh
source "$REPO_ROOT/scripts/build-step-input-hash.sh"

OUT="${ROOTFS_OUT:-host/wasm/rootfs.kandelo-disk}"
STAMP="$OUT.input-hash"

# The default Node resolver prefers the engine's published program tree.
# Compose its lazy references from that same tree: ordinary package caches
# can lack the ABI-contract section added when the engine publishes a Wasm
# program, so their byte counts are not interchangeable. Resolver-owned
# builds and callers selecting an explicit artifact map or resolver repository
# keep their inputs.
if [ -z "${ROOTFS_BINARIES_DIR:-}" ] &&
   [ -z "${WASM_POSIX_BINARY_RESOLVER_REPO_ROOT:-}" ] &&
   [ "${ROOTFS_STAGE_RESOLVER_BINARIES:-0}" != "1" ] &&
   [ -f "$REPO_ROOT/local-binaries/source-only-v1/.kandelo/source-only-program-projection-v1.json" ]; then
    ROOTFS_BINARIES_DIR="$REPO_ROOT/local-binaries/source-only-v1"
    ROOTFS_SKIP_PACKAGE_RESOLVE=1
fi

# Resolve the manifest path, source-tree path, and target kernel ABI version
# BEFORE computing the input digest below. All three are overridable via env
# vars (ROOTFS_MANIFEST, ROOTFS_SOURCE_TREE, ROOTFS_ABI_VERSION) that this
# script's own image build (further down) actually consumes, so
# the digest must track the RESOLVED value, not the literal default —
# otherwise a caller that overrides one of these while still writing to the
# default $ROOTFS_OUT would get a false "up to date" skip against a
# rootfs.kandelo-disk built from different inputs.
ROOTFS_MANIFEST_PATH="${ROOTFS_MANIFEST:-rootfs.kandelo-manifest}"
ROOTFS_SOURCE_TREE_PATH="${ROOTFS_SOURCE_TREE:-images/rootfs}"
if [ -n "${ROOTFS_ABI_VERSION:-}" ]; then
    ABI_VERSION="$ROOTFS_ABI_VERSION"
else
    ABI_VERSION="$(sed -nE 's/^pub const ABI_VERSION: u32 = ([0-9]+);$/\1/p' crates/program-abi/src/lib.rs)"
fi
if [ -z "$ABI_VERSION" ]; then
    echo "ERROR: could not read ABI_VERSION from crates/program-abi/src/lib.rs" >&2
    exit 1
fi
case "$ABI_VERSION" in
    *[!0-9]*)
        echo "ERROR: ROOTFS_ABI_VERSION must be a non-negative integer" >&2
        exit 2
        ;;
esac
if [ -n "${ROOTFS_ABI_SNAPSHOT_SHA256:-}" ] &&
   ! printf '%s' "$ROOTFS_ABI_SNAPSHOT_SHA256" | grep -Eq '^[0-9a-f]{64}$'; then
    echo "ERROR: ROOTFS_ABI_SNAPSHOT_SHA256 must be lowercase SHA-256" >&2
    exit 2
fi

# The fragment and its handoff files are read by `xtask vfs-image
# prepare-rootfs`, which takes only exact canonical paths. Resolve a relative
# path against the checkout, as the default is, and canonicalize its
# directory, which may sit behind a symlink such as macOS's /tmp.
canonical_path() {
    local path="$1"
    case "$path" in
        /*) ;;
        *) path="$REPO_ROOT/$path" ;;
    esac
    mkdir -p "$(dirname "$path")"
    printf '%s/%s\n' "$(cd "$(dirname "$path")" && pwd -P)" "$(basename "$path")"
}

PKG_MANIFEST="$(canonical_path "${ROOTFS_PACKAGE_MANIFEST:-target/rootfs-packages.kandelo-manifest}")"
if [ -n "${ROOTFS_ORIGINAL_INPUTS:-}" ]; then
    ROOTFS_ORIGINAL_INPUTS="$(canonical_path "$ROOTFS_ORIGINAL_INPUTS")"
fi
ROOTFS_SAB_SIZE="${ROOTFS_SAB_SIZE:-16777216}"
ROOTFS_MAX_SIZE="${ROOTFS_MAX_SIZE:-536870912}"
ROOTFS_PACKAGES="${ROOTFS_PACKAGES_CONFIG:-images/rootfs/packages.kandelo-manifest}"
ROOTFS_BUILD_REPO_ROOT="${ROOTFS_REPO_ROOT:-$REPO_ROOT}"

case "$ROOTFS_PACKAGES" in
    *.toml)
        echo "build-rootfs: $ROOTFS_PACKAGES: the package list is a .kandelo-manifest fragment; TOML configs are no longer read" >&2
        exit 2
        ;;
esac
prepare_args=()
if [ -n "$rootfs_default_install" ]; then
    prepare_args+=(--default-install "$rootfs_default_install")
fi
if [ -n "${ROOTFS_ORIGINAL_INPUTS:-}" ]; then
    prepare_args+=(--original-inputs "$ROOTFS_ORIGINAL_INPUTS")
fi
# With neither of these, every output comes from the repository's binary
# resolver -- the resolver the hosts serve lazy outputs from. Staged resolver
# binaries are the package system's sealed input (see packages/registry/rootfs).
resolver_mode=1
if [ "${ROOTFS_STAGE_RESOLVER_BINARIES:-0}" = "1" ]; then
    [ -n "${ROOTFS_BINARIES_DIR:-}" ] || {
        echo "build-rootfs: ROOTFS_BINARIES_DIR is required for resolver staging" >&2
        exit 2
    }
    resolver_mode=0
elif [ -n "${ROOTFS_BINARIES_DIR:-}" ]; then
    resolver_mode=0
fi

# The image tools. Package builds pass their prepared xtask; direct builds
# compile it once here and run the binary for every step below.
if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
    XTASK="$WASM_POSIX_XTASK_BIN"
else
    HOST_TARGET="$(rustc -vV | awk '/^host/ {print $2}')"
    [ -n "$HOST_TARGET" ] || { echo "build-rootfs: rustc -vV did not report host triple" >&2; exit 2; }
    cargo build --quiet -p xtask --target "$HOST_TARGET"
    XTASK="$REPO_ROOT/target/$HOST_TARGET/debug/xtask"
fi

generate_package_fragment() {
    if [ "${ROOTFS_STAGE_RESOLVER_BINARIES:-0}" = "1" ]; then
        "$XTASK" vfs-image prepare-rootfs "$ROOTFS_PACKAGES" "$PKG_MANIFEST" \
            --stage "$ROOTFS_BINARIES_DIR" ${prepare_args[@]+"${prepare_args[@]}"}
        echo "==> Prepared rootfs package fragment with xtask vfs-image prepare-rootfs (staged dependency outputs)"
        return
    fi
    local sources="$PKG_MANIFEST.sources.json"
    local originals="$PKG_MANIFEST.original-inputs.json"
    local resolve_args=(--xtask "$XTASK" --packages "$ROOTFS_PACKAGES" --out "$sources")
    if [ -n "${ROOTFS_BINARIES_DIR:-}" ]; then
        resolve_args+=(--binaries-dir "$ROOTFS_BINARIES_DIR")
    fi
    local original_args=()
    if [ -z "${ROOTFS_ORIGINAL_INPUTS:-}" ] && [ -z "${WASM_POSIX_DEP_ORIGINAL_INPUTS:-}" ]; then
        resolve_args+=(--original-inputs-out "$originals")
        original_args=(--original-inputs "$originals")
    fi
    mkdir -p "$(dirname "$PKG_MANIFEST")"
    resolver_node scripts/resolve-rootfs-package-sources.mjs "${resolve_args[@]}"
    "$XTASK" vfs-image prepare-rootfs "$ROOTFS_PACKAGES" "$PKG_MANIFEST" \
        --sources "$sources" ${original_args[@]+"${original_args[@]}"} \
        ${prepare_args[@]+"${prepare_args[@]}"}
    echo "==> Prepared rootfs package fragment with xtask vfs-image prepare-rootfs (resolved package outputs)"
}

# WHY: the resolver script imports TypeScript through tsx's loader API. Package
# builds use the repository's already-installed lockfile version, so an
# undeclared network fetch can never become build authority.
resolver_node() {
    if [ "${ROOTFS_SEALED_BUILD:-0}" = "1" ]; then
        local tsx_tmp status=0
        tsx_tmp="$(mktemp -d /tmp/kandelo-rootfs.XXXXXX)"
        TMPDIR="$tsx_tmp" node "$@" || status=$?
        rm -rf -- "$tsx_tmp"
        return "$status"
    fi
    node "$@"
}

# The exact input set for host/wasm/rootfs.kandelo-disk.
#
# The package binaries enter through the generated fragment ($PKG_MANIFEST):
# it records a SHA-256 for every output it resolved (`lazy_sha256=` on a lazy
# line, a `# <path> sha256=` line above an eager one), so hashing the fragment
# hashes exactly the bytes the image is built from, wherever the resolver found
# them. This replaced hashing the local build's projection file as a stand-in:
# that covered one tier only, so a binary the image took from any other tier,
# or a leftover file that shadowed the local build, could change without the
# stamp noticing. The fragment also carries the package mapping and the
# `--default-install` choice, which the old input list omitted.
#
# `crates/program-abi/src/lib.rs` is hashed directly too (harmless
# over-inclusion) even though only its `ABI_VERSION` line matters here — the
# `literal:ABI_VERSION=...` entry is what actually captures the RESOLVED ABI
# value the build below uses, including an `ROOTFS_ABI_VERSION` override
# that never touches `lib.rs`.
#
# `xtask vfs-image` writes the image with runtime-core's image format code, and
# the layout check reads it back through images/vfs/lib/kandelo-image-fs.ts over
# the kandelo-image-module wasm, so both sources are inputs: a writer or reader
# change must make the image stale.
#
# The fragment is an ordinary path argument: the shared helper hashes it like
# any other input (an absolute path, as the package build passes, works too).
rootfs_input_hash() {
    repo_input_hash "$REPO_ROOT" \
        "$PKG_MANIFEST" \
        "$ROOTFS_MANIFEST_PATH" \
        "$ROOTFS_SOURCE_TREE_PATH" \
        tools/xtask/src \
        tools/xtask/Cargo.toml \
        Cargo.lock \
        images/vfs/lib/kandelo-image-fs.ts \
        images/vfs/scripts/filesystem-layout.ts \
        scripts/check-image-layout.ts \
        crates/kandelo-image-module \
        crates/wasm-artifact \
        crates/runtime-core/Cargo.toml \
        crates/runtime-core/src \
        crates/shared/src \
        host/src/vfs/zip.ts \
        host/src/vfs/vfs-asset-group-reference.ts \
        host/src/binary-resolver.ts \
        host/src/native-artifact-identity.ts \
        host/src/constants.ts \
        scripts/build-rootfs.sh \
        scripts/resolve-rootfs-package-sources.mjs \
        scripts/build-step-input-hash.sh \
        crates/program-abi/src/lib.rs \
        "literal:ABI_VERSION=$ABI_VERSION"
}

# Up-to-date check. Resolution is cheap (one resolver call) and is the only way
# to learn which bytes an image built NOW would contain, so it runs first; the
# package provisioning below (about 20 s even when every package is cached)
# runs only when the image must be rebuilt. If resolution fails here (a package
# not built yet), the image is simply not current: provisioning follows, and
# the generator runs again and reports the failure loudly if it persists. The
# sealed package modes are one-shot builds into fresh directories, so they
# skip this.
if [ "$resolver_mode" = 1 ] &&
   [ "${KANDELO_BOOTSTRAP_FORCE_REBUILD:-0}" != "1" ] &&
   generate_package_fragment >/dev/null 2>&1; then
    ROOTFS_INPUT_HASH="$(rootfs_input_hash)"
    if build_step_is_current "$OUT" "$STAMP" "$ROOTFS_INPUT_HASH"; then
        echo "==> $OUT up to date ($ROOTFS_INPUT_HASH)"
        exit 0
    fi
fi

# Resolver-owned package builds must be read-only with respect to the source
# checkout. Their CI callers install the repository's locked JavaScript
# dependencies before invoking the package resolver.
if [ "${ROOTFS_SEALED_BUILD:-0}" = "1" ]; then
    for tool in \
        node_modules/tsx/dist/cli.mjs \
        node_modules/fflate \
        node_modules/fzstd; do
        [ -e "$tool" ] || {
            echo "build-rootfs: sealed build requires locked root dependency $tool" >&2
            exit 2
        }
    done
else
    # Direct developer builds install the host dependencies the resolver and
    # the layout check import.
    if [ ! -d host/node_modules ]; then
        echo "==> Installing host/ dependencies..."
        (cd host && npm ci --no-audit --no-fund --prefer-offline --silent)
    fi
fi

mkdir -p "$(dirname "$OUT")"

# The package graph stages its build readers before running image recipes.
# Standalone builds, including the package-free CI fixture, own this prerequisite.
if [ "${ROOTFS_STAGE_RESOLVER_BINARIES:-0}" != "1" ]; then
    image_module_builder=crates/kandelo-image-module/build-wasm.sh
    if ! bash "$image_module_builder" --verify-fresh; then
        bash "$image_module_builder"
    fi
fi

# Provisioning, not lookup: this materializes the `binaries/` tier (a checkout
# that fetched release archives has nothing else). Which copy of a package the
# image then records is the resolver's decision alone, made by the resolver script
# below; a local build's tier outranks `binaries/` there, exactly as it does
# when the hosts serve the bytes.
if [ "${ROOTFS_SKIP_PACKAGE_RESOLVE:-0}" != "1" ]; then
    for tool in cargo rustc; do
        command -v "$tool" >/dev/null 2>&1 || {
            echo "build-rootfs: $tool not found on PATH" >&2
            exit 2
        }
    done
    HOST_TARGET="$(rustc -vV | awk '/^host/ {print $2}')"
    [ -n "$HOST_TARGET" ] || {
        echo "build-rootfs: rustc -vV did not report host triple" >&2
        exit 2
    }

    echo "==> Resolving rootfs packages from $ROOTFS_PACKAGES..."
    rootfs_package_names="$("$XTASK" vfs-image prepare-rootfs "$ROOTFS_PACKAGES" --print-packages)"
    while IFS= read -r pkg; do
        [ -n "$pkg" ] || continue
        echo "  resolve $pkg (wasm32)"
        cargo run --release -p xtask --target "$HOST_TARGET" --quiet -- \
            build-deps --arch wasm32 --binaries-dir "$REPO_ROOT/binaries" \
            resolve "$pkg" >/dev/null
    done <<<"$rootfs_package_names"
else
    echo "==> Skipping package resolution (ROOTFS_SKIP_PACKAGE_RESOLVE=1)"
fi

echo "==> Generating rootfs package manifest from $ROOTFS_PACKAGES..."
generate_package_fragment
ROOTFS_INPUT_HASH="$(rootfs_input_hash)"

echo "==> Building $OUT from $ROOTFS_MANIFEST_PATH + $ROOTFS_SOURCE_TREE_PATH + packages..."
echo "==> Assembling rootfs with xtask vfs-image build"
metadata_args=(--kernel-abi "$ABI_VERSION")
if [ -n "${ROOTFS_ABI_SNAPSHOT_SHA256:-}" ]; then
    metadata_args+=(--abi-snapshot-sha256 "$ROOTFS_ABI_SNAPSHOT_SHA256")
fi
case "$OUT" in
    *.kandelo-disk) metadata_args+=(--compress) ;;
esac
"$XTASK" vfs-image build "$ROOTFS_MANIFEST_PATH" "$ROOTFS_SOURCE_TREE_PATH" \
    -o "$OUT" \
    --repo-root "$ROOTFS_BUILD_REPO_ROOT" \
    --manifest-fragment "$PKG_MANIFEST" \
    --sab-size "$ROOTFS_SAB_SIZE" \
    --max-size "$ROOTFS_MAX_SIZE" \
    "${metadata_args[@]}"

node --import tsx scripts/check-image-layout.ts --build-reader "$OUT"

SIZE=$(wc -c < "$OUT" | tr -d ' ')
echo "==> Built $OUT ($SIZE bytes)"

# Record the stamp only after a successful build, so a failed/interrupted
# build never leaves behind a stamp that would make a broken/stale output
# look up to date on the next run.
write_build_stamp "$STAMP" "$ROOTFS_INPUT_HASH"
