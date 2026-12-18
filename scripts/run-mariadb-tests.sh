#!/bin/bash
set -euo pipefail

# Run MariaDB mysql-test suite against kandelo.
#
# Prerequisite: ./run.sh build mariadb-test
# The normal run uses the same curated guest as the browser suite.
# Use --all to build and run the full upstream test image.

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
HARNESS="$REPO_ROOT/packages/registry/mariadb/test/run-tests.ts"

# ── Expected failures ──────────────────────────────────────
# Tests known to fail on kandelo (threaded server mode).
# Categories:
#
# innodb         — tests that require the upstream InnoDB or server configuration
# debug          — requires debug build (debug_dbug, debug_sync, have_debug)
# grants         — requires the upstream runner’s test grants
# exec           — needs upstream helper programs or supervision
# stale_state    — test isolation: leftover tables/databases/functions
# locale         — locale error message files (errmsg.sys) read failure
# event          — event scheduler disabled or table schema mismatch
# timeout        — test too slow for wasm (>300s)
# aria           — Aria storage engine corruption/limitations
# key_length     — Aria max key length (2000) vs InnoDB (3072)
# behavior       — behavioral differences in the guest server configuration
# filesystem     — filesystem path issues (tmp, LOAD DATA, etc.)
# feature        — requires feature not compiled in (LDML collations, etc.)

EXPECTED_FAIL=(
    # innodb — tests that require the upstream InnoDB or server configuration
    derived_split_innodb
    func_group_innodb
    group_by_innodb
    group_min_max
    group_min_max_innodb
    innodb_ext_key
    innodb_icp
    innodb_icp_debug
    insert_innodb
    join_cache
    long_unique_innodb

    # debug — compatibility with older images that lack the fixture-side guard
    alter_table_debug
    alter_table_upgrade_myisam_debug
    analyze_debug
    cache_temporal_4265
    connect2
    connect_debug
    frm-debug
    func_debug
    func_regexp_pcre_debug
    gis-debug
    invisible_field_debug
    invisible_field_grant_completely
    join_cache_debug
    json_debug_nonembedded_noasan
    log_slow_debug
    long_unique_debug

    # grants — requires the upstream runner’s test grants
    bug58669
    connect
    derived
    enforce_storage_engine
    grant2
    grant3
    grant4
    grant5
    grant_binlog_replay
    grant_cache_no_prot
    grant_explain_non_select
    grant_kill
    grant_master_admin
    grant_server
    grant_slave_admin
    grant_slave_monitor
    information_schema
    init_connect
    init_file_set_password-7656
    invisible_field_grant_system
    kill-2
    lock_user

    # exec — needs upstream process helpers, including restarting the server after shutdown
    analyze_stmt_slow_query_log
    bootstrap
    bootstrap_innodb
    crash_commit_before
    ctype_upgrade
    delayed
    drop_bad_db_type
    empty_server_name-8224
    events_restart
    file_contents
    grant_not_windows
    ipv4_and_ipv6
    ipv6
    load_timezones_with_alter_algorithm_inplace
    log_errchk
    log_slow

    # stale_state — leftover tables/databases from prior tests
    engine_error_in_alter-8453
    error_simulation
    events_logs_tests
    except
    except_all
    flush
    func_bit
    func_compress
    gis-rtree
    gis_notembedded
    grant
    grant_read_only
    information_schema_chmod
    information_schema_db
    init_file
    init_file_longline_3816
    join_outer
    join_outer_jcl6
    log_tables
    log_tables_debug
    log_tables_upgrade
    long_unique_bugs_no_sp_protocol
    long_unique_delayed
    long_unique_update

    # locale — errmsg.sys read failure for non-English locales
    date_formats
    features
    func_time
    locale

    # event — event scheduler disabled or table schema mismatch
    events_2
    events_bugs
    events_grant
    events_slowlog

    # timeout — too slow for wasm
    assign_key_cache
    gis
    gis-rt-precise
    key_cache

    # aria — table corruption or I/O issues
    derived_view
    fulltext
    fulltext2
    fulltext_update

    # behavior — behavioral differences in the guest server configuration
    comments
    empty_string_literal
    enforce_storage_engine_opt
    flush2
    func_hybrid_type
    func_json
    function_defaults
    insert_select

    # key_length — Aria max key 2000 vs InnoDB 3072
    long_unique
    long_unique_bugs

    # filesystem — path issues
    flush_logs_not_windows
    loaddata

    # feature — not compiled in
    ctype_ldml
    ctype_like_range

    # insert_delayed — INSERT DELAYED not supported on Aria
    insert
    invisible_field
)

