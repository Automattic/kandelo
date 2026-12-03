#!/usr/bin/env bash
# Run inside scripts/dev-shell.sh with the candidate checked out and its
# submodules initialized. No credentials are needed to build or test.
set -euo pipefail

base="${1:?missing captured main SHA}"
candidate="${2:?missing candidate SHA}"
reports="${3:?missing evidence directory}"
test "$(git rev-parse HEAD)" = "$candidate"
mkdir -p "$reports"
export KANDELO_TEST_REPORT_DIR="$reports"

./run.sh setup --all
bash scripts/build-programs.sh

# Provision browser engines before the conformance wrappers and smoke suites.
npm --prefix apps/browser-demos ci --no-audit --no-fund
if [ "$(uname -s)" = Linux ]; then
    (cd apps/browser-demos && env PATH="/usr/bin:/bin:$PATH" npx playwright install --with-deps chromium firefox webkit)
else
    (cd apps/browser-demos && npx playwright install chromium firefox webkit)
fi

# Keep collecting evidence if an independent check fails. A single failed
# check still makes the workflow ineligible to publish.
failed=0
check() {
    local name="$1"
    shift
    echo "::group::$name"
    if "$@" 2>&1 | tee "$reports/$name.log"; then
        printf '%s\tpassed\n' "$name" >>"$reports/results.tsv"
    else
        printf '%s\tfailed\n' "$name" >>"$reports/results.tsv"
        failed=1
    fi
    echo "::endgroup::"
}

for suite in cargo-workspace cargo-xtask vitest libc posix sortix browser runtime-workarounds; do
    check "$suite" bash scripts/ci-run-test-suite.sh "$suite"
done
check abi env ABI_CHECK_BASE_REF="$base" bash scripts/check-abi-version.sh
check browser-libc bash scripts/run-browser-libc-tests.sh
check browser-posix bash scripts/run-browser-posix-tests.sh
check browser-sortix bash scripts/run-browser-sortix-tests.sh --all
check browser-memory bash scripts/check-browser-memory.sh
check browser-extended bash -c '
    cd apps/browser-demos
    npx playwright test --project=chromium --grep "@slow|@trap-signal"
'
check browser-unit npm --prefix apps/browser-demos run test:unit
check host-types npm --prefix host run typecheck
check docs npm run docs:build
check sdk bash -c 'cd sdk && npm ci --no-audit --no-fund && npm test'
check services bash -c '
    set -euo pipefail
    npm --prefix apps/spacefast-cors-proxy test
    KANDELO_SIGNALLING_TEST_TOOLS=$("$KANDELO_NIX_BIN" build --impure --no-link --print-out-paths -f apps/signalling/spacefast/test/tools.nix)
    export KANDELO_SIGNALLING_TEST_TOOLS
    npm --prefix apps/spacefast-cors-proxy run test:database
    npm --prefix apps/signalling/spacefast test
'
if [ "$failed" -ne 0 ]; then
    cat "$reports/results.tsv"
    exit 1
fi

# Build the normal static distribution, including the local authenticated VFS
# group, then smoke-test these same output bytes before packaging them.
./run.sh build-browser
(
    cd apps/browser-demos
    KANDELO_PLAYWRIGHT_SERVE_DIST=1 npx playwright test \
        test/shell-lazy-data.spec.ts --project=chromium --forbid-only
)
test "$(git rev-parse HEAD)" = "$candidate"
git diff --exit-code HEAD
