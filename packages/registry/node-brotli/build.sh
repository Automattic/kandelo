#!/usr/bin/env bash
# Node's bundled Brotli, built by Node's own brotli GYP target.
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
version="$(awk '/^#define BROTLI_VERSION_(MAJOR|MINOR|PATCH) / { v = v (v == "" ? "" : ".") $3 } END { print v }' \
    "$node/deps/brotli/c/common/version.h")"
if [ "$version" != 1.2.0 ]; then
    echo "ERROR: Node bundles Brotli $version; update node-brotli's version" >&2
    exit 1
fi
kandelo_node_provider_make "$node" "${KANDELO_NODE_PROVIDER_WITHOUT_SSL_OR_INTL[@]}" -- brotli

mkdir -p "$out/lib" "$out/include/brotli" "$out/share/licenses/node-brotli"
kandelo_node_provider_archive "$node" \
    "$node/out/Release/obj.target/deps/brotli/libbrotli.a" "$out/lib/libbrotli.a"
install -m644 "$node/deps/brotli/c/include/brotli/"*.h "$out/include/brotli/"
install -m644 "$node/deps/brotli/LICENSE" "$out/share/licenses/node-brotli/LICENSE"
