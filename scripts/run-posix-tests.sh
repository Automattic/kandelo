#!/bin/bash
set -euo pipefail

# Build and run Open POSIX Test Suite tests against the kandelo.
#
# Tests are sourced from LTP's open_posix_testsuite (conformance/interfaces).
# Each test is a standalone C program that returns:
#   0 = PTS_PASS, 1 = PTS_FAIL, 2 = PTS_UNRESOLVED, 4 = PTS_UNSUPPORTED, 5 = PTS_UNTESTED
#
# Usage:
#   scripts/run-posix-tests.sh                     # run all interfaces
#   scripts/run-posix-tests.sh signal raise kill    # run specific interfaces
#   scripts/run-posix-tests.sh --report             # run all + write report
#   scripts/run-posix-tests.sh --list               # list available interfaces
#   scripts/run-posix-tests.sh --persistent rename   # run on the resizable journaled rootfs

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# WHY: the SDK driver finds its sysroot and glue dir by walking up from the
# current directory (find_project_root in crates/kandelo-cc/src/toolchain.rs), not from
# this script's location. Run from inside another Kandelo checkout, it would
# compile against THAT checkout's sysroot while the prerequisite check below
# validated this one. Pin the cwd so both agree.
cd "$REPO_ROOT"
# shellcheck source=scripts/conformance-prerequisites.sh
source "$REPO_ROOT/scripts/conformance-prerequisites.sh"
POSIX_TEST="$REPO_ROOT/tests/posix/open-posix-testsuite"
IFACE_DIR="$POSIX_TEST/conformance/interfaces"
BUILD_DIR="$POSIX_TEST/build"
RUNNER_FIXTURE_ROOT="$BUILD_DIR/runner-fixtures"

# ── Expected failures ──────────────────────────────────────
# Tests that fail due to Wasm limitations or unimplemented features.

EXPECTED_FAIL=(
    sem_init/7-1                # SEM_NSEMS_MAX caps named handles. Private sem_init uses no handle.
    sem_unlink/5-1              # The test tries sem_open on an overlong name before testing sem_unlink.
    munmap/1-1                  # wasm can't revoke page access — see docs/wasm-limitations.md §6
    munmap/1-2                  # wasm can't revoke page access — see docs/wasm-limitations.md §6
    # mlock() succeeds for an unprivileged caller whose RLIMIT_MEMLOCK is 0;
    # the test expects EPERM. Kandelo does not enforce RLIMIT_MEMLOCK. (This
    # entry used to say "needs pwd.h"; the test has built since pwd.h landed,
    # and the XFAIL reason check found the stale rationale on 2026-09-30.)
    mlock/12-1
)

# How each XFAIL above is expected to fail, checked by xfail_check (see
# scripts/xfail-reasons.sh). Why: an XFAIL entry used to turn ANY failure of
# its test green, so a test that started failing for a new reason (a broken
# helper, a runner that never started the guest) stayed hidden behind its old
# rationale, and the run was cited as clean until someone re-investigated.
# Kinds this runner observes: build (compile or link failed; output is the
# compiler's), unresolved (PTS_UNRESOLVED), timeout, fail (PTS_FAIL), exit
# (any other exit; output starts with "exit <code>"). An XFAIL that fails any
# other way is an XFAIL-MISMATCH.
xfail_expected_reason() {
    case "$1" in
        sem_init/7-1) echo "fail:able to sem_init more than SEM_NSEMS_MAX" ;;
        sem_unlink/5-1) echo "fail:Creation of the semaphore failed with error 36" ;;
        munmap/1-1|munmap/1-2) echo "fail:Did not trigger SIGSEGV" ;;
        mlock/12-1) echo "fail:You have the right to call mlock" ;;
        *) echo "" ;;
    esac
}

# shellcheck source=scripts/xfail-reasons.sh
source "$REPO_ROOT/scripts/xfail-reasons.sh"

# A mismatched XFAIL counts as a FAIL: the test is failing for a reason
# nobody has accepted, and the run must not read as clean.
record_xfail_mismatch() {
    local id="$1" output="$2"
    echo "XFAIL-MISMATCH ${id} (${XFAIL_MISMATCH})"
    printf '%s\n' "$output" | tail -10 | head -5 | sed 's/^/  /'
    RESULTS+=("FAIL  ${id}")
    FAIL=$((FAIL + 1))
}

