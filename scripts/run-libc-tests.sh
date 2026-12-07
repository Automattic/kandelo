#!/bin/bash
set -euo pipefail

# Build and run libc-test tests against the kandelo.
#
# Categories: functional, regression, math, math-relaxed
#
# Usage:
#   scripts/run-libc-tests.sh                    # run all categories (functional regression math)
#   scripts/run-libc-tests.sh functional          # run one category
#   scripts/run-libc-tests.sh functional string   # run specific test(s)
#   scripts/run-libc-tests.sh --report            # run all + math-relaxed, write report to docs/libc-test-failures.md

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# WHY: the SDK driver finds its sysroot and glue dir by walking up from the
# current directory (find_project_root in crates/kandelo-cc/src/toolchain.rs), not from
# this script's location. Run from inside another Kandelo checkout, it would
# compile against THAT checkout's sysroot while the prerequisite check below
# validated this one. Pin the cwd so both agree.
cd "$REPO_ROOT"
# shellcheck source=scripts/conformance-prerequisites.sh
source "$REPO_ROOT/scripts/conformance-prerequisites.sh"
LIBC_TEST="$REPO_ROOT/tests/libc/libc-test"
BUILD_DIR="$REPO_ROOT/tests/libc/libc-test/build"
RUNNER_FIXTURE_ROOT="$BUILD_DIR/runner-fixture"

# ── Expected failures ──────────────────────────────────────
# Tests known to fail due to wasm32 soft-float precision limits (no hardware FPU rounding control).
# All failures are 1-2 ULP rounding errors or Bessel function inaccuracy near zero crossings.

MATH_EXPECTED_FAIL=(acosh asinh erfc j0 jn jnf lgamma lgammaf lgammaf_r sinh tgamma y0 y0f ynf)
MATH_RELAXED_EXPECTED_FAIL=(tgamma j0 y0 y0f)  # Tests with inline checks that bypass checkulp

# Tests blocked by fundamental Wasm limitations.
FUNCTIONAL_EXPECTED_FAIL=(
    # Asynchronous cancellation, not cancellation points. Deferred
    # cancellation is implemented and pthread_cancel-points passes. This
    # test's FIRST subcase is the async one: start_async() sets
    # PTHREAD_CANCEL_ASYNCHRONOUS, posts a semaphore, then parks in
    # `for (;;);` (src/functional/pthread_cancel.c). Wasm cannot preempt a
    # running thread, so that target never reaches a cancellation point,
    # never exits, and main's pthread_join() never returns — the per-test
    # 30 s timeout kills the run with no output at all.
    #
    # Verified 2026-09-25 by splitting the test: a variant with only the two
    # cleanup-handler subcases (which block in sleep(3), a real cancellation
    # point) passes in under a second, and a variant with only the async
    # subcase hangs exactly like the whole test. libc-test reports one result
    # per test, so there is no partial PASS. See docs/wasm-limitations.md §2.
    pthread_cancel
)
REGRESSION_EXPECTED_FAIL=(
    # The test unmaps a fixed 64 KiB hole and expects malloc(10000) to fit.
    # That is 16 pages on the 4 KiB-page systems it was written for, but one
    # page here, where the page size is WebAssembly's 64 KiB page. With brk
    # unavailable, musl's allocator needs three pages for a first small
    # allocation: measured 2026-09-26, holes of 1-2 pages fail and 3 or more
    # succeed, and a direct mmap reuses the hole correctly throughout. At the
    # test's intended 16-page geometry it passes. malloc-oom, setenv-oom, and
    # pthread_create-oom are not
    # listed: they pass once t_memfill() is compiled correctly (see
    # -fno-builtin-malloc below).
    malloc-brk-fail
    tls_get_new-dtv             # runner builds no _dso helper, so its dlopen finds no library
)
REGRESSION_FLAKY=(
    pthread_cond-smasher        # CI timing-sensitive pthread_cond stress test; can PASS or fail on slow runners
)

