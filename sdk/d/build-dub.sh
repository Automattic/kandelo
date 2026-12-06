#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 5 ]]; then
    printf 'Usage: %s <D SDK directory> <output.wasm> <libcurl package> <openssl package> <zlib package>\n' "$0" >&2
    exit 2
fi

sdk_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$sdk_dir/../.." && pwd)"
sdk="$(cd "$1" && pwd)"
output="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"
libcurl="$(cd "$3" && pwd)"
openssl="$(cd "$4" && pwd)"
zlib="$(cd "$5" && pwd)"
work="$(mktemp -d "$(dirname "$output")/.kandelo-dub-source.XXXXXXXX")"
trap 'rm -rf -- "$work"' EXIT

cd "$REPO_ROOT"
source sdk/activate.sh
source scripts/package-build-roots.sh
source sdk/d/lib.sh
# The resolver stages the pinned DUB source, as it does for the
# d-browser-bundle package.
kandelo_package_stage_source_dependency dub-source "$work/dub" "$work"
kandelo_d_build_dub "$sdk" "$work/dub" "$output" "$libcurl" "$openssl" "$zlib"
