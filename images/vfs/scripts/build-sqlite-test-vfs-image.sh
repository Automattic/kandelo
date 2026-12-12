#!/usr/bin/env bash
# Build the SQLite upstream test image using a built testfixture and Tcl library.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
cd "$REPO_ROOT"

sqlite_dir="$REPO_ROOT/packages/registry/sqlite"
source_tree="${SQLITE_TEST_SOURCE_DIR:-$sqlite_dir/sqlite-full-src}"
tcl_runtime="${SQLITE_TEST_TCL_DIR:-$REPO_ROOT/packages/registry/tcl/tcl-install/lib/tcl8.6}"
sqlite3="${SQLITE_TEST_SQLITE3_WASM:-$sqlite_dir/sqlite-install/bin/sqlite3.wasm}"
testfixture="${SQLITE_TEST_TESTFIXTURE_WASM:-$sqlite_dir/bin/testfixture.wasm}"
output="${SQLITE_TEST_VFS_OUT:-$REPO_ROOT/apps/browser-demos/public/sqlite-test.kandelo-disk}"

[ -d "$source_tree/test" ] || { echo "SQLite staged full-source input omits test/: $source_tree" >&2; exit 1; }
[ -f "$tcl_runtime/init.tcl" ] || { echo "SQLite staged Tcl runtime-library input omits init.tcl: $tcl_runtime" >&2; exit 1; }

if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
  xtask=("$WASM_POSIX_XTASK_BIN")
else
  host_target="$(rustc -vV | awk '/^host: / {print $2}')"
  [ -n "$host_target" ] || { echo "ERROR: rustc did not report its host target" >&2; exit 1; }
  xtask=(cargo run --locked --quiet -p xtask --target "$host_target" --)
fi

resolve_binary="$REPO_ROOT/scripts/resolve-binary.sh"
bash_wasm="${SQLITE_TEST_BASH_WASM:-$("$resolve_binary" programs/bash/bash.wasm)}"
awk_wasm="${SQLITE_TEST_AWK_WASM:-$("$resolve_binary" programs/gawk.wasm)}"
dash="${SQLITE_TEST_DASH_WASM-$("$resolve_binary" programs/dash.wasm 2>/dev/null || true)}"
coreutils="${SQLITE_TEST_COREUTILS_WASM-$("$resolve_binary" programs/coreutils/coreutils.wasm 2>/dev/null || true)}"

manifest="images/vfs/manifests/products/sqlite-test.kandelo-manifest"
args=()
if [ -n "$dash" ]; then
  [ -s "$dash" ] || { echo "SQLite staged dash is empty: $dash" >&2; exit 1; }
  args+=(--manifest-fragment "$manifest#dash" --artifact "dash=$(realpath -- "$dash")")
fi
if [ -n "$coreutils" ]; then
  [ -s "$coreutils" ] || { echo "SQLite staged coreutils is empty: $coreutils" >&2; exit 1; }
  args+=(--manifest-fragment "$manifest#coreutils" --artifact "coreutils=$(realpath -- "$coreutils")"
    --manifest-fragment 'images/vfs/manifests/shell/coreutils-aliases.kandelo-manifest#aliases')
fi
for program in "$sqlite3" "$testfixture" "$bash_wasm" "$awk_wasm"; do
  [ -s "$program" ] || { echo "SQLite staged program is missing or empty: $program" >&2; exit 1; }
done

mkdir -p -- "$(dirname "$output")"
stage="$(mktemp -d "$(dirname "$output")/.sqlite-test-vfs.XXXXXX")"
trap 'rm -rf -- "$stage"' EXIT
# Official SQLite fixtures include tester.tcl and must match the built
# testfixture's feature limits. Apply changes to a private copy of the input.
if [ -f "$source_tree/test/tester.tcl" ]; then
  staged_source="$stage/sqlite-source"
  mkdir -p "$staged_source"
  if command -v rsync >/dev/null 2>&1; then
    rsync -a --exclude /testdir "$source_tree"/ "$staged_source"/
  else
    cp -R "$source_tree"/. "$staged_source"/
    rm -rf -- "$staged_source/testdir"
  fi
  chmod -R u+w "$staged_source"
  bash "$sqlite_dir/apply-test-source-patches.sh" "$staged_source"
  source_tree="$staged_source"
fi
disk="$stage/sqlite-test.kandelo-disk"
env -u SOURCE_DATE_EPOCH "${xtask[@]}" vfs-image build "$manifest#base" images/rootfs \
  ${args[@]+"${args[@]}"} --manifest-fragment "$manifest#sources" \
  --standalone-product --max-size "$((512 * 1024 * 1024))" --compress \
  --artifact "sqlite3=$(realpath -- "$sqlite3")" --artifact "testfixture=$(realpath -- "$testfixture")" \
  --artifact "bash=$(realpath -- "$bash_wasm")" --artifact "gawk=$(realpath -- "$awk_wasm")" \
  --artifact "sqlite-source=$(realpath -- "$source_tree")" --artifact "tcl-runtime=$(realpath -- "$tcl_runtime")" \
  -o "$disk"
node --import tsx scripts/check-image-layout.ts --build-reader "$disk"
mv -f -- "$disk" "$output"
