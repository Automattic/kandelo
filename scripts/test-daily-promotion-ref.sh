#!/usr/bin/env bash
set -euo pipefail

ref_script="$(cd "$(dirname "$0")" && pwd)/daily-promotion-ref.sh"
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
unset GITHUB_OUTPUT
git init --quiet --bare "$scratch/remote.git"
git init --quiet --initial-branch=main "$scratch/work"
cd "$scratch/work"
git config user.name 'Daily promotion fixture'
git config user.email 'daily-promotion@example.invalid'
git commit --quiet --allow-empty -m base
initial=$(git rev-parse HEAD)
git remote add origin "$scratch/remote.git"
git push --quiet origin HEAD:main HEAD:develop
bash "$ref_script" capture origin | grep -qx result=already-contained

git commit --quiet --allow-empty -m 'candidate base'
intermediate=$(git rev-parse HEAD)
git commit --quiet --allow-empty -m 'tested tip'
tested=$(git rev-parse HEAD)
git push --quiet origin HEAD:develop
bash "$ref_script" capture origin | grep -qx "candidate=$tested"

git commit --quiet --allow-empty -m 'untested develop update'
future=$(git rev-parse HEAD)
git push --quiet origin HEAD:develop

# Move main after the script checks ancestry and Git learns the advertised
# ref. Both updates would be fast-forwards, so the lease must reject the race.
cat > .git/hooks/pre-push <<EOF
#!/bin/sh
git --git-dir="$scratch/remote.git" update-ref refs/heads/main "$intermediate" "$initial"
EOF
chmod +x .git/hooks/pre-push
if bash "$ref_script" promote origin "$tested"; then
    echo "Promotion ignored a concurrent main update" >&2
    exit 1
fi
test "$(git ls-remote origin refs/heads/main | cut -f1)" = "$intermediate"
rm .git/hooks/pre-push

bash "$ref_script" promote origin "$tested" | grep -qx result=promoted
test "$(git ls-remote origin refs/heads/main | cut -f1)" = "$tested"
test "$(git ls-remote origin refs/heads/develop | cut -f1)" = "$future"
bash "$ref_script" promote origin "$tested" | grep -qx result=already-contained

git switch --quiet --detach "$tested"
git commit --quiet --allow-empty -m 'main fix'
diverged=$(git rev-parse HEAD)
git push --quiet origin HEAD:main
if bash "$ref_script" capture origin || bash "$ref_script" promote origin "$future"; then
    echo "Accepted a divergent candidate" >&2
    exit 1
fi
test "$(git ls-remote origin refs/heads/main | cut -f1)" = "$diverged"

git push --quiet --force origin "$initial:develop"
if bash "$ref_script" promote origin "$tested"; then
    echo "Accepted a candidate removed from develop" >&2
    exit 1
fi
test "$(git ls-remote origin refs/heads/main | cut -f1)" = "$diverged"