# ── Helper functions ──────────────────────────────────────

is_expected_fail() {
    local test_name="$1"
    for pattern in "${EXPECTED_FAIL[@]}"; do
        # Exact match
        [ "$pattern" = "$test_name" ] && return 0
        # Wildcard match
        if [[ "$pattern" == *"*"* ]]; then
            # shellcheck disable=SC2254
            case "$test_name" in
                $pattern) return 0 ;;
            esac
        fi
    done
    return 1
}

# The image manifest's curated selection, as the image build stages it
# (tools/xtask/src/mariadb_test.rs). Run from the repository root.
curated_mariadb_tests() {
    if [ -n "${WASM_POSIX_XTASK_BIN:-}" ]; then
        "$WASM_POSIX_XTASK_BIN" mariadb-test curated-names
        return
    fi
    local host_target
    host_target="$(rustc -vV | awk '/^host: / {print $2}')"
    [ -n "$host_target" ] || { echo "ERROR: rustc did not report its host target" >&2; return 1; }
    cargo run --release --locked --quiet -p xtask --target "$host_target" -- mariadb-test curated-names
}

# ── Main ──────────────────────────────────────────────────

REPORT_MODE=false
LIST_MODE=false
ALL_MODE=false
STOCK_MODE=false
TEST_ARGS=()

while [ $# -gt 0 ]; do
    case "$1" in
        --report) REPORT_MODE=true; shift ;;
        --list)   LIST_MODE=true; shift ;;
        --all)    ALL_MODE=true; shift ;;
        --stock)  STOCK_MODE=true; shift ;;
        --help|-h)
            echo "Usage: $0 [OPTIONS] [test1 test2 ...]"
            echo ""
            echo "Options:"
            echo "  --all       Run all cases in the direct mysqltest image"
            echo "  --stock     Run upstream mysql-test-run.pl with its own server supervision"
            echo "  --list      List tests. With --stock, print upstream test combinations."
            echo "  --report    Run tests and write markdown report"
            echo "  --help      Show this help"
            echo ""
            echo "Without --all or test names, runs the curated selection."
            echo ""
            echo "Environment:"
            echo "  TEST_TIMEOUT        Direct per-test timeout in ms (default: 300000)"
            echo "  MARIADB_TEST_IMAGE  Use an existing MariaDB test image"
            echo "  SKIP_RESULT         Set to 0 to compare upstream .result files"
            exit 0
            ;;
        *)  TEST_ARGS+=("$1"); shift ;;
    esac
done

if $STOCK_MODE && $REPORT_MODE; then
    echo "Use --report with the direct runner." >&2
    exit 2
fi

cd "$REPO_ROOT"
export SKIP_RESULT="${SKIP_RESULT:-1}"
scratch="$(mktemp -d "${KANDELO_AGENT_SCRATCH_DIR:-${TMPDIR:-/tmp}}/mariadb-node.XXXXXX")"
trap 'rm -rf -- "$scratch"' EXIT

if [ -z "${MARIADB_TEST_IMAGE:-}" ]; then
    full_image="$ALL_MODE"
    if $LIST_MODE || $STOCK_MODE; then
        full_image=true
    elif [ "${#TEST_ARGS[@]}" -gt 0 ] && ! $full_image; then
        curated_tests="$(curated_mariadb_tests)"
        for name in "${TEST_ARGS[@]}"; do
            if ! grep -Fxq -- "$name" <<< "$curated_tests"; then
                full_image=true
                break
            fi
        done
    fi
    if $full_image; then
        export MARIADB_TEST_IMAGE="$scratch/mariadb-test-full.kandelo-disk"
        MARIADB_TEST_VFS_OUT="$MARIADB_TEST_IMAGE" bash images/vfs/scripts/build-mariadb-test-vfs-image.sh --all
    fi
fi

