#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/dependency" "$work/tools"
cp abi/program-fixtures/v57/echo.wasm "$work/dependency/node.wasm"
printf '#!/usr/bin/env bash\nexit 99\n' > "$work/tools/cargo"
chmod +x "$work/tools/cargo"
export PATH="$work/tools:$PATH"
export KANDELO_XTASK_BIN="$root/target/$(rustc -vV | awk '/^host/ {print $2}')/debug/xtask"
for package in node; do
    mkdir -p "$work/$package/work" "$work/$package/out"
    KANDELO_DEP_NAME="$package" \
    KANDELO_DEP_WORK_DIR="$work/$package/work" \
    KANDELO_DEP_OUT_DIR="$work/$package/out" \
    KANDELO_DEP_SPIDERMONKEY_NODE_DIR="$work/dependency" \
    KANDELO_INSTALL_OUTPUT_METADATA='[{"source_artifact":"node.wasm","mirror_path":"node.wasm","fork_instrumentation":"auto"}]' \
        bash packages/registry/node/build-node-alias.sh
    cmp "$work/dependency/node.wasm" "$work/$package/out/node.wasm"
    test "$(find "$work/$package/out" -type f | wc -l | tr -d ' ')" = 1
done
export KANDELO_DEP_WORK_DIR="$work/refused/work"
export KANDELO_DEP_OUT_DIR="$work/refused/out"
export KANDELO_DEP_NAME=node
export KANDELO_INSTALL_OUTPUT_METADATA='[{"source_artifact":"node.wasm","mirror_path":"node.wasm","fork_instrumentation":"auto"}]'
mkdir -p "$KANDELO_DEP_WORK_DIR" "$KANDELO_DEP_OUT_DIR"
for refusal in missing-dependency missing-output unknown-package unsupported-arch; do
    if (
        export KANDELO_DEP_SPIDERMONKEY_NODE_DIR="$work/dependency"
        case "$refusal" in
            missing-dependency) unset KANDELO_DEP_SPIDERMONKEY_NODE_DIR ;;
            missing-output) export KANDELO_DEP_SPIDERMONKEY_NODE_DIR="$work/missing" ;;
            unknown-package) export KANDELO_DEP_NAME=unexpected ;;
            unsupported-arch) export KANDELO_DEP_TARGET_ARCH=wasm64 ;;
        esac
        bash packages/registry/node/build-node-alias.sh
    ) > "$work/$refusal.log" 2>&1; then
        echo "unexpected staging success: $refusal" >&2
        exit 1
    fi
    test ! -e "$KANDELO_DEP_OUT_DIR/node.wasm"
done
cmp abi/program-fixtures/v57/echo.wasm "$work/dependency/node.wasm"
echo 'Node package alias staging: PASS'
