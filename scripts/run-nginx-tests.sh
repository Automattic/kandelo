#!/usr/bin/env bash
# Run the upstream nginx test suite with Perl and nginx in one Kandelo guest.
#
# Usage:
#   scripts/run-nginx-tests.sh              # Run curated passing tests
#   scripts/run-nginx-tests.sh --all        # Run all tests (full triage)
#   scripts/run-nginx-tests.sh --report     # Write markdown report to docs/

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
NGINX_WRAPPER="$REPO_ROOT/packages/registry/nginx/test/nginx-wrapper.sh"
TESTS_DIR="/tmp/nginx-tests"

# Per-test timeout in seconds
TIMEOUT=45

# --- Curated list of tests for the default run ---
CURATED_TESTS="
  autoindex
  autoindex_format
  charset
  error_log
  geo
  headers
  http_expect_100_continue
  http_keepalive
  http_resolver_cleanup
  http_resolver_cname
  http_resolver_ipv4
  index
  limit_conn
  limit_conn_complex
  limit_conn_dry_run
  limit_req_dry_run
  limit_req2
  map_volatile
  mirror
  not_modified
  not_modified_finalize
  post_action
  proxy_protocol2_tlv
  proxy_ssi_body
  range
  range_if_range
  split_clients
  ssi_if
  ssi_waited
  subrequest_output_buffer_size
  trailers
  upstream_zone
  userid_flags
  worker_shutdown_timeout
"

# Keep these expectations in sync with verified stock TAP outcomes.
# An expected failure that passes is reported as XPASS for review.
EXPECTED_FAIL="
"

# --- Parse arguments ---
RUN_ALL=0
REPORT=0
while [ $# -gt 0 ]; do
  case "$1" in
    --all) RUN_ALL=1; shift ;;
    --report) REPORT=1; shift ;;
    *) echo "Unknown option: $1"; exit 1 ;;
  esac
done

# --- Prerequisites ---
if [ ! -x "$NGINX_WRAPPER" ]; then
  echo "FAIL: nginx-wrapper.sh not found or not executable: $NGINX_WRAPPER"
  exit 1
fi
if [ ! -d "$TESTS_DIR" ]; then
  echo "Cloning nginx-tests..."
  git clone https://github.com/nginx/nginx-tests.git "$TESTS_DIR"
fi

mkdir -p "$REPO_ROOT/.scratch"
case_tmp="$(mktemp -d "$REPO_ROOT/.scratch/nginx-tests.XXXXXX")"
cleanup() {
  rm -rf -- "$case_tmp"
}
trap cleanup EXIT

resolve_binary="$REPO_ROOT/scripts/resolve-binary.sh"
export KANDELO_NGINX_TEST_SUITE="$TESTS_DIR"
export KANDELO_NGINX_TEST_ASSETS="$case_tmp"
KANDELO_NGINX_KERNEL=$("$resolve_binary" kernel.wasm)
KANDELO_NGINX_ROOTFS=$("$resolve_binary" programs/rootfs.kandelo-disk)
export KANDELO_NGINX_KERNEL KANDELO_NGINX_ROOTFS
nginx="$("$resolve_binary" programs/nginx.wasm)"

perl_dir=$(
  cd "$REPO_ROOT"
  if [ -n "${KANDELO_XTASK_BIN:-}" ]; then
    "$KANDELO_XTASK_BIN" build-deps resolve perl
  else
    host_target=$(rustc -vV | awk '/^host:/ { print $2 }')
    cargo run --locked --release --quiet -p xtask --target "$host_target" -- build-deps resolve perl
  fi
)
mkdir -p "$case_tmp/bin" "$case_tmp/perl-runtime"
install -m 755 "$nginx" "$case_tmp/bin/nginx"
install -m 755 "$perl_dir/perl.wasm" "$case_tmp/bin/perl"
python3.14 "$REPO_ROOT/images/vfs/scripts/extract-deterministic-zip.py" \
    "$perl_dir/perl-runtime.zip" "$case_tmp/perl-runtime"

# Prove that the launcher can boot the real guest before Test::Nginx uses
# version output to decide which tests to skip.
if ! nginx_version=$(timeout --kill-after=5s "$TIMEOUT" "$NGINX_WRAPPER" --guest-test --version 2>&1) ||
    ! grep -q '^nginx version: nginx/' <<< "$nginx_version"; then
  printf '%s\n' 'SETUP ERROR: the Nginx guest could not report its version' "$nginx_version" >&2
  exit 1
fi

# prove consumes TAP on the host. The executable it invokes owns one guest
# and passes through the upstream Perl test's TAP output and exit status.
export PATH="$(dirname "$NGINX_WRAPPER"):$PATH"

