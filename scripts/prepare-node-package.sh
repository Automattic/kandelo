#!/usr/bin/env bash
set -euo pipefail

# WHY shell: a thin prepack entry point. It runs the binary resolver and
# copies its result.

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
NODE_WASM_DIR="$REPO_ROOT/host/node/wasm"
mkdir -p "$NODE_WASM_DIR"

# An installed package finds these files by name, with no index beside them:
# what it holds is fixed here. If it ever carries program packages, check here
# that each one is complete.
rm -f "$NODE_WASM_DIR/program-packages.json"

# The resolver names the kernel every source-checkout host runs, and fails
# when none is built, so a package never ships without its kernel.
rm -f "$NODE_WASM_DIR/kernel.wasm"
cp "$("$REPO_ROOT/scripts/resolve-binary.sh" kernel.wasm)" "$NODE_WASM_DIR/kernel.wasm"
