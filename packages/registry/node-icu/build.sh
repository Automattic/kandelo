#!/usr/bin/env bash
# Node's bundled full ICU, built by Node's own ICU GYP targets.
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
icu="$node/deps/icu-small"
version="$(sed -n 's/^#define U_ICU_VERSION "\(.*\)"$/\1/p' "$icu/source/common/unicode/uvernum.h")"
if [ "$version" != 78.3 ]; then
    echo "ERROR: Node bundles ICU $version; update node-icu's version" >&2
    exit 1
fi
for patch_file in "$here"/patches/*.patch; do
    patch --batch -p1 -F0 -d "$node" < "$patch_file"
done
# ICU is C++; use the declared libc++ headers, as spidermonkey-node does.
# OpenSSL is a separate package, so this configure leaves out Node's
# OpenSSL targets and their global defines, which ICU never reads.
export CXXFLAGS="${CXXFLAGS:-} -nostdinc++ -isystem $WASM_POSIX_DEP_LIBCXX_DIR/include/c++/v1"
kandelo_node_provider_make "$node" --with-intl=full-icu --without-ssl -- icui18n icuucx icudata

release="$node/out/Release/obj.target/tools/icu"
mkdir -p "$out/lib/pkgconfig" "$out/include/unicode" "$out/share/licenses/node-icu"
kandelo_node_provider_archive "$node" "$release/libicui18n.a" "$out/lib/libicui18n.a"
# Node names its common-library target icuucx; it is ICU's libicuuc.
kandelo_node_provider_archive "$node" "$release/libicuucx.a" "$out/lib/libicuuc.a"
kandelo_node_provider_archive "$node" "$release/libicudata.a" "$out/lib/libicudata.a"
install -m644 "$icu/source/common/unicode/"*.h "$icu/source/i18n/unicode/"*.h "$out/include/unicode/"
install -m644 "$icu/LICENSE" "$out/share/licenses/node-icu/LICENSE"
cat > "$out/lib/pkgconfig/icu-uc.pc" <<PC
prefix=\${pcfiledir}/../..
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: icu-uc
Description: Node.js 26.13.0's bundled ICU common library and full data, built for Kandelo
Version: $version
Libs: -L\${libdir} -licuuc -licudata
Libs.private: -lpthread -lm
Cflags: -I\${includedir}
PC
cat > "$out/lib/pkgconfig/icu-i18n.pc" <<PC
prefix=\${pcfiledir}/../..
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: icu-i18n
Description: Node.js 26.13.0's bundled ICU internationalization library, built for Kandelo
Version: $version
Requires: icu-uc
Libs: -L\${libdir} -licui18n
Cflags: -I\${includedir}
PC
