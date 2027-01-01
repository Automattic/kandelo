#!/usr/bin/env bash
# Build original Node startup and every native component in its standard profile.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
: "${WASM_POSIX_DEP_WORK_DIR:?build through the normal package resolver}"
: "${WASM_POSIX_DEP_OUT_DIR:?build through the normal package resolver}"
: "${WASM_POSIX_DEP_SPIDERMONKEY_CORE_DIR:?declare the actual SpiderMonkey core}"
: "${WASM_POSIX_DEP_V8_TRACING_DIR:?declare portable platform and tracing support}"
: "${WASM_POSIX_DEP_LIBCXX_DIR:?declare the libcxx dependency}"
: "${WASM_POSIX_DEP_NODE_LIBUV_DIR:?declare the node-libuv dependency}"
: "${WASM_POSIX_DEP_NODE_LIBFFI_DIR:?declare the pinned Node libffi target}"
: "${WASM_POSIX_DEP_NODE_OPENSSL_DIR:?declare the separately built Node OpenSSL}"
: "${WASM_POSIX_DEP_NODE_ICU_DIR:?declare the separately built Node ICU}"
: "${WASM_POSIX_DEP_NODE_CARES_DIR:?declare the separately built Node c-ares}"
: "${WASM_POSIX_DEP_NODE_BROTLI_DIR:?declare the separately built Node Brotli}"
: "${WASM_POSIX_DEP_NODE_NGHTTP2_DIR:?declare the separately built Node nghttp2}"
: "${WASM_POSIX_DEP_NODE_SIMDJSON_DIR:?declare the separately built Node simdjson}"
: "${WASM_POSIX_DEP_KANDELO_FFI_ADAPTER_DIR:?declare typed FFI adapter linkage}"
: "${WASM_POSIX_DEP_NODE_AMARO_DIR:?declare the actual native Amaro provider}"
: "${WASM_POSIX_DEP_NODE_UNDICI_LLHTTP_DIR:?declare the exact Undici native parser provider}"
PACKAGE_NAME="${WASM_POSIX_DEP_NAME:?resolver must identify the package}"
[ "$#" = 0 ] || { echo "ERROR: unexpected internal Node build argument" >&2; exit 2; }
OUTPUT_NAME=node.wasm
if [ "${WASM_POSIX_DEP_TARGET_ARCH:-wasm32}" != wasm32 ]; then
    echo "ERROR: the approved initial Node target is wasm32." >&2
    exit 2
fi

# The package entrypoint builds the internal bridge and prepares this overlay once.
ENGINE_CONFIGURATION="${KANDELO_NODE_ENGINE_CONFIGURATION:?internal engine configuration}"
NODE_SOURCE="$WASM_POSIX_DEP_WORK_DIR/node-source"
if [ ! -d "$NODE_SOURCE" ]; then
    kandelo_package_stage_source_dependency node-core-source "$NODE_SOURCE" "$WASM_POSIX_DEP_WORK_DIR"
