#!/bin/bash
set -euo pipefail

# Run MariaDB mysql-test suite in a headless browser via Playwright.
#
# Prerequisites:
#   ./run.sh build kernel mariadb-test
#   npx playwright install chromium
#
# Usage:
#   scripts/run-browser-mariadb-tests.sh              # run curated tests
#   scripts/run-browser-mariadb-tests.sh test1 test2   # run specific tests

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
RUNNER="$REPO_ROOT/scripts/browser-mariadb-test-runner.ts"


# ── Expected failures in browser ──
# Tests in the curated set that may intermittently fail due to
# browser resource constraints or timing issues.
BROWSER_EXPECTED_FAIL=(
    # These may fail under heavy resource pressure
)

# ── Helpers ──

is_expected_fail() {
    local test_name="$1"
    for pattern in "${BROWSER_EXPECTED_FAIL[@]+"${BROWSER_EXPECTED_FAIL[@]}"}"; do
        [ "$pattern" = "$test_name" ] && return 0
    done
    return 1
}

check_prereqs() {
    local missing=0

    if [ -n "${MARIADB_TEST_IMAGE:-}" ]; then
        if [ ! -f "$MARIADB_TEST_IMAGE" ] || [ ! -s "$MARIADB_TEST_IMAGE" ]; then
            echo "ERROR: MARIADB_TEST_IMAGE is missing or empty: $MARIADB_TEST_IMAGE" >&2
            missing=1
        fi
    elif ! "$REPO_ROOT/scripts/resolve-binary.sh" programs/mariadb-test.kandelo-disk >/dev/null; then
        echo "ERROR: MariaDB test VFS image not found. Run: ./run.sh build mariadb-test" >&2
        missing=1
    fi

    if ! "$REPO_ROOT/scripts/resolve-binary.sh" kernel.wasm >/dev/null; then
        echo "ERROR: kernel wasm not found. Run: ./run.sh build kernel" >&2
        missing=1
    fi

    if [ ! -f "$RUNNER" ]; then
        echo "ERROR: browser test runner not found at $RUNNER" >&2
        missing=1
    fi

    # Check Playwright
    if ! npx playwright --version >/dev/null 2>&1; then
        echo "ERROR: Playwright not installed. Run: npx playwright install chromium" >&2
        missing=1
    fi

    [ $missing -eq 0 ] || exit 1
}

# ── Main ──

TEST_ARGS=()

while [ $# -gt 0 ]; do
    case "$1" in
        --help|-h)
            echo "Usage: $0 [OPTIONS] [test1 test2 ...]"
            echo ""
            echo "Without test names, runs the curated set declared in the curated section of mariadb-test.kandelo-manifest."
            echo ""
            echo "Environment:"
            echo "  MARIADB_TEST_IMAGE    Use an existing MariaDB test image"
            echo "  TEST_TIMEOUT    Per-test timeout in ms (default: 60000)"
            exit 0
            ;;
        *)  TEST_ARGS+=("$1"); shift ;;
    esac
done

check_prereqs

if [ ${#TEST_ARGS[@]} -eq 0 ]; then
    curated_tests="$(
        cd "$REPO_ROOT"
        node --import tsx --input-type=module -e '
            import { curatedMariaDbTestNames } from "./images/vfs/scripts/mariadb-test-source-copy.ts";
            console.log(curatedMariaDbTestNames().join("\n"));
        '
    )"
    while IFS= read -r name; do
        TEST_ARGS+=("$name")
    done <<< "$curated_tests"
fi

echo "===== MariaDB mysql-test (browser) ====="
echo "Tests: ${#TEST_ARGS[@]}"
echo ""

# Run the Playwright runner, capture JSON output
RESULTS_FILE=$(mktemp)
STDERR_FILE=$(mktemp)
trap 'rm -f "$RESULTS_FILE" "$STDERR_FILE"' EXIT

TIMEOUT="${TEST_TIMEOUT:-60000}"

set +e
npx tsx "$RUNNER" --json --timeout "$TIMEOUT" "${TEST_ARGS[@]}" > "$RESULTS_FILE" 2>"$STDERR_FILE"
RUNNER_EXIT=$?
set -e

# Show runner stderr
cat "$STDERR_FILE" >&2

# Parse JSON results
PASS=0
FAIL=0
XFAIL=0
XPASS=0
SKIP=0
TOTAL=0
RESULTS=()

while IFS= read -r line; do
    [ -z "$line" ] && continue
    [[ "$line" == "{"* ]] || continue

    parsed=$(echo "$line" | python3 -c "
import sys, json
try:
    d = json.load(sys.stdin)
    print(d['test'])
    print(d['status'])
    print(d.get('time_ms', 0))
except: pass
" 2>/dev/null) || continue

    test_name=$(echo "$parsed" | sed -n '1p')
    status=$(echo "$parsed" | sed -n '2p')
    time_ms=$(echo "$parsed" | sed -n '3p')

    [ -z "$test_name" ] && continue
    [[ "$test_name" == __* ]] && continue

    TOTAL=$((TOTAL + 1))

    is_xfail=false
    if is_expected_fail "$test_name" 2>/dev/null; then
        is_xfail=true
    fi

    case "$status" in
        pass)
            if $is_xfail; then
                echo "XPASS $test_name"
                RESULTS+=("XPASS $test_name")
                XPASS=$((XPASS + 1))
            else
                RESULTS+=("PASS  $test_name")
                PASS=$((PASS + 1))
            fi
            ;;
        fail)
            if $is_xfail; then
                RESULTS+=("XFAIL $test_name")
                XFAIL=$((XFAIL + 1))
            else
                echo "FAIL  $test_name (${time_ms}ms)"
                RESULTS+=("FAIL  $test_name")
                FAIL=$((FAIL + 1))
            fi
            ;;
        skip)
            RESULTS+=("SKIP  $test_name")
            SKIP=$((SKIP + 1))
            ;;
    esac
done < "$RESULTS_FILE"

# Summary
echo ""
echo "===== Results ====="
echo "PASS:    $PASS"
echo "FAIL:    $FAIL"
echo "XFAIL:   $XFAIL"
echo "XPASS:   $XPASS"
echo "SKIP:    $SKIP"
echo "TOTAL:   $TOTAL"
echo ""

# Show unexpected results
for status_prefix in "FAIL " "XPASS"; do
    count=0
    for r in "${RESULTS[@]+"${RESULTS[@]}"}"; do
        [[ "$r" == "$status_prefix"* ]] && count=$((count + 1))
    done
    if [ $count -gt 0 ]; then
        echo "── ${status_prefix%% *} ($count) ──"
        for r in "${RESULTS[@]}"; do
            [[ "$r" == "$status_prefix"* ]] && echo "  $r"
        done
        echo ""
    fi
done

if [ "$RUNNER_EXIT" -ne 0 ] || [ "$TOTAL" -ne "${#TEST_ARGS[@]}" ]; then
    echo "ERROR: MariaDB runner exited $RUNNER_EXIT and reported $TOTAL of ${#TEST_ARGS[@]} cases" >&2
    exit 1
fi
if [ "$FAIL" -gt 0 ] || [ "$XPASS" -gt 0 ]; then
    exit 1
fi
