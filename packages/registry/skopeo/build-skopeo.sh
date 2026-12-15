#!/usr/bin/env bash
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_load_source_metadata "$HERE"
kandelo_package_prepare_build_roots "$HERE" wasm32
WORK="$KANDELO_PACKAGE_WORK_DIR"
SRC="$WORK/skopeo-src"
source "$REPO_ROOT/sdk/activate.sh"
kandelo_package_stage_primary_source skopeo "$SRC" "$WORK"

source "$REPO_ROOT/scripts/kandelo-go-package.sh"
kandelo_go_prepare_toolchain
kandelo_go_port_x_sys "$SRC"
kandelo_go_port_x_term "$SRC"
# Each patch's header gives its purpose, reason and exit condition.
for patch in "$HERE"/patches/*.patch; do
    kandelo_package_git_apply_patch "$SRC" "$patch"
done

# Upstream's tags for a build without cgo (Makefile, DISABLE_CGO=1):
# no btrfs graph driver, and OpenPGP signatures in Go rather than gpgme.
tags="exclude_graphdriver_btrfs containers_image_openpgp"
(
    cd "$SRC"
    wasm32posix-go build -mod=vendor -trimpath -p 4 -tags "$tags" \
        -o "$WORK/skopeo.wasm" ./cmd/skopeo
)

mkdir -p "$WORK/containers/registries.d"
cp "$SRC/default-policy.json" "$WORK/containers/policy.json"
cp "$SRC/default.yaml" "$WORK/containers/registries.d/default.yaml"
if [ -n "${WASM_POSIX_DEP_OUT_DIR:-}" ]; then
    export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
fi
source "$REPO_ROOT/scripts/install-local-binary.sh"
install_local_binary skopeo "$WORK/skopeo.wasm" skopeo.wasm
install_local_runtime_file skopeo "$WORK/containers/policy.json" containers/policy.json
install_local_runtime_file skopeo "$WORK/containers/registries.d/default.yaml" \
    containers/registries.d/default.yaml
