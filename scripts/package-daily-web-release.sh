#!/usr/bin/env bash
set -euo pipefail

candidate="${1:?missing candidate}"
out="${2:?missing output directory}"
test "$(git rev-parse HEAD)" = "$candidate"
test -f apps/browser-demos/dist/index.html
test -d apps/browser-demos/dist/vfs-groups
test -f apps/browser-demos/dist/signalling/piplet.php

mkdir "$out"
time=$(date -u +%Y%m%d-%H%M)
abi=$(jq -er '.abi_version | numbers' abi/snapshot.json)
host=$(jq -er '.host_adapter.manifest.required_host_adapter_version | numbers' abi/snapshot.json)
app=$(jq -er '.version | strings' apps/browser-demos/package.json)
host_package=$(jq -er '.version | strings' host/package.json)
tag="kandelo-abi$abi-host$host-$time-${candidate:0:12}-${GITHUB_RUN_ID:?}-${GITHUB_RUN_ATTEMPT:?}"

# GitHub caps each release asset at 2 GiB. Split the stream without keeping
# another full archive on the runner. Numbered names give extraction order.
tar --dereference -C apps/browser-demos/dist -cf - . |
    zstd -T2 -q |
    split -b 1900M -d -a 3 - "$out/kandelo-web.tar.zst.part-"

(
    cd "$out"
    sha256sum kandelo-web.tar.zst.part-* > SHA256SUMS
)
jq -n \
    --arg tag "$tag" --arg commit "$candidate" --arg built_utc "$time" \
    --argjson abi "$abi" --argjson host_adapter_version "$host" \
    --arg app_version "$app" --arg host_package_version "$host_package" \
    --arg rust "$(rustc --version)" --arg node "$(node --version)" \
    --arg run "$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID" \
    '{tag: $tag, commit: $commit, built_utc: $built_utc, abi: $abi,
      host_adapter_version: $host_adapter_version, app_version: $app_version,
      host_package_version: $host_package_version, rust: $rust, node: $node,
      validation_run: $run, serve_at: "/"}' > "$out/build.json"
