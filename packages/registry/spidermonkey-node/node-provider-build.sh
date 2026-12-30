# Build one of Node's bundled providers with Node's own GYP targets.
#
# Sourced by node-openssl and node-icu after scripts/package-build-roots.sh
# and sdk/activate.sh. Those packages build the same objects that this
# recipe's single Node build used to compile, so they can be cached apart
# from the engine and bridge, which change far more often. Each provider
# runs Node's configure with only the build-system patches that GYP
# generation needs; the Node source, runtime and bridge patches stay with
# spidermonkey-node.

KANDELO_NODE_PROVIDER_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# Node's configure, GYP settings and host toolsets for Kandelo. 0005 edits
# node.gyp after 0002, so the series is applied in order.
KANDELO_NODE_BUILD_SYSTEM_PATCHES=(
    0001-kandelo-configure-target
    0002-retain-node-simdutf-with-external-engine
    0003-kandelo-posix-build-settings
    0005-kandelo-host-toolsets
)

# Configure arguments for providers that use neither OpenSSL nor ICU, which
# are packages of their own. Leaving both out changes these providers'
# compile commands only by two OpenSSL-only macros, OPENSSL_NO_PINSHARED and
# OPENSSL_THREADS, which none of them reads.
KANDELO_NODE_PROVIDER_WITHOUT_SSL_OR_INTL=(--with-intl=none --without-ssl)

# kandelo_node_provider_stage <node-source> <work>
kandelo_node_provider_stage() {
    local source="$1" work="$2" name
    kandelo_package_stage_source_dependency node-core-source "$source" "$work"
    for name in "${KANDELO_NODE_BUILD_SYSTEM_PATCHES[@]}"; do
        patch --batch -p1 -F0 -d "$source" < "$KANDELO_NODE_PROVIDER_DIR/patches/$name.patch"
    done
}

# kandelo_node_provider_make <node-source> <configure-arg>... -- <gyp-target>...
#
# The configure arguments shared with spidermonkey-node keep each provider's
# compile commands the same as in the complete Node build. Only the engine
# include paths and macros that spidermonkey-node adds for its own sources
# are absent, and no provider source reads them.
kandelo_node_provider_make() {
    local source="$1"; shift
    local configure=() targets=()
    while [ "$#" -gt 0 ] && [ "$1" != -- ]; do configure+=("$1"); shift; done
    [ "${1:-}" = -- ] || { echo 'ERROR: kandelo_node_provider_make needs -- before targets' >&2; return 2; }
    shift; targets=("$@")
    [ "${#targets[@]}" -gt 0 ] || { echo 'ERROR: no Node provider targets selected' >&2; return 2; }
    (
        cd "$source"
        export CC="wasm32-kandelo-cc -D__kandelo__=1" CXX="wasm32-kandelo-c++ -D__kandelo__=1"
        export AR=wasm32-kandelo-ar RANLIB=wasm32-kandelo-ranlib
        export CC_host="${HOST_CC:-cc}" CXX_host="${HOST_CXX:-c++}"
        python3 configure.py --dest-cpu=wasm32 --dest-os=kandelo --cross-compiling \
            --without-bundled-v8 --without-inspector --without-node-snapshot \
            --without-ffi "${configure[@]}"
        make -C out -k --output-sync=target -j"${KANDELO_BUILD_JOBS:-8}" V=1 \
            BUILDTYPE=Release "${targets[@]}"
    )
}

# kandelo_node_provider_archive <node-source> <gyp-thin-archive> <output>
#
# GYP writes thin archives that point into the work directory, which the
# resolver deletes. Copy the members, in GYP's order, into a regular
# archive. Member names are paths relative to out/Release, so no work
# directory path is recorded.
kandelo_node_provider_archive() {
    local release="$1/out/Release" thin="$2" output="$3" member
    local list="$output.members"
    : > "$list"
    while IFS= read -r member; do
        case "$member" in
            "$release"/*) member="${member#"$release"/}" ;;
            /*) echo "ERROR: $thin member outside $release: $member" >&2; return 1 ;;
            *) member="$(cd "$(dirname "$thin")" && cd "$(dirname "$member")" && pwd)/$(basename "$member")"
               member="${member#"$release"/}" ;;
        esac
        [ -f "$release/$member" ] || { echo "ERROR: missing archive member $member" >&2; return 1; }
        printf '%s\n' "$member" >> "$list"
    done < <(wasm32-kandelo-ar t "$thin")
    [ -s "$list" ] || { echo "ERROR: $thin has no members" >&2; return 1; }
    rm -f "$output"
    (cd "$release" && wasm32-kandelo-ar crs "$output" @"$list")
    rm -f "$list"
}