fi
for patch_file in "$SCRIPT_DIR"/patches/*.patch; do
    patch --batch -p1 -F0 -d "$NODE_SOURCE" < "$patch_file"
done
for patch_file in "$REPO_ROOT/packages/registry/spidermonkey-node/bridge/native-source-patches"/*.patch; do
    patch --batch -p1 -F0 -d "$NODE_SOURCE" < "$patch_file"
done

AMARO_CONFIGURATION="$WASM_POSIX_DEP_WORK_DIR/native-amaro-configuration"
python3 "$SCRIPT_DIR/prepare-native-amaro.py" --source "$NODE_SOURCE" \
    --provider "$WASM_POSIX_DEP_NODE_AMARO_DIR" --adapter "$SCRIPT_DIR/node_amaro.cc" \
    --output "$AMARO_CONFIGURATION"
UNDICI_CONFIGURATION="$WASM_POSIX_DEP_WORK_DIR/native-undici-configuration"
python3 "$SCRIPT_DIR/prepare-native-undici.py" --source "$NODE_SOURCE" \
    --provider "$WASM_POSIX_DEP_NODE_UNDICI_LLHTTP_DIR" --adapter "$SCRIPT_DIR/node_undici_llhttp.cc" \
    --output "$UNDICI_CONFIGURATION"
UNDICI_LINK_FLAGS=""
while IFS= read -r flag; do UNDICI_LINK_FLAGS+=" $flag"; done < "$UNDICI_CONFIGURATION/link-flags.txt"
AMARO_LINK_FLAGS=""
while IFS= read -r flag; do AMARO_LINK_FLAGS+=" $flag"; done < "$AMARO_CONFIGURATION/link-flags.txt"

export CC="wasm32posix-cc -D__kandelo__=1" CXX="wasm32posix-c++ -D__kandelo__=1"
export AR=wasm32posix-ar RANLIB=wasm32posix-ranlib
export CC_host="${HOST_CC:-cc}" CXX_host="${HOST_CXX:-c++}"
export CFLAGS="${CFLAGS:-} -DUV_PLATFORM_KANDELO=1"
# Node's upstream sources consume only the bridge and portable SDK headers.
export CXXFLAGS="${CXXFLAGS:-} -DUV_PLATFORM_KANDELO=1 -DV8_PLATFORM_KANDELO=1 -ferror-limit=0 -nostdinc++ -isystem $WASM_POSIX_DEP_LIBCXX_DIR/include/c++/v1 -isystem $WASM_POSIX_SYSROOT/include/kandelo-node-engine -isystem $WASM_POSIX_SYSROOT/include"
# libmozjs-153 embeds SpiderMonkey's own ICU 78.3, which defines the same
# versioned ICU symbols as Node's and has smaller data without the legacy
# converters behind TextDecoder. wasm-ld takes each symbol from the first
# archive on the command line that defines it. Node's bundled build listed
# its ICU archives before the engine, so Node's ICU code and full data served
# both Node and SpiderMonkey. --with-intl=system-icu appends ICU after the
# engine instead, so name Node's ICU here, where the link places LDFLAGS,
# ahead of the engine libraries.
ICU_LINK_FLAGS=" -L$WASM_POSIX_DEP_NODE_ICU_DIR/lib -licui18n -licuuc -licudata"
# Node's js_native_api.h, on __wasm__, declares every N-API function with
# __import_module__("napi"), so an addon built against the stock headers
# imports napi.* rather than env.*. kandelo.loader.v2 binds a side module's
# imports from a non-env module only from a module whose dynamic symbol
# index declares that it provides it. Declare napi here, on the node
# executable's link, which defines the N-API functions; without it, an
# addon fails to load with "unresolved side module binding: napi.<name>: <addon>".
# The make invocation below selects the node target; GYP links its host
# tools with LDFLAGS_host. A target program linked without a dynamic symbol
# index would make wasm-ld refuse the flag rather than ignore it.
NAPI_PROVIDER_LINK_FLAGS=" -Wl,--kandelo-provide-import-module=napi"
export LDFLAGS="${LDFLAGS:-} -Wl,--error-limit=0$ICU_LINK_FLAGS$AMARO_LINK_FLAGS$UNDICI_LINK_FLAGS$NAPI_PROVIDER_LINK_FLAGS"
# Search declared target inputs, never ambient host libraries. OpenSSL, ICU,
# c-ares, Brotli, nghttp2 and simdjson are Node's bundled copies, built by
# their own packages from the same GYP targets so they stay cached when the
# engine or bridge changes. Other providers retain their original isolated
# targets inside Node's build tree: Node's options for sharing SQLite, Ada,
# zstd and zlib would skip upstream tests, stop tracking zstd memory or
# change process.versions.zlib.
export PKG_CONFIG="pkg-config --static"
export PKG_CONFIG_LIBDIR="$ENGINE_CONFIGURATION:$WASM_POSIX_DEP_NODE_LIBUV_DIR/lib/pkgconfig:$WASM_POSIX_DEP_NODE_LIBFFI_DIR/lib/pkgconfig:$WASM_POSIX_DEP_KANDELO_FFI_ADAPTER_DIR/lib/pkgconfig:$WASM_POSIX_DEP_NODE_ICU_DIR/lib/pkgconfig"
export PKG_CONFIG_PATH="$PKG_CONFIG_LIBDIR"
(
    cd "$NODE_SOURCE"
    python3 configure.py --dest-cpu=wasm32 --dest-os=kandelo --cross-compiling \
        --without-bundled-v8 --without-inspector --without-node-snapshot \
        --shared-libuv --shared-libuv-includes="$WASM_POSIX_DEP_NODE_LIBUV_DIR/include" \
        --shared-libuv-libpath="$WASM_POSIX_DEP_NODE_LIBUV_DIR/lib" --with-intl=system-icu \
        --shared-ffi --shared-ffi-includes="$WASM_POSIX_DEP_NODE_LIBFFI_DIR/include" \
        --shared-ffi-libname=ffi,kandelo-ffi-adapter \
        --shared-openssl --shared-openssl-includes="$WASM_POSIX_DEP_NODE_OPENSSL_DIR/include" \
        --shared-openssl-libpath="$WASM_POSIX_DEP_NODE_OPENSSL_DIR/lib" --shared-openssl-libname=openssl \
        --shared-cares --shared-cares-includes="$WASM_POSIX_DEP_NODE_CARES_DIR/include" \
        --shared-cares-libpath="$WASM_POSIX_DEP_NODE_CARES_DIR/lib" \
        --shared-brotli --shared-brotli-includes="$WASM_POSIX_DEP_NODE_BROTLI_DIR/include" \
        --shared-brotli-libpath="$WASM_POSIX_DEP_NODE_BROTLI_DIR/lib" --shared-brotli-libname=brotli \
        --shared-nghttp2 --shared-nghttp2-includes="$WASM_POSIX_DEP_NODE_NGHTTP2_DIR/include" \
        --shared-nghttp2-libpath="$WASM_POSIX_DEP_NODE_NGHTTP2_DIR/lib" \
        --shared-simdjson --shared-simdjson-includes="$WASM_POSIX_DEP_NODE_SIMDJSON_DIR/include" \
        --shared-simdjson-libpath="$WASM_POSIX_DEP_NODE_SIMDJSON_DIR/lib"
    python3 "$SCRIPT_DIR/check-native-profile.py" "$NODE_SOURCE/config.gypi"
    # -k collects independent compiler/link failures across the entire graph.
    # Original registration, node_main.cc and node.cc remain authoritative.
    # The root Makefile's node recipe invokes the generated default 'all'
    # target, including unconsumed bundled libuv and test-tool targets. Select
    # the original GYP node target and its complete dependency closure instead.
    make -C out -k --output-sync=target -j"${WASM_POSIX_BUILD_JOBS:-8}" V=1 BUILDTYPE=Release node
)
NODE_PROGRAM="$NODE_SOURCE/out/Release/node"
if [ ! -f "$NODE_PROGRAM" ] || [ -L "$NODE_PROGRAM" ]; then
    echo "ERROR: original Node build did not produce out/Release/node." >&2
    exit 1
fi
# Only Node's full ICU data carries the legacy charset converters, such as
# Shift_JIS. Their absence means the engine's ICU won the link (see
# ICU_LINK_FLAGS) and TextDecoder would lose those encodings.
if ! LC_ALL=C grep -q -a 'ibm-943_P15A-2003\.cnv' "$NODE_PROGRAM"; then
    echo "ERROR: node linked SpiderMonkey's ICU data instead of Node's full ICU data." >&2
    exit 1
fi
source "$REPO_ROOT/scripts/install-local-binary.sh"
export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=auto install_local_binary "$PACKAGE_NAME" "$NODE_PROGRAM" "$OUTPUT_NAME"
