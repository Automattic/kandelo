#!/usr/bin/env bash
# Wrap normal package outputs for the lazy Zstandard archive reader.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
source_dir="$1"
name="${WASM_POSIX_DEP_NAME:?resolver must provide the package name}"
if [[ "${WASM_POSIX_DEP_TARGET_ARCH:-}" != wasm32 ]]; then
    echo "$name requires wasm32 package outputs" >&2
    exit 2
fi
source "$repo/scripts/package-build-roots.sh"
kandelo_package_prepare_build_roots "$repo/packages/registry/$name" wasm32
source "$repo/scripts/install-local-binary.sh"
export WASM_POSIX_INSTALL_LOCAL_MIRROR=0
export WASM_POSIX_INSTALL_FORK_INSTRUMENTATION=disabled

artifacts="$(node --input-type=module -e '
  const outputs = JSON.parse(process.env.WASM_POSIX_INSTALL_OUTPUT_METADATA);
  for (const output of outputs) {
    const name = output.source_artifact;
    if (typeof name !== "string" || !/^[a-zA-Z0-9_-]+\.wasm\.zst$/.test(name)) {
      throw new Error(`Unexpected compressed Wasm output: ${name}`);
    }
    console.log(name);
  }
')"
test -n "$artifacts"
while IFS= read -r artifact; do
    input="$source_dir/${artifact%.zst}"
    output="$WASM_POSIX_DEP_WORK_DIR/$artifact"
    zstd -q -19 -o "$output" -- "$input"
    install_local_binary "$name" "$output" "$artifact"
done <<< "$artifacts"
