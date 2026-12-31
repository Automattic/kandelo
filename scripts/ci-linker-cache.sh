#!/usr/bin/env bash
# Build a flake output and write the parts of it that no public binary cache
# has (our linker, our wasm-opt) into a directory, as a Nix binary cache.
# .github/workflows/linker-cache.yml keeps that directory for the PR checks.
#
#   scripts/ci-linker-cache.sh <directory> <flake output or store path>
#
# WHY a shell script: it runs before Rust is there, and only calls Nix.
set -euo pipefail
directory="$1"
output="$(nix build --no-link --print-out-paths "$2")"
# Nix marks a path that this machine built, and did not download, "ultimate".
own="$(nix path-info --recursive --sigs "$output" | awk '/[[:space:]]ultimate([[:space:]]|$)/ { print $1 }')"
[ -n "$own" ] || { echo "$0: nothing in $output was built here" >&2; exit 1; }
mkdir -p "$directory"
# shellcheck disable=SC2086 # one store path per word
nix copy --to "file://$(cd "$directory" && pwd)?compression=zstd" $own
# The copy has everything these paths refer to. Keep only the paths themselves;
# Nix gets the rest where it always does.
keep="$(for path in $own; do name="${path##*/}"; echo "${name%%-*}"; done)"
for info in "$directory"/*.narinfo; do
    if ! grep -qx "$(basename "$info" .narinfo)" <<<"$keep"; then
        rm "$directory/$(sed -n 's/^URL: //p' "$info")" "$info"
    fi
done
printf '%s\n' "$own"
du -sh "$directory"