find_llvm_bin() {
    if [ -n "${LLVM_BIN:-}" ] && [ -x "$LLVM_BIN/clang" ]; then
        echo "$LLVM_BIN"
        return
    fi
    if [ -n "${LLVM_PREFIX:-}" ] && [ -x "$LLVM_PREFIX/bin/clang" ]; then
        echo "$LLVM_PREFIX/bin"
        return
    fi
    if command -v clang >/dev/null 2>&1; then
        dirname "$(command -v clang)"
        return
    fi
    echo "Error: LLVM/clang not found. Run scripts/dev-shell.sh or set LLVM_BIN/LLVM_PREFIX." >&2
    exit 1
}

LLVM_BIN="$(find_llvm_bin)"

# ── Toolchain: the SDK owns the target/link contract ──
#
# Conformance binaries must be built the way user software is built.
# `crates/kandelo-cc/src/flags.rs` is the single authority for the wasm32posix
# target triple, the guest syscall glue, crt1/libc ordering, the pinned
# wasm-ld, the host-imports allowance file that bounds what may stay
# undefined, and the process memory layout (8 MiB main-thread shadow
# stack, `--global-base`, `__heap_base` export). This
# runner used to hand-maintain a copy of that contract which had drifted:
# no `__heap_base` export, no `--global-base`, no `--growable-table`.
# See docs/sdk-guide.md.
#
# Deliberately NOT named CC. That name is already exported in the dev
# shell, and bash keeps the export attribute when you assign to an
# exported name, so `CC=.../wasm32posix-cc` would reach every child this
# script starts -- including the `cargo build -p xtask` that
# abi_contract_stamp_prepare and scripts/resolve-binary.sh run, whose
# cc-rs build scripts would then compile host objects with a wasm
# cross-compiler.
WASM32_CC="$REPO_ROOT/sdk/bin/wasm32posix-cc"

# ── Compile flags ─────────────────────────────────────────
#
# Only test-specific flags belong here; the SDK supplies the target,
# sysroot, `-nostdlib`, and the codegen/lowering flags.

CFLAGS=(
    -O2
    -D_GNU_SOURCE
    -D_POSIX_C_SOURCE=200112L
    -Dtest_main=main
    -I"$POSIX_TEST/include"
    -Wno-format
)

# Fork-instrumentation for fork()
FORK_INSTRUMENT="$REPO_ROOT/scripts/run-wasm-fork-instrument.sh"

# Stamp each compiled test program with this checkout's ABI-contract digest.
source "$REPO_ROOT/scripts/abi-contract-stamp.sh"

instrument_wasm() {
    local wasm="$1"
    "$FORK_INSTRUMENT" "$wasm" -o "$wasm" && abi_contract_stamp "$wasm"
}

# The per-test budget in seconds. It is forwarded to examples/run-example.ts
# as TIMEOUT (its own guest watchdog, 30 s by default, which exits 124 like
# timeout(1)), so raising TEST_TIMEOUT really lets a slow guest run longer;
# the outer kill gets a few seconds of grace behind it.
TEST_TIMEOUT=${TEST_TIMEOUT:-30}

# ── Helper functions ──────────────────────────────────────

is_expected_fail() {
    local test_id="$1"  # e.g. "signal/1-1"
    for xf in "${EXPECTED_FAIL[@]}"; do
        [ "$xf" = "$test_id" ] && return 0
    done
    return 1
}

# ── Test discovery ────────────────────────────────────────

discover_tests() {
    local iface="$1"
    local dir="$IFACE_DIR/$iface"
    if [ ! -d "$dir" ]; then
        echo "Error: interface '$iface' not found in $IFACE_DIR" >&2
        return 1
    fi
    # Find all .c files (skip speculative/ subdirs and assertion XML)
    find "$dir" -maxdepth 1 -name "*.c" -type f 2>/dev/null | while read -r f; do
        basename "$f" .c
    done | sort
}

