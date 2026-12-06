#!/usr/bin/env bash
# Node's bundled OpenSSL, built by Node's own openssl GYP target.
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
openssl="$node/deps/openssl"
version="$(sed -n 's/^MAJOR=//p' "$openssl/openssl/VERSION.dat").$(sed -n 's/^MINOR=//p' "$openssl/openssl/VERSION.dat").$(sed -n 's/^PATCH=//p' "$openssl/openssl/VERSION.dat")"
if [ "$version" != 3.5.9 ]; then
    echo "ERROR: Node bundles OpenSSL $version; update node-openssl's version" >&2
    exit 1
fi
for patch_file in "$here"/patches/*.patch; do
    patch --batch -p1 -F0 -d "$node" < "$patch_file"
done
python3 "$here/prepare-openssl-target.py" --repository "$root" \
    --source "$node" --work "$work/openssl-target"
# ICU is a separate package, so this configure leaves out Node's ICU
# targets. Only the global ICU define remains, and OpenSSL never reads it.
kandelo_node_provider_make "$node" --with-intl=none --openssl-no-asm -- openssl

mkdir -p "$out/lib/pkgconfig" "$out/include/openssl" "$out/share/licenses/node-openssl"
kandelo_node_provider_archive "$node" \
    "$node/out/Release/obj.target/deps/openssl/libopenssl.a" "$out/lib/libopenssl.a"

# Node keeps generated public headers per target under config/archs, and
# include/openssl holds one-line forwarders that choose among them with
# compiler macros. Install the kandelo-wasm32 no-asm header in each
# forwarder's place, so consumers need no Node source tree or macros.
generated="$openssl/config/archs/kandelo-wasm32/no-asm/include/openssl"
for header in "$openssl/openssl/include/openssl/"*.h; do
    name="$(basename "$header")"
    case "$name" in __DECC_INCLUDE_*) continue ;; esac  # OpenVMS only
    if [ "$(cat "$header")" = "#include \"../../../config/$name\"" ]; then
        install -m644 "$generated/$name" "$out/include/openssl/$name"
    else
        install -m644 "$header" "$out/include/openssl/$name"
    fi
done
for header in "$generated"/*.h; do
    [ -f "$out/include/openssl/$(basename "$header")" ] || {
        echo "ERROR: generated header $(basename "$header") has no public forwarder" >&2; exit 1; }
done
if grep -l '\.\./config/' "$out/include/openssl/"*.h | grep -q .; then
    echo 'ERROR: an installed OpenSSL header still refers to Node configuration files' >&2
    exit 1
fi
install -m644 "$openssl/openssl/LICENSE.txt" "$out/share/licenses/node-openssl/LICENSE.txt"
cat > "$out/lib/pkgconfig/openssl.pc" <<PC
prefix=\${pcfiledir}/../..
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: OpenSSL
Description: Node.js 26.13.0's bundled OpenSSL, built by Node's openssl GYP target for Kandelo
Version: $version
Libs: -L\${libdir} -lopenssl
Libs.private: -ldl -pthread
Cflags: -I\${includedir}
PC
