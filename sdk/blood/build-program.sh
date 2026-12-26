#!/usr/bin/env bash
# Build a Blood executable for Kandelo from the repository dev shell.
#
# usage: sdk/blood/build-program.sh <blood> <output.wasm> <entry> [blood build options...]
#
# <blood> is the Blood compiler built with blood-0.0.23-kandelo.patch. Run the
# script in the Blood project directory. The compiler emits an LLVM IR bundle,
# the Kandelo C SDK compiles and links it, then the executable receives fork
# instrumentation and the program ABI stamp, as every Kandelo executable does.
#
# WHY shell: this is a thin entry point that runs the Blood compiler and the
# Rust SDK tools in sequence. It holds no build policy of its own.
set -euo pipefail

if [ "$#" -lt 3 ]; then
    sed -n '4p' "$0" >&2
    exit 2
fi

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
blood=$1
output=$2
shift 2
source "$REPO_ROOT/sdk/activate.sh"
source "$REPO_ROOT/scripts/abi-contract-stamp.sh"

temporary=$(mktemp -d "$(dirname "$output")/.kandelo-blood.XXXXXXXX")
trap 'rm -rf -- "$temporary"' EXIT

"$blood" build "$@" --target wasm32-unknown-kandelo --emit ir -o "$temporary/ir"
read -r -a cflags < <(sed -n 's/^cflags: //p' "$temporary/ir/MANIFEST.txt")
for unit in "$temporary"/ir/[0-9]*.ll; do
    wasm32posix-cc -c "${cflags[@]}" "$unit" -o "$unit.o"
done
wasm32posix-cc -o "$temporary/program.wasm" "$temporary"/ir/*.o -lm
"$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" "$temporary/program.wasm" -o "$temporary/guest.wasm"
abi_contract_stamp_prepare
abi_contract_stamp "$temporary/guest.wasm"
mv -- "$temporary/guest.wasm" "$output"
