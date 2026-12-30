#!/usr/bin/env bash
# One package owns the engine adapter and the complete standard Node executable.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
: "${KANDELO_DEP_WORK_DIR:?build through the normal resolver}"
: "${KANDELO_DEP_OUT_DIR:?build through the normal resolver}"
if [ "${KANDELO_DEP_NAME:?}" != spidermonkey-node ] || \
   [ "${KANDELO_DEP_TARGET_ARCH:-wasm32}" != wasm32 ]; then
    echo 'ERROR: unexpected Node package/architecture' >&2; exit 2
fi
if [ "$#" -gt 0 ]; then
    # The unshipped native companion replaces main without changing Node flags.
    [ "$#" = 1 ] && [ "$1" = --native-lifetime-test ] && \
        [ -n "${KANDELO_NATIVE_TEST_DIR:-}" ] || { echo 'ERROR: unexpected internal build argument' >&2; exit 2; }
fi
source "$REPO_ROOT/sdk/activate.sh"
CORE="${KANDELO_DEP_SPIDERMONKEY_CORE_DIR:?}"
KANDELO_SYSROOT="$(kandelo_package_prepare_private_sysroot node-core "$REPO_ROOT/sysroot" \
    libcxx node-libuv v8-tracing node-libffi kandelo-ffi-adapter)"
export KANDELO_SYSROOT
NODE_SOURCE="$KANDELO_DEP_WORK_DIR/node-source"
kandelo_package_stage_source_dependency node-core-source "$NODE_SOURCE" "$KANDELO_DEP_WORK_DIR"
BRIDGE="$KANDELO_DEP_WORK_DIR/node-engine-bridge"
python3 "$SCRIPT_DIR/bridge/build-bridge.py" --repository "$REPO_ROOT" \
    --work "$KANDELO_DEP_WORK_DIR/native-bridge" --node-source "$NODE_SOURCE" \
    --core "$CORE" --libcxx "${KANDELO_DEP_LIBCXX_DIR:?}" \
    --libuv "${KANDELO_DEP_NODE_LIBUV_DIR:?}" --tracing "${KANDELO_DEP_V8_TRACING_DIR:?}" \
    --output "$BRIDGE"
# The adapter is this recipe's own build output, installed only in its private
# sysroot. It is not a separate package or an independently exported SDK.
cp -R "$BRIDGE/include/." "$KANDELO_SYSROOT/include/"
cp -R "$BRIDGE/lib/." "$KANDELO_SYSROOT/lib/"
# Only the adapter compiles against SpiderMonkey headers in the core package.
cp "$CORE/lib/libmozjs-153.a" "$CORE/lib/libjsrust.a" "$KANDELO_SYSROOT/lib/"
export KANDELO_NODE_ENGINE_CONFIGURATION="$KANDELO_DEP_WORK_DIR/node-engine-configuration"
python3 "$SCRIPT_DIR/check-engine-sdk.py" \
    --core "$CORE" --bridge "$BRIDGE" \
    --tracing "$KANDELO_DEP_V8_TRACING_DIR" --sysroot "$KANDELO_SYSROOT" \
    --output "$KANDELO_NODE_ENGINE_CONFIGURATION"
bash "$SCRIPT_DIR/build-node-profile.sh"
