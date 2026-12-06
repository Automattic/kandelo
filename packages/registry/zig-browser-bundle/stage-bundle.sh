#!/usr/bin/env bash
# Stage the guest Zig compiler installation as a ZIP rooted for a /usr mount:
# bin/zig finds its standard library in ../lib/zig, as in upstream's install.
set -euo pipefail

if [ "$#" -ne 3 ]; then
    echo "usage: stage-bundle.sh <zig-install-prefix> <license> <output.zip>" >&2
    exit 2
fi

repo="$(cd "$(dirname "$0")/../../.." && pwd -P)"
install="$1"
license="$2"
output="$3"
stage="$(mktemp -d "$(dirname "$output")/zig-stage.XXXXXX")"
trap 'rm -rf "$stage"' EXIT

mkdir -p "$stage/bin" "$stage/lib" "$stage/share/licenses/zig"
cp "$install/bin/zig" "$stage/bin/zig"
cp -R "$install/lib/zig" "$stage/lib/zig"
cp "$license" "$stage/share/licenses/zig/LICENSE"

# These trees are the C and C++ sources and headers Zig compiles when it
# builds libc, libc++, libunwind or TSan for a target. This compiler is built
# without LLVM, so it cannot compile C objects (`zig cc` reports that Aro does
# not support that yet). C and C++ for the Kandelo target go through the guest
# C/C++ SDK, which also supplies the libc headers. Keep lib/include, which
# holds the compiler builtin headers used when translating C.
for tree in libc libcxx libcxxabi libunwind libtsan; do
    rm -rf "$stage/lib/zig/$tree"
done

source "$repo/scripts/wasm-artifact-guards.sh"
zig="$stage/bin/zig"
wasm_require_no_legacy_asyncify "$zig"
wasm_require_approved_reserved_env_imports "$zig"
wasm_require_fork_instrumentation_if_needed "$zig"
wasm_drop_compiler_facts "$zig"
abi="$(wasm_extract_abi_version "$zig")"
current_abi="$(wasm_current_abi_version "$repo")"
if [ "$abi" != "$current_abi" ]; then
    echo "stage-bundle.sh: bin/zig has ABI '$abi', expected $current_abi" >&2
    exit 1
fi
chmod 0755 "$zig"

bash "$repo/images/vfs/scripts/create-deterministic-zip.sh" "$stage" "$output"
