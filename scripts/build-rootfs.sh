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

# The fragment and the original-inputs file are read by `xtask vfs-image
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
# Where the package outputs come from: a private stage filled from the package
# build's dependencies (packages/registry/rootfs), one named tree, or else the
# binary resolver, which the hosts also serve lazy outputs from.
resolver_mode=0
if [ "${ROOTFS_STAGE_RESOLVER_BINARIES:-0}" = "1" ]; then
    [ -n "${ROOTFS_BINARIES_DIR:-}" ] || {
        echo "build-rootfs: ROOTFS_BINARIES_DIR is required for resolver staging" >&2
        exit 2
    }
    prepare_args+=(--stage "$ROOTFS_BINARIES_DIR")
elif [ -n "${ROOTFS_BINARIES_DIR:-}" ]; then
    prepare_args+=(--binaries-dir "$ROOTFS_BINARIES_DIR")
else
    resolver_mode=1
fi

XTASK="$(bash "$REPO_ROOT/scripts/prepare-xtask.sh")"

generate_package_fragment() {
    "$XTASK" vfs-image prepare-rootfs "$ROOTFS_PACKAGES" "$PKG_MANIFEST" \
        ${prepare_args[@]+"${prepare_args[@]}"}
    echo "==> Prepared rootfs package fragment with xtask vfs-image prepare-rootfs"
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
# `xtask vfs-image` writes the image with runtime-core's image format code and
# audits its layout with runtime-core's layout rule, so a writer or rule change
# must make the image stale.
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
        crates/wasm-artifact \
        crates/runtime-core/Cargo.toml \
        crates/runtime-core/src \
        crates/shared/src \
        crates/artifact-resolver \
        scripts/build-rootfs.sh \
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

mkdir -p "$(dirname "$OUT")"

# Provisioning, not lookup: this materializes the `binaries/` tier (a checkout
# that fetched release archives has nothing else). Which copy of a package the
# image then records is the resolver's decision alone, made by prepare-rootfs
# below; a local build's tier outranks `binaries/` there, exactly as it does
# when the hosts serve the bytes.
if [ "${ROOTFS_SKIP_PACKAGE_RESOLVE:-0}" != "1" ]; then
    echo "==> Resolving rootfs packages from $ROOTFS_PACKAGES..."
    rootfs_package_names="$("$XTASK" vfs-image prepare-rootfs "$ROOTFS_PACKAGES" --print-packages)"
    while IFS= read -r pkg; do
        [ -n "$pkg" ] || continue
        echo "  resolve $pkg (wasm32)"
        "$XTASK" build-deps --arch wasm32 --binaries-dir "$REPO_ROOT/binaries" \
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

layout_args=()
# Custom package fragments may build small fixtures on the standard tree.
if [ "$ROOTFS_MANIFEST_PATH" = rootfs.kandelo-manifest ] &&
   [ "$ROOTFS_PACKAGES" = images/rootfs/packages.kandelo-manifest ]; then
    layout_args+=(--general-purpose)
fi
"$XTASK" vfs-image check-layout ${layout_args[@]+"${layout_args[@]}"} "$OUT"

SIZE=$(wc -c < "$OUT" | tr -d ' ')
echo "==> Built $OUT ($SIZE bytes)"

# Record the stamp only after a successful build, so a failed/interrupted
# build never leaves behind a stamp that would make a broken/stale output
# look up to date on the next run.
write_build_stamp "$STAMP" "$ROOTFS_INPUT_HASH"
