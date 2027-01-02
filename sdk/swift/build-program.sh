#!/usr/bin/env bash
# Build a Swift executable for Kandelo from the repository dev shell.
#
# usage: sdk/swift/build-program.sh <swift-bin-dir> <stdlib-usr> <libcxx-package-dir> \
#            <output.wasm> <swiftc inputs and options...>
#
# <swift-bin-dir> holds the patched host swiftc. <stdlib-usr> is the install
# tree that build-stdlib.sh printed. The executable links through the Kandelo
# C SDK, then receives fork instrumentation and the program ABI stamp, as
# every Kandelo executable does.
set -euo pipefail

if [ "$#" -lt 5 ]; then
    sed -n '4,5p' "$0" >&2
    exit 2
fi

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
swift_bin=$(cd "$1" && pwd)
stdlib=$(cd "$2" && pwd)
libcxx=$(cd "$3" && pwd)
output=$4
shift 4
source "$REPO_ROOT/sdk/activate.sh"
source "$REPO_ROOT/scripts/abi-contract-stamp.sh"

static_dir="$stdlib/lib/swift_static/kandelo"
temporary=$(mktemp -d "$(dirname "$output")/.kandelo-swift.XXXXXXXX")
trap 'rm -rf -- "$temporary"' EXIT

# The Kandelo stdlib does not yet include Concurrency or string processing.
"$swift_bin/swiftc" -c -wmo -o "$temporary/program.o" \
    -target wasm32-unknown-kandelo-musl \
    -sdk "$REPO_ROOT/sysroot" \
    -resource-dir "$stdlib/lib/swift" \
    @"$REPO_ROOT/sdk/swift/swiftc-target.args" \
    -Xfrontend -disable-implicit-concurrency-module-import \
    -Xfrontend -disable-implicit-string-processing-module-import \
    "$@"
wasm32-kandelo-cc -pthread -o "$temporary/program.wasm" "$temporary/program.o" \
    "$static_dir/wasm32/swiftrt.o" \
    -L"$static_dir" -L"$libcxx/lib" @"$static_dir/static-executable-args.lnk"
"$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" "$temporary/program.wasm" -o "$temporary/guest.wasm"
abi_contract_stamp_prepare
abi_contract_stamp "$temporary/guest.wasm"
mv -- "$temporary/guest.wasm" "$output"
