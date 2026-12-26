#!/usr/bin/env bash
#
# Print the file that serves each resolver path, one per line, or explain why
# one cannot be served. The rules are in crates/artifact-resolver.
#
# Usage:
#   scripts/resolve-binary.sh kernel.wasm
#   scripts/resolve-binary.sh programs/dash.wasm programs/bash/bash.wasm
#   scripts/resolve-binary.sh --browser-rootfs
#   scripts/resolve-binary.sh --check-candidates PATH...   (any of them exists)

set -euo pipefail

if [ $# -eq 0 ] || [ "$1" = "-h" ] || [ "$1" = "--help" ]; then
    sed -n '3,10p' "$0"
    exit 0
fi
repo_root="$(cd "$(dirname "$0")/.." && pwd -P)"
xtask="$(bash "$repo_root/scripts/prepare-xtask.sh")"
exec "$xtask" resolve-artifacts --source-repo-root "$repo_root" "$@"