discover_interfaces() {
    ls "$IFACE_DIR" | while read -r d; do
        [ -d "$IFACE_DIR/$d" ] || continue
        [ "$d" != testfrmw ] || continue
        # Only include dirs with .c files
        local count
        count=$(find "$IFACE_DIR/$d" -maxdepth 1 -name "*.c" -type f 2>/dev/null | wc -l | tr -d ' ')
        [ "$count" -gt 0 ] && echo "$d"
    done | sort
}

verify_test_tree() {
    conformance_source_input posix
    if [ ! -f "$CONFORMANCE_SOURCE_FILE" ]; then
        conformance_setup_error "missing $CONFORMANCE_SOURCE_FILE. Run $CONFORMANCE_SOURCE_REPAIR."
        exit 1
    fi
}

# ── Build and run ─────────────────────────────────────────

build_test() {
    local iface="$1"
    local test_name="$2"
    local src="$IFACE_DIR/$iface/${test_name}.c"
    local wasm="$BUILD_DIR/$iface/${test_name}.wasm"
    local fixture_dir="$RUNNER_FIXTURE_ROOT/$iface/$test_name/work"
    mkdir -p "$BUILD_DIR/$iface"

    "$WASM32_CC" "${CFLAGS[@]}" "$src" \
        -o "$wasm" 2>/tmp/posix-test-build-err.txt || return 1
    instrument_wasm "$wasm" || return 1

    # Launch every test from the guest VFS so argv[0] names a real executable.
    # Tests that exec themselves must traverse the same isolated path as the
    # initial launch instead of depending on an anonymous host byte snapshot.
    mkdir -p "$fixture_dir"
    install -m 0755 "$wasm" "$fixture_dir/${test_name}.wasm"
}

