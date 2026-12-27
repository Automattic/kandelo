#!/usr/bin/env bash
# Capture a candidate or advance main to the tested candidate. Test results
# are enforced by the caller, which never passes a branch name as evidence.
set -euo pipefail

operation="${1:?usage: daily-promotion-ref.sh capture|promote REMOTE [TESTED_SHA]}"
remote="${2:?missing remote}"
tested="${3:-}"

git fetch --atomic --no-tags "$remote" \
    +refs/heads/main:refs/kandelo-daily/main \
    +refs/heads/develop:refs/kandelo-daily/develop
main=$(git rev-parse refs/kandelo-daily/main)
develop=$(git rev-parse refs/kandelo-daily/develop)

case "$operation" in
    capture) tested="$develop" ;;
    promote)
        if ! [[ "$tested" =~ ^[0-9a-f]{40}$ ]]; then
            echo "Promotion needs the full tested commit SHA" >&2
            exit 2
        fi
        if ! git merge-base --is-ancestor "$tested" "$develop"; then
            echo "The tested commit is no longer on develop" >&2
            exit 1
        fi
        ;;
    *) echo "Unknown operation: $operation" >&2; exit 2 ;;
esac

if git merge-base --is-ancestor "$tested" "$main"; then
    result=already-contained
elif git merge-base --is-ancestor "$main" "$tested"; then
    result=ready
else
    echo "main and the tested candidate diverged: $main / $tested" >&2
    exit 1
fi

if [ "$operation" = promote ] && [ "$result" = ready ]; then
    # The ancestry check permits only a fast-forward. The lease makes the
    # server reject even a fast-forward if main has moved since this fetch.
    git push --force-with-lease="refs/heads/main:$main" \
        "$remote" "$tested:refs/heads/main"
    result=promoted
fi

printf 'main_sha=%s\ncandidate=%s\nresult=%s\n' "$main" "$tested" "$result" |
    tee -a "${GITHUB_OUTPUT:-/dev/null}"
