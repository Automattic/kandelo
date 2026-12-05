#!/usr/bin/env bash
set -euo pipefail
repo_root=${KANDELO_REPO:?set KANDELO_REPO to the repository root}
work=${LDC_FACTS_WORK:-$repo_root/.scratch/ldc-facts}  # holds src/ = patched LDC 1.43.0 source
cd "$repo_root"
if [[ ! -f "$work/ldc-build-facts/build.ninja" ]]; then
cmake -S "$work/src" -B "$work/ldc-build-facts" -G Ninja \
    -DCMAKE_BUILD_TYPE=Release -DD_COMPILER="${LDC_BOOTSTRAP_LDMD2:?set LDC_BOOTSTRAP_LDMD2}" \
    -DLLVM_CONFIG="${D_LLVM_PREFIX:?set D_LLVM_PREFIX}/bin/llvm-config" \
    -DLDC_BUILD_RUNTIME=OFF -DLDC_ENABLE_PLUGINS=OFF -DLDC_INSTALL_LTOPLUGIN=OFF >/dev/null
fi
cmake --build "$work/ldc-build-facts" --target ldc2 --parallel 12 2>&1 | grep -E "error|warning: .*kandelo|FAILED|^\[[0-9]+/[0-9]+\] Linking" | head -40