run_test() {
    local iface="$1"
    local test_name="$2"
    local test_id="$iface/$test_name"
    local wasm="$BUILD_DIR/$iface/${test_name}.wasm"
    local fixture_root="$RUNNER_FIXTURE_ROOT/$iface/$test_name"
    local fixture_cwd="work"
    local fixture_program="$fixture_cwd/${test_name}.wasm"

    local is_xfail=false
    if is_expected_fail "$test_id"; then
        is_xfail=true
    fi

    # Build
    if ! build_test "$iface" "$test_name" 2>/dev/null; then
        local missing
        if missing=$(conformance_missing_build_input); then
            conformance_record_setup_error "$test_id" "$missing"
            return
        fi
        local build_output
        build_output=$(cat /tmp/posix-test-build-err.txt 2>/dev/null || true)
        if $is_xfail && ! xfail_check "$(xfail_expected_reason "$test_id")" build "$build_output"; then
            record_xfail_mismatch "$test_id" "$build_output"
        elif $is_xfail; then
            echo "XFAIL $test_id (expected — build failure)"
            RESULTS+=("XFAIL $test_id")
            XFAIL=$((XFAIL + 1))
        else
            local err
            err=$(head -5 /tmp/posix-test-build-err.txt 2>/dev/null || echo "(no error output)")
            echo "BUILD $test_id"
            echo "$err" | head -3 | sed 's/^/  /'
            RESULTS+=("BUILD $test_id")
            BUILD_FAIL=$((BUILD_FAIL + 1))
        fi
        return
    fi

    # Run with timeout.
    # stdin is redirected to /dev/null so node/run-example.ts (which reads
    # process.stdin when not a TTY) does not drain the outer while-loop's
    # process-substitution pipe and cause it to exit after the first test.
    local runner_mode="isolated"
    local journal_dir=""
    local journal_path=""
    if $PERSISTENT_MODE; then
        runner_mode="persistent"
        journal_dir=$(mktemp -d)
        journal_path="$journal_dir/rootfs.journal"
    fi
    : > "$CASE_SETUP_FILE"
    set +e
    output=$(cd "$REPO_ROOT" && \
        KERNEL_CWD= \
        KANDELO_RUNNER_SETUP_ERROR_FILE="$CASE_SETUP_FILE" \
        KANDELO_RUNNER_FIXTURE_ROOT="$fixture_root" \
        KANDELO_RUNNER_FIXTURE_CWD="$fixture_cwd" \
        KANDELO_RUNNER_GUEST_PROGRAM="$fixture_program" \
        KANDELO_RUNNER_NETWORK=offline-egress \
        KANDELO_RUNNER_VFS="$runner_mode" \
        KANDELO_RUNNER_PERSISTENCE_PATH="$journal_path" \
        KANDELO_RUNNER_BUILTINS=explicit \
        WASM_POSIX_XTASK_BIN="$PROGRAM_INDEX_CHECKER" \
        TIMEOUT="$((TEST_TIMEOUT * 1000))" \
        timeout "$((TEST_TIMEOUT + 5))" node --experimental-wasm-exnref \
            --import tsx/esm examples/run-example.ts "${wasm}" \
            </dev/null 2>&1)
    rc=$?
    set -e
    if [ -n "$journal_dir" ]; then
        rm -rf "$journal_dir"
    fi
    if [ -s "$CASE_SETUP_FILE" ]; then
        conformance_record_setup_error "$test_id" "$(cat "$CASE_SETUP_FILE")"
        return
    fi

    case $rc in
        0)  # PTS_PASS
            if $is_xfail; then
                echo "XPASS $test_id (expected fail, but passed!)"
                RESULTS+=("XPASS $test_id")
                XPASS=$((XPASS + 1))
            else
                echo "PASS  $test_id"
                RESULTS+=("PASS  $test_id")
                PASS=$((PASS + 1))
            fi
            ;;
        4)  # PTS_UNSUPPORTED
            echo "SKIP  $test_id (unsupported)"
            RESULTS+=("SKIP  $test_id")
            SKIP=$((SKIP + 1))
            ;;
        5)  # PTS_UNTESTED
            echo "SKIP  $test_id (untested)"
            RESULTS+=("SKIP  $test_id")
            SKIP=$((SKIP + 1))
            ;;
        2)  # PTS_UNRESOLVED
            if $is_xfail && ! xfail_check "$(xfail_expected_reason "$test_id")" unresolved "$output"; then
                record_xfail_mismatch "$test_id" "$output"
            elif $is_xfail; then
                echo "XFAIL $test_id (expected — unresolved)"
                RESULTS+=("XFAIL $test_id")
                XFAIL=$((XFAIL + 1))
            else
                echo "UNRES $test_id (unresolved)"
                echo "$output" | tail -5 | head -3 | sed 's/^/  /'
                RESULTS+=("UNRES $test_id")
                UNRESOLVED=$((UNRESOLVED + 1))
            fi
            ;;
        124) # timeout
            if $is_xfail && ! xfail_check "$(xfail_expected_reason "$test_id")" timeout "$output"; then
                record_xfail_mismatch "$test_id" "$output"
            elif $is_xfail; then
                echo "XFAIL $test_id (expected — timeout)"
                RESULTS+=("XFAIL $test_id")
                XFAIL=$((XFAIL + 1))
            else
                echo "TIME  $test_id (timeout ${TEST_TIMEOUT}s)"
                RESULTS+=("TIME  $test_id")
                TIMEOUT_COUNT=$((TIMEOUT_COUNT + 1))
            fi
            ;;
        1)  # PTS_FAIL
            if $is_xfail && ! xfail_check "$(xfail_expected_reason "$test_id")" fail "$output"; then
                record_xfail_mismatch "$test_id" "$output"
            elif $is_xfail; then
                echo "XFAIL $test_id (expected)"
                RESULTS+=("XFAIL $test_id")
                XFAIL=$((XFAIL + 1))
            else
                echo "FAIL  $test_id (exit $rc)"
                echo "$output" | tail -10 | head -5 | sed 's/^/  /'
                RESULTS+=("FAIL  $test_id")
                FAIL=$((FAIL + 1))
            fi
            ;;
        *)  # Other exit codes (crash, signal, etc.)
            if $is_xfail && ! xfail_check "$(xfail_expected_reason "$test_id")" exit "exit $rc"$'\n'"$output"; then
                record_xfail_mismatch "$test_id" "$output"
            elif $is_xfail; then
                echo "XFAIL $test_id (expected — exit $rc)"
                RESULTS+=("XFAIL $test_id")
                XFAIL=$((XFAIL + 1))
            else
                echo "FAIL  $test_id (exit $rc)"
                echo "$output" | tail -10 | head -5 | sed 's/^/  /'
                RESULTS+=("FAIL  $test_id")
                FAIL=$((FAIL + 1))
            fi
            ;;
    esac
}

