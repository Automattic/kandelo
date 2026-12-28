#!/usr/bin/env bash
# Build libkandelo-continuation.a for the SDK inside Kandelo.
#
# WHY shell: it only runs the library's own recipe.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$REPO_ROOT/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$SCRIPT_DIR" wasm32
OUT="$KANDELO_PACKAGE_OUT_DIR"

CARGO_TARGET_DIR="$KANDELO_PACKAGE_WORK_DIR/target" \
    bash "$REPO_ROOT/sdk/kandelo/continuation/build-archive.sh" --out "$OUT/lib/libkandelo-continuation.a"
install -d "$OUT/include"
install -m644 "$REPO_ROOT/sdk/kandelo/continuation/continuation.h" "$OUT/include/kandelo-continuation.h"
