#!/usr/bin/env bash
# Node's bundled simdjson, built by Node's own simdjson GYP target.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
source "$root/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$here" wasm32
work="$KANDELO_PACKAGE_WORK_DIR"
out="$KANDELO_PACKAGE_OUT_DIR"
: "${WASM_POSIX_DEP_LIBCXX_DIR:?declare the libcxx dependency}"
source "$root/sdk/activate.sh"
source "$root/packages/registry/spidermonkey-node/node-provider-build.sh"

node="$work/node-source"
kandelo_node_provider_stage "$node" "$work"
version="$(sed -n 's/^#define SIMDJSON_VERSION "\(.*\)"$/\1/p' "$node/deps/simdjson/simdjson.h")"
if [ "$version" != 5.0.3 ]; then
    echo "ERROR: Node bundles simdjson $version; update node-simdjson's version" >&2
    exit 1
fi
# simdjson is C++; use the declared libc++ headers, as spidermonkey-node does.
export CXXFLAGS="${CXXFLAGS:-} -nostdinc++ -isystem $WASM_POSIX_DEP_LIBCXX_DIR/include/c++/v1"
kandelo_node_provider_make "$node" "${KANDELO_NODE_PROVIDER_WITHOUT_SSL_OR_INTL[@]}" -- simdjson

mkdir -p "$out/lib" "$out/include" "$out/share/licenses/node-simdjson"
kandelo_node_provider_archive "$node" \
    "$node/out/Release/obj.target/deps/simdjson/libsimdjson.a" "$out/lib/libsimdjson.a"
install -m644 "$node/deps/simdjson/simdjson.h" "$out/include/"
install -m644 "$node/deps/simdjson/LICENSE" "$out/share/licenses/node-simdjson/LICENSE"