node_options=(--experimental-wasm-exnref --expose-gc --max-old-space-size=16384 --import tsx/esm)
if $STOCK_MODE; then
    if $LIST_MODE; then TEST_ARGS=(--list "${TEST_ARGS[@]+"${TEST_ARGS[@]}"}"); fi
    node "${node_options[@]}" packages/registry/mariadb/test/run-stock-mtr.ts "$scratch" "${TEST_ARGS[@]+${TEST_ARGS[@]}}"
    exit
fi
if $LIST_MODE; then
    node "${node_options[@]}" "$HARNESS" --list
    exit
fi
if $ALL_MODE; then
    TEST_ARGS=(--all)
fi

echo "===== MariaDB mysql-test (Node) ====="
RESULTS_FILE="$scratch/results.jsonl"
STDERR_FILE="$scratch/stderr.log"
HARNESS_EXIT=0
node "${node_options[@]}" "$HARNESS" "${TEST_ARGS[@]+${TEST_ARGS[@]}}" > "$RESULTS_FILE" 2> "$STDERR_FILE" || HARNESS_EXIT=$?

# Show harness stderr (status messages)
cat "$STDERR_FILE" >&2

# Parse JSON output and classify results
PASS=0
FAIL=0
XFAIL=0
XPASS=0
SKIP=0
TOTAL=0
RESULTS=()

while IFS= read -r line; do
    # Skip empty lines or non-JSON lines
    [ -z "$line" ] && continue
    [[ "$line" == "{"* ]] || continue

    # Parse JSON fields using python3 (reliable, always available on macOS)
    parsed=$(echo "$line" | python3 -c "
import sys, json
try:
    d = json.load(sys.stdin)
    print(d['test'])
    print(d['status'])
    print(d.get('time_ms', 0))
    print('curated' if d.get('curated') else 'upstream')
    print(d.get('stderr', ''))
except: pass
" 2>/dev/null) || continue

    test_name=$(echo "$parsed" | sed -n '1p')
    status=$(echo "$parsed" | sed -n '2p')
    time_ms=$(echo "$parsed" | sed -n '3p')

    [ -z "$test_name" ] && continue
    # Skip internal helper tests
    [[ "$test_name" == __* ]] && continue

    TOTAL=$((TOTAL + 1))

    is_xfail=false
    if [ "$(echo "$parsed" | sed -n '4p')" != curated ] && is_expected_fail "$test_name"; then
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
                echo "$parsed" | sed -n '5,$p' >&2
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

# ── Summary ──────────────────────────────────────────────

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
    for r in "${RESULTS[@]}"; do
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

# ── Report mode ──────────────────────────────────────────

if $REPORT_MODE; then
    REPORT="$REPO_ROOT/docs/mariadb-test-report.md"
    {
        echo "# MariaDB mysql-test Suite Report"
        echo ""
        echo "Generated: $(date -u '+%Y-%m-%d %H:%M UTC')"
        echo ""
        echo "| Status | Count |"
        echo "|--------|-------|"
        echo "| PASS | $PASS |"
        echo "| FAIL | $FAIL |"
        echo "| XFAIL | $XFAIL |"
        echo "| XPASS | $XPASS |"
        echo "| SKIP | $SKIP |"
        echo "| **TOTAL** | **$TOTAL** |"
        echo ""

        for status_prefix in "FAIL " "XPASS"; do
            count=0
            for r in "${RESULTS[@]}"; do
                [[ "$r" == "$status_prefix"* ]] && count=$((count + 1))
            done
            if [ $count -gt 0 ]; then
                case "${status_prefix%% *}" in
                    FAIL) echo "## Unexpected Failures ($count)" ;;
                    XPASS) echo "## Unexpected Passes ($count)" ;;
                esac
                echo ""
                echo "| Test |"
                echo "|------|"
                for r in "${RESULTS[@]}"; do
                    if [[ "$r" == "$status_prefix"* ]]; then
                        local_test="${r#* }"
                        echo "| \`$local_test\` |"
                    fi
                done
                echo ""
            fi
        done
    } > "$REPORT"
    echo "Report written to: $REPORT"
fi

# A failure before test accounting is still a failure of the suite.
if [ "$HARNESS_EXIT" -ne 0 ]; then
    echo "MariaDB harness exited with status $HARNESS_EXIT." >&2
    exit "$HARNESS_EXIT"
fi
if [ "$TOTAL" -eq 0 ] || [ "$FAIL" -gt 0 ] || [ "$XPASS" -gt 0 ]; then
    exit 1
fi
