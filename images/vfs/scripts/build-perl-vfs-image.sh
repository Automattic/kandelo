#!/usr/bin/env bash
# Build the retired standalone Perl standard-library image.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
cd "$REPO_ROOT"
output="${1:-apps/browser-demos/public/perl.kandelo-disk}"

if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
  xtask=("$WASM_POSIX_XTASK_BIN")
else
  host_target="$(rustc -vV | awk '/^host: / {print $2}')"
  [ -n "$host_target" ] || { echo "ERROR: rustc did not report its host target" >&2; exit 1; }
  xtask=(cargo run --locked --quiet -p xtask --target "$host_target" --)
fi

mkdir -p -- "$(dirname "$output")"
stage="$(mktemp -d "$(dirname "$output")/.perl-vfs.XXXXXX")"
stage="$(realpath -- "$stage")"
trap 'rm -rf -- "$stage"' EXIT
if [ -n "${PERL_SOURCE_DIR:-}" ]; then
  source_root="$PERL_SOURCE_DIR"
else
  node --import tsx --input-type=module -e '
    import { writeFileSync } from "node:fs";
    import { join } from "node:path";
    import { ensureSourceExtract } from "./images/vfs/scripts/source-extract-helper.ts";
    const localSource = join(process.cwd(), "packages/registry/perl/perl-src");
    writeFileSync(process.argv[1], ensureSourceExtract("perl", process.cwd(), localSource));
  ' "$stage/source-path"
  source_root="$(cat "$stage/source-path")"
fi

"${xtask[@]}" vfs-image prepare-perl-source "$source_root" "$stage/stdlib"
disk="$stage/perl.kandelo-disk"
env -u SOURCE_DATE_EPOCH "${xtask[@]}" vfs-image build images/vfs/manifests/perl.kandelo-manifest images/rootfs \
  --standalone-product --max-size "$((16 * 1024 * 1024))" --compress \
  --artifact "perl-stdlib=$stage/stdlib" -o "$disk"
node --import tsx scripts/check-image-layout.ts --build-reader "$disk"
mv -f -- "$disk" "$output"
