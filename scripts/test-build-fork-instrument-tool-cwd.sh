#!/usr/bin/env bash

# Resolver package builds run their recipes from extracted source trees. Prove
# the shared fork-instrument builder does not depend on inheriting the Kandelo
# repository as its current directory.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/kandelo-fork-tool-cwd.XXXXXX")"
trap 'rm -rf "$SCRATCH"' EXIT

# A fresh target directory forces cc-rs dependencies to compile. Reproduce the
# guest-recipe environment that previously passed Wasm flags to native SQLite.
export CARGO_TARGET_DIR="$SCRATCH/target"
export CC=wasm32-kandelo-cc CXX=wasm32-kandelo-c++
export AR=wasm32-kandelo-ar RANLIB=wasm32-kandelo-ranlib
export CFLAGS=-matomics CXXFLAGS=-matomics CPPFLAGS=-D__kandelo__=1 LDFLAGS=-Wl,--shared-memory

(
    cd "$SCRATCH"
    "$REPO_ROOT/scripts/build-fork-instrument-tool.sh"
)

test -x "$REPO_ROOT/tools/bin/wasm-fork-instrument"

# A pre-existing executable is not authoritative. Its content stamp binds it
# to the current source tree, and the public wrapper must rebuild a stale copy
# before executing it.
printf 'deliberately-stale\n' > \
    "$REPO_ROOT/tools/bin/wasm-fork-instrument.input-hash"
(
    cd "$SCRATCH"
    "$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" --help >/dev/null
)

# shellcheck source=fork-instrument-tool-input-hash.sh
source "$REPO_ROOT/scripts/fork-instrument-tool-input-hash.sh"
expected_hash="$(fork_instrument_tool_input_hash "$REPO_ROOT")"
IFS= read -r installed_hash < \
    "$REPO_ROOT/tools/bin/wasm-fork-instrument.input-hash"
test "$installed_hash" = "$expected_hash"

# Parallel callers that all find a stale tool must build it once. Without one
# lock across the build and the install, one caller's Cargo can delete
# the executable while another installs it.
printf 'deliberately-stale\n' > \
    "$REPO_ROOT/tools/bin/wasm-fork-instrument.input-hash"
callers=()
for caller in 1 2 3 4 5 6 7 8; do
    "$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" --help > "$SCRATCH/caller-$caller.log" 2>&1 &
    callers+=("$!")
done
for caller in "${callers[@]}"; do wait "$caller"; done
test "$(cat "$SCRATCH"/caller-*.log | grep -c '^==> Installed')" = 1

echo "fork-instrument builder is cwd-independent, isolates guest compiler flags, rejects stale tools, and builds once for parallel callers"