# ── Main ──────────────────────────────────────────────────

REPORT_MODE=false
LIST_MODE=false
PERSISTENT_MODE=false
INTERFACES=()

while [ $# -gt 0 ]; do
    case "$1" in
        --report) REPORT_MODE=true; shift ;;
        --list) LIST_MODE=true; shift ;;
        --persistent) PERSISTENT_MODE=true; shift ;;
        *) INTERFACES+=("$1"); shift ;;
    esac
done

verify_test_tree

if $LIST_MODE; then
    echo "Available interfaces:"
    discover_interfaces | while read -r iface; do
        count=$(discover_tests "$iface" | wc -l | tr -d ' ')
        echo "  $iface ($count tests)"
    done
    exit 0
fi

# Default: all interfaces
if [ ${#INTERFACES[@]} -eq 0 ]; then
    while IFS= read -r iface; do
        INTERFACES+=("$iface")
    done < <(discover_interfaces)
fi

if [ ${#INTERFACES[@]} -eq 0 ]; then
    conformance_setup_error "no Open POSIX Test Suite interfaces discovered under $IFACE_DIR. Run $CONFORMANCE_SOURCE_REPAIR."
    exit 1
fi

# Reject a misspelled or unvendored interface before building anything; a
# run that tested nothing must not reach the summary looking like one that
# passed.
for iface in "${INTERFACES[@]}"; do
    if [ ! -d "$IFACE_DIR/$iface" ]; then
        conformance_setup_error "interface '$iface' not found in $IFACE_DIR. Run $0 --list for the available interfaces."
        exit 1
    fi
done

for iface in "${INTERFACES[@]}"; do
    if [ -z "$(discover_tests "$iface")" ]; then
        conformance_setup_error "no Open POSIX tests were discovered for $iface under $IFACE_DIR. Run $0 --list for available interfaces."
        exit 1
    fi
done
conformance_preflight posix node || exit 1
abi_contract_stamp_prepare || exit 1
PROGRAM_INDEX_CHECKER="$KANDELO_ABI_STAMP_XTASK"
export PROGRAM_INDEX_CHECKER
# shellcheck source=scripts/conformance-program-index.sh
source "$REPO_ROOT/scripts/conformance-program-index.sh"
conformance_program_index_prepare || exit 1
conformance_check_node_rootfs || exit 1
CASE_SETUP_FILE="$(mktemp)"
trap 'rm -f "$CASE_SETUP_FILE"' EXIT

SETUP_ERROR_COUNT=0
PASS=0
FAIL=0
SKIP=0
BUILD_FAIL=0
TIMEOUT_COUNT=0
XFAIL=0
XPASS=0
UNRESOLVED=0
RESULTS=()
TOTAL=0

for iface in "${INTERFACES[@]}"; do
    echo ""
    echo "===== $iface ====="
    echo ""

    while IFS= read -r test_name; do
        TOTAL=$((TOTAL + 1))
        run_test "$iface" "$test_name"
    done < <(discover_tests "$iface")
done

# Interfaces that exist but contain no runnable tests used to exit 0 with
# TOTAL 0. Why fail it: a run that tested nothing gets cited as a pass, and
# every claim built on it must later be re-checked.
if [ "$TOTAL" -eq 0 ]; then
    echo "Error: no Open POSIX tests were discovered in: ${INTERFACES[*]}" >&2
    exit 1
fi

# ── Summary ───────────────────────────────────────────────

echo ""
echo "===== Open POSIX Test Suite Results ====="
echo "PASS:       $PASS"
echo "FAIL:       $FAIL"
echo "XFAIL:      $XFAIL"
echo "XPASS:      $XPASS"
echo "SKIP:       $SKIP"
echo "BUILD:      $BUILD_FAIL"
echo "UNRESOLVED: $UNRESOLVED"
echo "TIMEOUT:    $TIMEOUT_COUNT"
echo "SETUP:   $SETUP_ERROR_COUNT"
echo "TOTAL:      $TOTAL"
echo ""

# Group results by status
for status in PASS XPASS FAIL XFAIL BUILD UNRES SETUP TIME SKIP; do
    count=0
    for r in "${RESULTS[@]}"; do
        [[ "$r" == "$status "* ]] && count=$((count + 1))
    done
    if [ $count -gt 0 ]; then
        echo "-- ${status} ($count) --"
        for r in "${RESULTS[@]}"; do
            [[ "$r" == "$status "* ]] && echo "  $r"
        done
        echo ""
    fi
done

# ── Report mode ───────────────────────────────────────────

if $REPORT_MODE; then
    if $PERSISTENT_MODE; then
        REPORT="$REPO_ROOT/docs/posix-persistent-test-report.md"
    else
        REPORT="$REPO_ROOT/docs/posix-test-report.md"
    fi
    {
        echo "# Open POSIX Test Suite Report"
        echo ""
        echo "Generated: $(date -u '+%Y-%m-%d %H:%M UTC')"
        echo ""
        echo "Source: LTP open_posix_testsuite (conformance/interfaces)"
        echo ""
        echo "| Status | Count |"
        echo "|--------|-------|"
        echo "| PASS | $PASS |"
        echo "| FAIL | $FAIL |"
        echo "| XFAIL | $XFAIL |"
        echo "| XPASS | $XPASS |"
        echo "| SKIP | $SKIP |"
        echo "| BUILD | $BUILD_FAIL |"
        echo "| SETUP | $SETUP_ERROR_COUNT |"
        echo "| UNRESOLVED | $UNRESOLVED |"
        echo "| TIMEOUT | $TIMEOUT_COUNT |"
        echo "| **TOTAL** | **$TOTAL** |"
        echo ""

        for status in FAIL BUILD UNRES SETUP TIME; do
            count=0
            for r in "${RESULTS[@]}"; do
                [[ "$r" == "$status "* ]] && count=$((count + 1))
            done
            if [ $count -gt 0 ]; then
                case "$status" in
                    FAIL) echo "## Unexpected Failures ($count)" ;;
                    BUILD) echo "## Build Failures ($count)" ;;
                    SETUP) echo "## Setup Errors ($count)" ;;
                    UNRES) echo "## Unresolved ($count)" ;;
                    TIME) echo "## Timeouts ($count)" ;;
                esac
                echo ""
                echo "| Test | Interface |"
                echo "|------|-----------|"
                for r in "${RESULTS[@]}"; do
                    if [[ "$r" == "$status "* ]]; then
                        local_test="${r#* }"
                        local_iface="${local_test%%/*}"
                        local_name="${local_test#*/}"
                        echo "| \`$local_name\` | $local_iface |"
                    fi
                done
                echo ""
            fi
        done

        # XFAIL section
        xfail_count=0
        for r in "${RESULTS[@]}"; do
            [[ "$r" == "XFAIL "* ]] && xfail_count=$((xfail_count + 1))
        done
        if [ $xfail_count -gt 0 ]; then
            echo "## Expected Failures -- XFAIL ($xfail_count)"
            echo ""
            echo "| Test | Interface |"
            echo "|------|-----------|"
            for r in "${RESULTS[@]}"; do
                if [[ "$r" == "XFAIL "* ]]; then
                    local_test="${r#* }"
                    local_iface="${local_test%%/*}"
                    local_name="${local_test#*/}"
                    echo "| \`$local_name\` | $local_iface |"
                fi
            done
            echo ""
        fi

        echo "## Passing Tests ($PASS)"
        echo ""
        echo "<details>"
        echo "<summary>Click to expand</summary>"
        echo ""
        echo "| Test | Interface |"
        echo "|------|-----------|"
        for r in "${RESULTS[@]}"; do
            if [[ "$r" == "PASS "* ]]; then
                local_test="${r#* }"
                local_iface="${local_test%%/*}"
                local_name="${local_test#*/}"
                echo "| \`$local_name\` | $local_iface |"
            fi
        done
        echo ""
        echo "</details>"
    } > "$REPORT"
    echo "Report written to: $REPORT"
fi

# Exit with failure if there are unexpected failures
if [ "$SETUP_ERROR_COUNT" -gt 0 ] || [ $FAIL -gt 0 ] || [ $XPASS -gt 0 ] || [ $BUILD_FAIL -gt 0 ] || [ $UNRESOLVED -gt 0 ] || [ $TIMEOUT_COUNT -gt 0 ]; then
    exit 1
fi
exit 0
