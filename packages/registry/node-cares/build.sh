#!/usr/bin/env bash
# Node's bundled c-ares, built by Node's own cares GYP target.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
source "$root/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$here" wasm32
work="$KANDELO_PACKAGE_WORK_DIR"
out="$KANDELO_PACKAGE_OUT_DIR"
source "$root/sdk/activate.sh"
source "$root/packages/registry/spidermonkey-node/node-provider-build.sh"

node="$work/node-source"
kandelo_node_provider_stage "$node" "$work"
version="$(sed -n 's/^#define ARES_VERSION_STR *"\(.*\)"$/\1/p' "$node/deps/cares/include/ares_version.h")"
if [ "$version" != 1.34.9 ]; then
    echo "ERROR: Node bundles c-ares $version; update node-cares's version" >&2
    exit 1
fi
for patch_file in "$here"/patches/*.patch; do
    patch --batch -p1 -F0 -d "$node" < "$patch_file"
done
python3 "$here/prepare-cares-target.py" --repository "$root" \
    --source "$node" --work "$work/cares-target"
kandelo_node_provider_make "$node" "${KANDELO_NODE_PROVIDER_WITHOUT_SSL_OR_INTL[@]}" -- cares

mkdir -p "$out/lib" "$out/include" "$out/share/licenses/node-cares"
kandelo_node_provider_archive "$node" \
    "$node/out/Release/obj.target/deps/cares/libcares.a" "$out/lib/libcares.a"
install -m644 "$node/deps/cares/include/"*.h "$out/include/"
install -m644 "$node/deps/cares/LICENSE.md" "$out/share/licenses/node-cares/LICENSE.md"
