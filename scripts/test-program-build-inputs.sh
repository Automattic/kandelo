#!/usr/bin/env bash
# The test programs' input digest (scripts/program-build-inputs.sh), on a
# small Git checkout: it must change with every source and sysroot it covers,
# ignore the build outputs that share those trees, and decide run.sh's
# has_programs freshness through the shared stamp check.
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
test_root="$(mktemp -d)"
trap 'rm -rf "$test_root"' EXIT
fail() { echo "test-program-build-inputs: $*" >&2; exit 1; }

repo="$test_root/repo"
mkdir -p "$repo/scripts" "$repo/programs" "$repo/examples" "$repo/sysroot" "$repo/sysroot64"
cp "$REPO_ROOT/scripts/program-build-inputs.sh" "$REPO_ROOT/scripts/build-step-input-hash.sh" "$repo/scripts/"
printf 'int main(void) { return 0; }\n' > "$repo/programs/one.c"
printf 'int main(void) { return 1; }\n' > "$repo/examples/two.c"
printf 'wasm32\n' > "$repo/sysroot/.kandelo-musl.input-hash"
printf 'wasm64\n' > "$repo/sysroot64/.kandelo-musl.input-hash"
git -C "$repo" init -q
printf '*.wasm\nsysroot/\nsysroot64/\nlocal-binaries/\n' > "$repo/.gitignore"
git -C "$repo" add -A
git -C "$repo" -c user.name=test -c user.email=test@invalid commit -qm fixture

digest() { bash -c 'source "$1/scripts/program-build-inputs.sh"; program_build_input_hash "$1"' _ "$repo"; }
base="$(digest)"
[ "$(digest)" = "$base" ] || fail "the digest is not stable"

printf 'built\n' > "$repo/examples/two.wasm"
printf 'built\n' > "$repo/programs/one.wasm.linked"
[ "$(digest)" = "$base" ] || fail "a build output changed the digest"

printf '/* edited */\n' >> "$repo/programs/one.c"
[ "$(digest)" != "$base" ] || fail "an edited program source kept the digest"
git -C "$repo" checkout -q -- programs/one.c

printf 'int x;\n' > "$repo/programs/new.c"
[ "$(digest)" != "$base" ] || fail "an untracked program source kept the digest"
rm "$repo/programs/new.c"

printf 'wasm32 rebuilt\n' > "$repo/sysroot/.kandelo-musl.input-hash"
[ "$(digest)" != "$base" ] || fail "a changed sysroot kept the digest"
printf 'wasm32\n' > "$repo/sysroot/.kandelo-musl.input-hash"
[ "$(digest)" = "$base" ] || fail "restored inputs did not restore the digest"

# has_programs' decision: current only with a stamp of the present inputs.
source "$repo/scripts/program-build-inputs.sh"
stamp="$repo/$PROGRAM_BUILD_INPUT_STAMP"
if build_step_is_current "$stamp" "$stamp" "$base"; then fail "a missing stamp counted as current"; fi
mkdir -p "$(dirname "$stamp")"
write_build_stamp "$stamp" "$base"
build_step_is_current "$stamp" "$stamp" "$(digest)" || fail "a current stamp was rejected"
printf '/* edited */\n' >> "$repo/examples/two.c"
if build_step_is_current "$stamp" "$stamp" "$(digest)"; then fail "a stamp from before a source edit counted as current"; fi

echo 'test-program-build-inputs: ok'
