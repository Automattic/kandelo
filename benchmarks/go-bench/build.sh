#!/usr/bin/env bash
# Build benchmarks/wasm/go-bench.wasm with the Kandelo Go toolchain at
# $KANDELO_GO_ROOT (docs/go.md says how to create one).
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
repo_root="$(cd ../.. && pwd -P)"
out="$repo_root/benchmarks/wasm/go-bench.wasm"
mkdir -p "$(dirname "$out")"
# main.go refers to runtime.usleep, which the linker otherwise refuses.
"$repo_root/sdk/bin/wasm32-kandelo-go" build -trimpath -ldflags=-checklinkname=0 -o "$out" .
echo "Built $out"
