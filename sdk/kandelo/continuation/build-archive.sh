#!/usr/bin/env bash
# Builds the guest-local continuation provider (src/lib.rs) as the wasm32
# static library C and D programs link: libkandelo-continuation.a.
#
# The archive carries its own core and compiler_builtins, built for the
# Kandelo no_std target (sdk/rust/wasm32-unknown-kandelo.json) so its objects
# agree with the SDK's C objects on the shared-memory features (+atomics,
# +bulk-memory, +mutable-globals), as crates/kandelo-gl/build-archive.sh
# does for the GL driver.
#
# Usage (inside scripts/dev-shell.sh):
#   CARGO_TARGET_DIR=DIR bash sdk/kandelo/continuation/build-archive.sh --out FILE
#
# Source and target paths are remapped, so the bytes do not depend on where
# the checkout or the target directory is.
set -euo pipefail
command -v cargo >/dev/null || { echo "cargo not on PATH; run inside scripts/dev-shell.sh" >&2; exit 1; }

PROVIDER="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd "$PROVIDER/../../.." && pwd -P)"
cd "$REPO_ROOT"
[ "$#" = 2 ] && [ "$1" = --out ] || { echo "usage: $0 --out FILE" >&2; exit 2; }
ARTIFACT="$2"
: "${CARGO_TARGET_DIR:?--out needs CARGO_TARGET_DIR}"

# WHY merge-functions=disabled: LLVM may replace a function whose body
# equals another's with an alias or a call to it. Each provider function is
# a separate wasm export that the instrumenter resolves by name and kind.
printf -v CARGO_ENCODED_RUSTFLAGS '%s\037%s\037%s' \
    "--remap-path-prefix=$REPO_ROOT=/kandelo/source" \
    "--remap-path-prefix=$CARGO_TARGET_DIR=/kandelo/build" \
    "-Zmerge-functions=disabled"
export CARGO_ENCODED_RUSTFLAGS

cargo rustc --locked --profile continuation -p kandelo-continuation --lib \
    -Z json-target-spec -Z build-std=core,compiler_builtins \
    --target sdk/rust/wasm32-unknown-kandelo.json
SOURCE="$CARGO_TARGET_DIR/wasm32-unknown-kandelo/continuation/libkandelo_continuation.a"

# The archive must define exactly the C API in continuation.h and the
# provider's private symbols, each provider symbol with its
# __kandelo_local_continuation_* export. A missing one fails the program's
# link or the instrumenter; a stray global could collide with the program.
EXPECTED="$(sort <<'SYMBOLS'
__kandelo_continuation_clear_reference
__kandelo_continuation_commit
__kandelo_continuation_dispatch
__kandelo_continuation_dispatch_finish
__kandelo_continuation_leave
__kandelo_continuation_next
__kandelo_continuation_peek
__kandelo_continuation_reserve
__kandelo_continuation_reserve_library
__kandelo_continuation_resolve_sites
__kandelo_continuation_resume_peek
__kandelo_continuation_resume_sites
__kandelo_continuation_restored
__kandelo_continuation_rewind_begin
__kandelo_continuation_rewind_end
__kandelo_continuation_set_sites_map
__kandelo_continuation_sites_map
__kandelo_continuation_track_reference
__kandelo_continuation_unwind_begin
__kandelo_continuation_unwind_end
__kandelo_continuation_vector_append
__kandelo_continuation_vector_begin
__kandelo_continuation_vector_finish
__kandelo_continuation_vector_get
kandelo_continuation_create
kandelo_continuation_destroy
kandelo_continuation_enter
kandelo_continuation_suspend
kandelo_continuation_visit_saved
SYMBOLS
)"
MEMBER="$(llvm-ar t "$SOURCE" | grep -v compiler_builtins)"
[ "$(wc -l <<<"$MEMBER")" -eq 1 ] || { echo "error: expected one provider object in $SOURCE, found: $MEMBER" >&2; exit 1; }
DEFINED="$(llvm-nm --defined-only --extern-only "$SOURCE" 2>/dev/null \
    | sed -n "/^$MEMBER:\$/,/^\$/s/^[0-9a-f]* [A-Z] //p" | sort)"
if [ "$DEFINED" != "$EXPECTED" ]; then
    echo "error: $SOURCE does not define exactly the continuation symbols:" >&2
    { diff <(echo "$EXPECTED") <(echo "$DEFINED") || true; } | sed -n 's/^</  missing:/p; s/^>/  extra:/p' >&2
    exit 1
fi

mkdir -p "$(dirname "$ARTIFACT")"
cp "$SOURCE" "$ARTIFACT.next"
mv "$ARTIFACT.next" "$ARTIFACT"
echo "$ARTIFACT: $(wc -c < "$ARTIFACT" | tr -d ' ') bytes"