# How each XFAIL above is expected to fail, checked by xfail_check (see
# scripts/xfail-reasons.sh). Why: an XFAIL entry used to turn ANY failure of
# its test green, so a test that started failing for a new reason (a broken
# helper, a runner that never started the guest) stayed hidden behind its old
# rationale, and the run was cited as clean until someone re-investigated.
# Kinds this runner observes: timeout (the per-test watchdog fired), exit
# (non-zero exit; the output starts with "exit <code>"). An XFAIL that fails
# any other way is an XFAIL-MISMATCH.
xfail_expected_reason() {
    case "$1" in
        # 1-2 ULP soft-float rounding, or libc-test's own "known to be
        # broken near zeros" note for the Bessel functions.
        math/*|math-relaxed/*) echo "exit:ulperr|known to be broken near zeros" ;;
        functional/pthread_cancel) echo "timeout" ;;
        regression/malloc-brk-fail) echo "exit:malloc\(10000\) failed" ;;
        # Observed 2026-09-30: a Wasm trap in a thread worker ("null function
        # or function signature mismatch"). Cause, read from the test and
        # this runner (not yet rerun after slice 7's loader changes): the
        # runner skips *_dso.c helpers, so tls_get_new-dtv_dso.so is never
        # built or installed; dlopen("tls_get_new-dtv_dso.so") is a bare
        # name, searched in LD_LIBRARY_PATH and /lib:/usr/local/lib:/usr/lib
        # (not the working directory), and fails; each thread's dlsym(NULL,
        # "f") fails too, and calling the null f traps. Side-module TLS is
        # now supported per thread, so building and installing the DSO
        # should turn this into a real test of it. If the failure changes,
        # re-check this.
        regression/tls_get_new-dtv) echo "exit:null function or function signature mismatch" ;;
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

# ── Helper: check if a test is in an expected-failure list ──

is_expected_fail() {
    local test_name="$1"
    shift
    local list=("$@")
    for xf in "${list[@]}"; do
        [ "$xf" = "$test_name" ] && return 0
    done
    return 1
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
# abi_contract_stamp_prepare runs, whose cc-rs build scripts would then
# compile host objects with a wasm cross-compiler.
WASM32_CC="$REPO_ROOT/sdk/bin/wasm32posix-cc"

# Common compile flags (CFLAGS_BASE excludes -I common for overlay builds).
# Only test-specific flags belong here; the SDK supplies the target,
# sysroot, `-nostdlib`, and the codegen/lowering flags. The SDK driver
# also contributes the whole executable link line: syscall glue,
# compiler-rt shims, crt1.o, libc.a, and every `-Wl,` flag.
CFLAGS_BASE=(
    -O2
    # WHY: libc-test's common t_memfill() drains "libc reserves" with
    # `while (malloc(1));`. With malloc treated as a builtin, clang elides the
    # unused allocation, sees a side-effect-free infinite loop (undefined
    # behavior), and compiles t_memfill() to return -1 unconditionally. Every
    # test that calls it (malloc-oom, setenv-oom, pthread_create-oom) then
    # failed in setup with "memfill failed" before testing anything. Keep
    # malloc a real call so those tests exercise the allocator they target.
    -fno-builtin-malloc
    -D_GNU_SOURCE
)
CFLAGS=("${CFLAGS_BASE[@]}" -I"$LIBC_TEST/src/common")

COMMON_SRCS=(
    "$LIBC_TEST/src/common/print.c"
    "$LIBC_TEST/src/common/rand.c"
    "$LIBC_TEST/src/common/path.c"
    "$LIBC_TEST/src/common/setrlim.c"
    "$LIBC_TEST/src/common/fdfill.c"
    "$LIBC_TEST/src/common/memfill.c"
    "$LIBC_TEST/src/common/vmfill.c"
)

# Fork-instrumentation: apply wasm-fork-instrument so fork() can save/restore
# the call stack across WebAssembly instances. The tool auto-discovers fork
# paths via call-graph analysis (no onlylist). No-op on programs that don't
# transitively call kernel.kernel_fork.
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

# ── Test discovery ──────────────────────────────────────────

discover_functional() {
    ls "$LIBC_TEST/src/functional/"*.c 2>/dev/null | while read -r f; do
        local name
        name=$(basename "$f" .c)
        # Skip tests that need a companion .mk (DSOs, dlopen)
        [ -f "$LIBC_TEST/src/functional/${name}.mk" ] && continue
        # Skip _dso helper files (they're not standalone tests)
        [[ "$name" == *_dso ]] && continue
        echo "$name"
    done
}

discover_regression() {
    ls "$LIBC_TEST/src/regression/"*.c 2>/dev/null | while read -r f; do
        local name
        name=$(basename "$f" .c)
        # Skip _dso helper files (they're not standalone tests)
        [[ "$name" == *_dso ]] && continue
        # raise-race forks inside a signal handler 1000× across
        # multiple threads. It now passes on dev hosts after per-thread
        # signal routing landed, but on resource-constrained Linux CI
        # runners it can still exhaust process/thread limits and kill
        # the GHA agent before the test's own timeout fires. Skip on CI
        # unless explicitly requested; local PASS or TIME is acceptable.
        # Set ALLOW_RAISE_RACE=1 to override.
        if [ "${CI:-}" = "true" ] && [ "${ALLOW_RAISE_RACE:-0}" != "1" ]; then
            [[ "$name" == "raise-race" ]] && continue
        fi
        echo "$name"
    done
}

discover_math() {
    ls "$LIBC_TEST/src/math/"*.c 2>/dev/null | while read -r f; do
        basename "$f" .c
    done
}

discover_math-relaxed() {
    discover_math
}

# ── Build helpers ───────────────────────────────────────────

build_functional() {
    local test_name="$1"
    local src="$LIBC_TEST/src/functional/${test_name}.c"
    local wasm="$BUILD_DIR/functional/${test_name}.wasm"
    mkdir -p "$BUILD_DIR/functional"

    "$WASM32_CC" "${CFLAGS[@]}" \
        "$src" "${COMMON_SRCS[@]}" \
        -o "$wasm" 2>/tmp/libc-test-build-err.txt || return 1
    instrument_wasm "$wasm"
}

build_regression() {
    local test_name="$1"
    local src="$LIBC_TEST/src/regression/${test_name}.c"
    local wasm="$BUILD_DIR/regression/${test_name}.wasm"
    mkdir -p "$BUILD_DIR/regression"

    "$WASM32_CC" "${CFLAGS[@]}" \
        "$src" "${COMMON_SRCS[@]}" \
        -o "$wasm" 2>/tmp/libc-test-build-err.txt || return 1
    instrument_wasm "$wasm"
}

build_math() {
    local test_name="$1"
    local src="$LIBC_TEST/src/math/${test_name}.c"
    local wasm="$BUILD_DIR/math/${test_name}.wasm"
    mkdir -p "$BUILD_DIR/math"

    "$WASM32_CC" "${CFLAGS[@]}" \
        -I"$LIBC_TEST/src/math" \
        "$src" \
        "$LIBC_TEST/src/common/mtest.c" \
        "${COMMON_SRCS[@]}" \
        -o "$wasm" 2>/tmp/libc-test-build-err.txt || return 1
    instrument_wasm "$wasm"
}

build_math-relaxed() {
    local test_name="$1"
    local src="$LIBC_TEST/src/math/${test_name}.c"
    local wasm="$BUILD_DIR/math-relaxed/${test_name}.wasm"
    mkdir -p "$BUILD_DIR/math-relaxed"

    # Use CFLAGS_BASE (without -I common) so overlay's mtest.h shadows the original
    "$WASM32_CC" "${CFLAGS_BASE[@]}" \
        -I"$REPO_ROOT/tests/libc/libc-test-overlay" \
        -I"$LIBC_TEST/src/common" \
        -I"$LIBC_TEST/src/math" \
        "$src" \
        "$LIBC_TEST/src/common/mtest.c" \
        "${COMMON_SRCS[@]}" \
        -o "$wasm" 2>/tmp/libc-test-build-err.txt || return 1
    instrument_wasm "$wasm"
}

build_example_program() {
    local name="$1"
    local src="$REPO_ROOT/examples/${name}.c"
    local wasm="$REPO_ROOT/examples/${name}.wasm"

    [ -f "$src" ] || return 0
    # This helper is part of the guest spawn closure. Source mtime alone
    # cannot prove its ABI, syscall glue or SDK inputs are current. Build
    # it for this run, then stamp only the newly linked artifact.
    "$WASM32_CC" "${CFLAGS[@]}" \
        "$src" \
        -o "$wasm" 2>/tmp/libc-test-build-err.txt &&
        abi_contract_stamp "$wasm"
}

# ── Run a single test ───────────────────────────────────────

run_test() {
    local category="$1"
    local test_name="$2"
    local wasm="$BUILD_DIR/$category/${test_name}.wasm"
    local fixture_root=""
    local fixture_cwd=""
    local kernel_path="/usr/local/bin:/usr/bin:/bin"

    if [ "$category/$test_name" = "functional/spawn" ]; then
        fixture_root="$RUNNER_FIXTURE_ROOT"
        fixture_cwd="work"
        kernel_path="/var/lib/kandelo-tests/runner/bin:$kernel_path"
    fi

    # Determine expected-failure list for this category
    local -a xfail_list=()
    case "$category" in
        functional)    xfail_list=("${FUNCTIONAL_EXPECTED_FAIL[@]}") ;;
        regression)    xfail_list=("${REGRESSION_EXPECTED_FAIL[@]}") ;;
        math)          xfail_list=("${MATH_EXPECTED_FAIL[@]}") ;;
        math-relaxed)  xfail_list=("${MATH_RELAXED_EXPECTED_FAIL[@]}") ;;
    esac

    local is_xfail=false
    if [ ${#xfail_list[@]} -gt 0 ] && is_expected_fail "$test_name" "${xfail_list[@]}"; then
        is_xfail=true
    fi

    local is_flaky=false
    if [ "$category" = "regression" ] && [ ${#REGRESSION_FLAKY[@]} -gt 0 ] && is_expected_fail "$test_name" "${REGRESSION_FLAKY[@]}"; then
        is_flaky=true
    fi

    # Build
    if ! "build_${category}" "$test_name" 2>/dev/null; then
        local missing
        if missing=$(conformance_missing_build_input); then
            conformance_record_setup_error "${category}/${test_name}" "$missing"
            return
        fi
        local err
        err=$(head -5 /tmp/libc-test-build-err.txt 2>/dev/null || echo "(no error output)")
        echo "BUILD ${category}/${test_name}"
        echo "$err" | head -3 | sed 's/^/  /'
        RESULTS+=("BUILD ${category}/${test_name}")
        BUILD_FAIL=$((BUILD_FAIL + 1))
        return
    fi

    # Run with timeout.
    # stdin redirected to /dev/null: run-example.ts reads process.stdin
    # when not a TTY, which would drain any pipe the caller supplies.
    : > "$CASE_SETUP_FILE"
    set +e
    output=$(cd "$REPO_ROOT" && \
        KERNEL_CWD= \
        KANDELO_RUNNER_SETUP_ERROR_FILE="$CASE_SETUP_FILE" \
        KERNEL_PATH="$kernel_path" \
        KANDELO_RUNNER_FIXTURE_ROOT="$fixture_root" \
        KANDELO_RUNNER_FIXTURE_CWD="$fixture_cwd" \
        KANDELO_RUNNER_GUEST_PROGRAM= \
        KANDELO_RUNNER_VFS=isolated \
        KANDELO_RUNNER_NETWORK=offline-egress \
        KANDELO_RUNNER_BUILTINS=explicit \
        TIMEOUT="$((TEST_TIMEOUT * 1000))" \
        timeout "$((TEST_TIMEOUT + 5))" node --experimental-wasm-exnref \
            --import tsx/esm examples/run-example.ts "${wasm}" \
            </dev/null 2>&1)
    rc=$?
    set -e
    if [ -s "$CASE_SETUP_FILE" ]; then
        conformance_record_setup_error "${category}/${test_name}" "$(cat "$CASE_SETUP_FILE")"
        return
    fi

    if [ $rc -eq 0 ]; then
        if $is_flaky; then
            echo "FLAKE-PASS ${category}/${test_name}"
            RESULTS+=("FLAKE-PASS ${category}/${test_name}")
            FLAKE_PASS=$((FLAKE_PASS + 1))
        elif $is_xfail; then
            echo "XPASS ${category}/${test_name} (expected fail, but passed!)"
            RESULTS+=("XPASS ${category}/${test_name}")
            XPASS=$((XPASS + 1))
        else
            echo "PASS  ${category}/${test_name}"
            RESULTS+=("PASS  ${category}/${test_name}")
            PASS=$((PASS + 1))
        fi
    elif [ $rc -eq 124 ]; then
        if $is_flaky; then
            echo "FLAKE-TIME ${category}/${test_name} (timeout ${TEST_TIMEOUT}s)"
            RESULTS+=("FLAKE-TIME ${category}/${test_name}")
            FLAKE_TIME=$((FLAKE_TIME + 1))
        elif $is_xfail && ! xfail_check "$(xfail_expected_reason "${category}/${test_name}")" timeout "$output"; then
            record_xfail_mismatch "${category}/${test_name}" "$output"
        elif $is_xfail; then
            echo "XFAIL ${category}/${test_name} (expected — timeout)"
            RESULTS+=("XFAIL ${category}/${test_name}")
            XFAIL=$((XFAIL + 1))
        else
            echo "TIME  ${category}/${test_name} (timeout ${TEST_TIMEOUT}s)"
            RESULTS+=("TIME  ${category}/${test_name}")
            TIMEOUT_COUNT=$((TIMEOUT_COUNT + 1))
        fi
    else
        if $is_flaky; then
            echo "FLAKE-FAIL ${category}/${test_name} (exit $rc)"
            echo "$output" | tail -10 | head -5 | sed 's/^/  /'
            RESULTS+=("FLAKE-FAIL ${category}/${test_name}")
            FLAKE_FAIL=$((FLAKE_FAIL + 1))
        elif $is_xfail && ! xfail_check "$(xfail_expected_reason "${category}/${test_name}")" exit \
                "exit $rc"$'\n'"$output"; then
            record_xfail_mismatch "${category}/${test_name}" "$output"
        elif $is_xfail; then
            echo "XFAIL ${category}/${test_name} (expected)"
            RESULTS+=("XFAIL ${category}/${test_name}")
            XFAIL=$((XFAIL + 1))
        else
            echo "FAIL  ${category}/${test_name} (exit $rc)"
            echo "$output" | tail -10 | head -5 | sed 's/^/  /'
            RESULTS+=("FAIL  ${category}/${test_name}")
            FAIL=$((FAIL + 1))
        fi
    fi
}

# ── Main ────────────────────────────────────────────────────

REPORT_MODE=false
CATEGORIES=()
SPECIFIC_TESTS=()

# Parse arguments
while [ $# -gt 0 ]; do
    case "$1" in
        --report) REPORT_MODE=true; shift ;;
        functional|regression|math|math-relaxed)
            CATEGORIES+=("$1"); shift
            # Remaining args are specific tests within that category
            while [ $# -gt 0 ] && [[ "$1" != --* ]] && [[ "$1" != functional ]] && [[ "$1" != regression ]] && [[ "$1" != math ]] && [[ "$1" != math-relaxed ]]; do
                SPECIFIC_TESTS+=("$1"); shift
            done
            ;;
        *) echo "Unknown argument: $1"; exit 1 ;;
    esac
done

# Default: all categories (without math-relaxed for plain runs)
if [ ${#CATEGORIES[@]} -eq 0 ]; then
    if $REPORT_MODE; then
        CATEGORIES=(functional regression math math-relaxed)
    else
        CATEGORIES=(functional regression math)
    fi
fi

conformance_preflight libc node || exit 1
if [ ${#SPECIFIC_TESTS[@]} -eq 0 ]; then
    for category in "${CATEGORIES[@]}"; do
        if [ -z "$("discover_${category}")" ]; then
            conformance_setup_error "no libc-test tests were discovered for $category under $LIBC_TEST. Run $CONFORMANCE_SOURCE_REPAIR."
            exit 1
        fi
    done
fi
abi_contract_stamp_prepare || exit 1
# shellcheck source=scripts/conformance-program-index.sh
source "$REPO_ROOT/scripts/conformance-program-index.sh"
conformance_program_index_prepare || exit 1
conformance_check_node_rootfs || exit 1
CASE_SETUP_FILE="$(mktemp)"
trap 'rm -f "$CASE_SETUP_FILE"' EXIT

if ! build_example_program echo; then
    err=$(head -5 /tmp/libc-test-build-err.txt 2>/dev/null || echo "(no error output)")
    echo "Error: failed to build examples/echo.wasm" >&2
    echo "$err" | head -3 | sed 's/^/  /' >&2
    exit 1
fi

# WHY: posix_spawnp() must prove a PATH candidate exists with access(X_OK)
# before asking the host to launch it. The host-only exec map is intentionally
# not visible to VFS access(). The runner binds the canonical rootfs's lazy
# files to local package artifacts; this freshly compiled fixture is separate.
# Implicit convenience-program lookup is disabled: the image supplies the
# actual tool closure, so stale unrelated packages cannot fail a libc case.
# Snapshot the freshly built helper into owned guest scratch so the libc test
# exercises the real POSIX PATH lookup and the normal VFS-backed spawn path.
mkdir -p "$RUNNER_FIXTURE_ROOT/bin" "$RUNNER_FIXTURE_ROOT/work"
if [ -e "$RUNNER_FIXTURE_ROOT/bin/echo" ]; then
    chmod 0755 "$RUNNER_FIXTURE_ROOT/bin/echo"
fi
cp "$REPO_ROOT/examples/echo.wasm" "$RUNNER_FIXTURE_ROOT/bin/echo"
chmod 0555 "$RUNNER_FIXTURE_ROOT/bin/echo"

SETUP_ERROR_COUNT=0
PASS=0
FAIL=0
SKIP=0
BUILD_FAIL=0
TIMEOUT_COUNT=0
XFAIL=0
XPASS=0
FLAKE_PASS=0
FLAKE_FAIL=0
FLAKE_TIME=0
RESULTS=()
TOTAL=0

for category in "${CATEGORIES[@]}"; do
    echo ""
    echo "===== ${category} tests ====="
    echo ""

    if [ ${#SPECIFIC_TESTS[@]} -gt 0 ]; then
        tests=("${SPECIFIC_TESTS[@]}")
    else
        tests=()
        while IFS= read -r t; do
            tests+=("$t")
        done < <("discover_${category}")
    fi

    for test_name in "${tests[@]}"; do
        TOTAL=$((TOTAL + 1))
        run_test "$category" "$test_name"
    done
done

# A run that selected nothing proves nothing, and used to exit 0. Why fail
# it: a vacuous pass gets cited as validation (an empty Sortix suite was, on
# 2026-09-16), and every claim built on it must later be re-checked.
if [ "$TOTAL" -eq 0 ]; then
    echo "Error: no libc-test tests were discovered or selected (categories: ${CATEGORIES[*]}); is tests/libc/libc-test checked out?" >&2
    exit 1
fi

# ── Summary ─────────────────────────────────────────────────

echo ""
echo "===== Results ====="
echo "PASS:    $PASS"
echo "FAIL:    $FAIL"
echo "XFAIL:   $XFAIL"
echo "XPASS:   $XPASS"
echo "FLAKY:   $((FLAKE_PASS + FLAKE_FAIL + FLAKE_TIME))"
echo "BUILD:   $BUILD_FAIL"
echo "TIMEOUT: $TIMEOUT_COUNT"
echo "SETUP:   $SETUP_ERROR_COUNT"
echo "TOTAL:   $TOTAL"
echo ""

# Group results by status
for status in PASS XPASS FAIL XFAIL FLAKE-PASS FLAKE-FAIL FLAKE-TIME BUILD SETUP TIME; do
    count=0
    for r in "${RESULTS[@]}"; do
        [[ "$r" == "$status "* ]] && count=$((count + 1))
    done
    if [ $count -gt 0 ]; then
        echo "── ${status} ($count) ──"
        for r in "${RESULTS[@]}"; do
            [[ "$r" == "$status "* ]] && echo "  $r"
        done
        echo ""
    fi
done

# ── Report mode: write failures to markdown ─────────────────

if $REPORT_MODE; then
    REPORT="$REPO_ROOT/docs/libc-test-failures.md"
    {
        echo "# libc-test Failure Report"
        echo ""
        echo "Generated: $(date -u '+%Y-%m-%d %H:%M UTC')"
        echo ""
        echo "| Status | Count |"
        echo "|--------|-------|"
        echo "| PASS | $PASS |"
        echo "| FAIL | $FAIL |"
        echo "| XFAIL | $XFAIL |"
        echo "| XPASS | $XPASS |"
        echo "| FLAKY | $((FLAKE_PASS + FLAKE_FAIL + FLAKE_TIME)) |"
        echo "| BUILD | $BUILD_FAIL |"
        echo "| SETUP | $SETUP_ERROR_COUNT |"
        echo "| TIMEOUT | $TIMEOUT_COUNT |"
        echo "| **TOTAL** | **$TOTAL** |"
        echo ""

        for status in FAIL BUILD SETUP TIME; do
            count=0
            for r in "${RESULTS[@]}"; do
                [[ "$r" == "$status "* ]] && count=$((count + 1))
            done
            if [ $count -gt 0 ]; then
                case "$status" in
                    FAIL) echo "## Unexpected Failures ($count)" ;;
                    BUILD) echo "## Build Failures ($count)" ;;
                    SETUP) echo "## Setup Errors ($count)" ;;
                    TIME) echo "## Timeouts ($count)" ;;
                esac
                echo ""
                echo "| Test | Category |"
                echo "|------|----------|"
                for r in "${RESULTS[@]}"; do
                    if [[ "$r" == "$status "* ]]; then
                        local_test="${r#* }"
                        local_cat="${local_test%%/*}"
                        local_name="${local_test#*/}"
                        echo "| \`$local_name\` | $local_cat |"
                    fi
                done
                echo ""
            fi
        done

        # FLAKY section
        flaky_count=0
        for r in "${RESULTS[@]}"; do
            [[ "$r" == "FLAKE-"* ]] && flaky_count=$((flaky_count + 1))
        done
        if [ $flaky_count -gt 0 ]; then
            echo "## Flaky Tests ($flaky_count)"
            echo ""
            echo "These tests are timing-sensitive under CI load and are not reliable merge gates."
            echo ""
            echo "| Status | Test | Category |"
            echo "|--------|------|----------|"
            for r in "${RESULTS[@]}"; do
                if [[ "$r" == "FLAKE-"* ]]; then
                    local_status="${r%% *}"
                    local_test="${r#* }"
                    local_cat="${local_test%%/*}"
                    local_name="${local_test#*/}"
                    echo "| $local_status | \`$local_name\` | $local_cat |"
                fi
            done
            echo ""
        fi

        # XFAIL section
        xfail_count=0
        for r in "${RESULTS[@]}"; do
            [[ "$r" == "XFAIL "* ]] && xfail_count=$((xfail_count + 1))
        done
        if [ $xfail_count -gt 0 ]; then
            echo "## Expected Failures — XFAIL ($xfail_count)"
            echo ""
            echo "These tests fail due to known Wasm limitations: soft-float precision (math),"
            echo "missing cancel-point asm, opaque stack, no dlopen, or no file-backed mmap."
            echo ""
            echo "| Test | Category |"
            echo "|------|----------|"
            for r in "${RESULTS[@]}"; do
                if [[ "$r" == "XFAIL "* ]]; then
                    local_test="${r#* }"
                    local_cat="${local_test%%/*}"
                    local_name="${local_test#*/}"
                    echo "| \`$local_name\` | $local_cat |"
                fi
            done
            echo ""
        fi

        # XPASS section
        xpass_count=0
        for r in "${RESULTS[@]}"; do
            [[ "$r" == "XPASS "* ]] && xpass_count=$((xpass_count + 1))
        done
        if [ $xpass_count -gt 0 ]; then
            echo "## Unexpected Passes — XPASS ($xpass_count)"
            echo ""
            echo "These tests were expected to fail but passed. Consider removing them from the expected-failure list."
            echo ""
            echo "| Test | Category |"
            echo "|------|----------|"
            for r in "${RESULTS[@]}"; do
                if [[ "$r" == "XPASS "* ]]; then
                    local_test="${r#* }"
                    local_cat="${local_test%%/*}"
                    local_name="${local_test#*/}"
                    echo "| \`$local_name\` | $local_cat |"
                fi
            done
            echo ""
        fi

        echo "## Passing Tests ($PASS)"
        echo ""
        echo "<details>"
        echo "<summary>Click to expand</summary>"
        echo ""
        echo "| Test | Category |"
        echo "|------|----------|"
        for r in "${RESULTS[@]}"; do
            if [[ "$r" == "PASS "* ]]; then
                local_test="${r#* }"
                local_cat="${local_test%%/*}"
                local_name="${local_test#*/}"
                echo "| \`$local_name\` | $local_cat |"
            fi
        done
        echo ""
        echo "</details>"
    } > "$REPORT"
    echo "Report written to: $REPORT"
fi

# Exit with error if any unexpected failures
if [ "$SETUP_ERROR_COUNT" -gt 0 ] || [ $FAIL -gt 0 ] || [ $XPASS -gt 0 ] || [ $BUILD_FAIL -gt 0 ] || [ $TIMEOUT_COUNT -gt 0 ]; then
    exit 1
fi