# --- Build test list ---
TESTS=""
if [ "$RUN_ALL" -eq 1 ]; then
  for f in "$TESTS_DIR"/*.t; do
    TESTS="$TESTS $(basename "$f" .t)"
  done
else
  TESTS="$CURATED_TESTS"
fi

# Count tests
TEST_COUNT=0
for t in $TESTS; do
  TEST_COUNT=$((TEST_COUNT + 1))
done

echo "=== nginx test suite ==="
if [ "$RUN_ALL" -eq 1 ]; then
  echo "Mode: all"
else
  echo "Mode: curated"
fi
echo "Tests: $TEST_COUNT"
echo "Timeout: ${TIMEOUT}s per test"
echo ""

# --- Run tests ---
PASS=0
FAIL=0
SKIP=0
XFAIL=0
XPASS=0
TIMED_OUT=0
TOTAL=0

FAIL_LIST=""
XPASS_LIST=""
PASS_LIST=""
SKIP_LIST=""
TIME_LIST=""

# Helper: check if a test name is in the XFAIL list
is_xfail() {
  for x in $EXPECTED_FAIL; do
    if [ "$x" = "$1" ]; then
      return 0
    fi
  done
  return 1
}

for test_name in $TESTS; do
  TOTAL=$((TOTAL + 1))
  test_file="$TESTS_DIR/${test_name}.t"

  if [ ! -f "$test_file" ]; then
    echo "FAIL  $test_name (file not found)"
    FAIL=$((FAIL + 1))
    FAIL_LIST="$FAIL_LIST $test_name"
    continue
  fi

  # Run the test with timeout
  set +e
  # GNU timeout owns this case's process group, including its wrapper.
  OUTPUT=$(cd "$TESTS_DIR" && timeout --kill-after=5s "$TIMEOUT" \
    prove -v --exec 'nginx-wrapper.sh --guest-test' "$test_file" 2>&1)
  EXIT_CODE=$?
  set -e

  if is_xfail "$test_name"; then
    IS_XFAIL=1
  else
    IS_XFAIL=0
  fi

  if [ $EXIT_CODE -eq 124 ]; then
    # Timeout
    if [ "$IS_XFAIL" -eq 1 ]; then
      echo "XFAIL $test_name (timeout, expected)"
      XFAIL=$((XFAIL + 1))
    else
      echo "TIME  $test_name"
      TIMED_OUT=$((TIMED_OUT + 1))
      TIME_LIST="$TIME_LIST $test_name"
      printf '%s\n' "$OUTPUT" >&2
    fi
  elif [ "$EXIT_CODE" -eq 0 ] && grep -q "^All tests successful" <<< "$OUTPUT"; then
    if [ "$IS_XFAIL" -eq 1 ]; then
      echo "XPASS $test_name (unexpected pass!)"
      XPASS=$((XPASS + 1))
      XPASS_LIST="$XPASS_LIST $test_name"
    else
      echo "PASS  $test_name"
      PASS=$((PASS + 1))
      PASS_LIST="$PASS_LIST $test_name"
    fi
  elif [ "$EXIT_CODE" -eq 0 ] && grep -Eq '^[^[:space:]]+[[:space:]]+\.\.[[:space:]]+skipped:' <<< "$OUTPUT"; then
    # Test skipped itself (missing module/feature)
    echo "SKIP  $test_name"
    SKIP=$((SKIP + 1))
    SKIP_LIST="$SKIP_LIST $test_name"
  elif [ "$IS_XFAIL" -eq 1 ] && ! grep -Eq '^(Bail out!|Bailout called[.])' <<< "$OUTPUT"; then
    echo "XFAIL $test_name (expected)"
    XFAIL=$((XFAIL + 1))
  else
    echo "FAIL  $test_name"
    printf '%s\n' "$OUTPUT" >&2
    FAIL=$((FAIL + 1))
    FAIL_LIST="$FAIL_LIST $test_name"
  fi
done

# --- Summary ---
echo ""
echo "=== Summary ==="
echo "Total:  $TOTAL"
echo "PASS:   $PASS"
echo "FAIL:   $FAIL"
echo "XFAIL:  $XFAIL"
echo "XPASS:  $XPASS"
echo "SKIP:   $SKIP"
echo "TIME:   $TIMED_OUT"

if [ -n "$FAIL_LIST" ]; then
  echo ""
  echo "Unexpected failures:"
  for t in $FAIL_LIST; do
    echo "  $t"
  done
fi

if [ -n "$XPASS_LIST" ]; then
  echo ""
  echo "Unexpected passes (remove from EXPECTED_FAIL):"
  for t in $XPASS_LIST; do
    echo "  $t"
  done
fi

# --- Report ---
if [ "$REPORT" -eq 1 ]; then
  REPORT_FILE="$REPO_ROOT/docs/nginx-test-results.md"
  {
    echo "# nginx Test Suite Results"
    echo ""
    echo "$(date '+%Y-%m-%d')"
    echo ""
    echo "## Summary"
    echo ""
    echo "| Result | Count |"
    echo "|--------|-------|"
    echo "| PASS   | $PASS |"
    echo "| FAIL   | $FAIL |"
    echo "| XFAIL  | $XFAIL |"
    echo "| XPASS  | $XPASS |"
    echo "| SKIP   | $SKIP |"
    echo "| TIME   | $TIMED_OUT |"
    echo "| Total  | $TOTAL |"
    echo ""
    echo "## Passing Tests"
    echo ""
    for t in $PASS_LIST; do echo "- $t"; done
    echo ""
    echo "## Failing Tests"
    echo ""
    for t in $FAIL_LIST; do echo "- $t"; done
    echo ""
    echo "## Timed Out"
    echo ""
    for t in $TIME_LIST; do echo "- $t"; done
    echo ""
    echo "## Skipped"
    echo ""
    for t in $SKIP_LIST; do echo "- $t"; done
  } > "$REPORT_FILE"
  echo ""
  echo "Report written to: $REPORT_FILE"
fi

# Tests that skip themselves say nothing. All of them do when the guest lacks
# what they look for.
if [ $((PASS + XFAIL)) -eq 0 ]; then
  echo "ERROR: none of $TOTAL nginx tests gave a result ($SKIP skipped)" >&2
  exit 1
fi

# Treat an unexpected timeout as a failed suite.
if [ "$FAIL" -gt 0 ] || [ "$XPASS" -gt 0 ] || [ "$TIMED_OUT" -gt 0 ]; then
  exit 1
fi
exit 0
