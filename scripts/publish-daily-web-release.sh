#!/usr/bin/env bash
# Publish inert artifacts from the completed validation job. No candidate
# code is checked out or executed by this writer.
set -euo pipefail

candidate="${1:?missing tested SHA}"
assets="${2:?missing downloaded asset directory}"
repo="${GITHUB_REPOSITORY:?missing repository}"
[[ "$candidate" =~ ^[0-9a-f]{40}$ ]]
tag=$(jq -er --arg candidate "$candidate" '
    select(.commit == $candidate) | .tag |
    select(test("^kandelo-abi[0-9]+-host[0-9]+-[0-9]{8}-[0-9]{4}-[0-9a-f]{12}-[0-9]+-[0-9]+$"))
' "$assets/build.json")

shopt -s nullglob
parts=("$assets"/kandelo-web.tar.zst.part-*)
[ "${#parts[@]}" -gt 0 ]
files=("${parts[@]}" "$assets/build.json" "$assets/SHA256SUMS")
(
    cd "$assets"
    # Recompute the expected checksums from the fixed set of filenames.
    # Do not use untrusted artifact text as input paths.
    sha256sum kandelo-web.tar.zst.part-* | cmp -s - SHA256SUMS
)

if ! gh release view "$tag" --repo "$repo" --json tagName >/dev/null; then
    gh release create "$tag" --repo "$repo" --draft --latest=false \
        --target "$candidate" --title "Kandelo tested build $tag" \
        --notes "Built from $candidate. Validation: $GITHUB_SERVER_URL/$repo/actions/runs/$GITHUB_RUN_ID"
fi
release=$(gh release view "$tag" --repo "$repo" --json databaseId,isDraft,targetCommitish)
id=$(jq -er --arg candidate "$candidate" 'select(.targetCommitish == $candidate) | .databaseId' <<<"$release")
draft=$(jq -r '.isDraft' <<<"$release")

read_assets() {
    gh api --paginate --slurp "repos/$repo/releases/$id/assets?per_page=100" | jq -e 'add'
}

# Upload only absent assets. This makes retrying a partial upload safe and
# verifies an existing immutable release instead of overwriting it.
published_assets=$(read_assets)
for file in "${files[@]}"; do
    name="${file##*/}"
    digest=$(sha256sum "$file" | cut -d' ' -f1)
    if jq -e --arg name "$name" 'any(.[]; .name == $name)' <<<"$published_assets" >/dev/null; then
        jq -e --arg name "$name" --arg digest "sha256:$digest" \
            'any(.[]; .name == $name and .digest == $digest and .state == "uploaded")' \
            <<<"$published_assets" >/dev/null
    else
        [ "$draft" = true ]
        gh release upload "$tag" --repo "$repo" "$file"
    fi
done

published_assets=$(read_assets)
jq -e --argjson count "${#files[@]}" 'length == $count' <<<"$published_assets" >/dev/null
for file in "${files[@]}"; do
    digest=$(sha256sum "$file" | cut -d' ' -f1)
    jq -e --arg name "${file##*/}" --arg digest "sha256:$digest" \
        'any(.[]; .name == $name and .digest == $digest and .state == "uploaded")' \
        <<<"$published_assets" >/dev/null
done
if [ "$draft" = true ]; then
    gh release edit "$tag" --repo "$repo" --draft=false --latest=false
fi

# The setting is repository-wide. Check the resulting release and exact tag
# before giving branch promotion the go-ahead.
gh api "repos/$repo/releases/$id" --jq '.' |
    jq -e --arg tag "$tag" '.tag_name == $tag and .draft == false and .immutable == true' >/dev/null
gh api "repos/$repo/git/ref/tags/$tag" |
    jq -e --arg candidate "$candidate" '.object.type == "commit" and .object.sha == $candidate' >/dev/null
printf 'Immutable web release: %s/%s/releases/tag/%s\n' "$GITHUB_SERVER_URL" "$repo" "$tag" |
    tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
