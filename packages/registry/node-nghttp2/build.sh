#!/usr/bin/env bash
# Node's bundled nghttp2, built by Node's own nghttp2 GYP target.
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
version="$(sed -n 's/^#define NGHTTP2_VERSION "\(.*\)"$/\1/p' "$node/deps/nghttp2/lib/includes/nghttp2/nghttp2ver.h")"
if [ "$version" != 1.70.0 ]; then
    echo "ERROR: Node bundles nghttp2 $version; update node-nghttp2's version" >&2
    exit 1
fi
kandelo_node_provider_make "$node" "${KANDELO_NODE_PROVIDER_WITHOUT_SSL_OR_INTL[@]}" -- nghttp2

mkdir -p "$out/lib" "$out/include/nghttp2" "$out/share/licenses/node-nghttp2"
kandelo_node_provider_archive "$node" \
    "$node/out/Release/obj.target/deps/nghttp2/libnghttp2.a" "$out/lib/libnghttp2.a"
install -m644 "$node/deps/nghttp2/lib/includes/nghttp2/nghttp2.h" \
    "$node/deps/nghttp2/lib/includes/nghttp2/nghttp2ver.h" "$out/include/nghttp2/"
install -m644 "$node/deps/nghttp2/COPYING" "$out/share/licenses/node-nghttp2/COPYING"
