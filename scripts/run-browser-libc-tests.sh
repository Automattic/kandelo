#!/bin/bash
set -euo pipefail

# Build and run libc-test tests in a headless browser.
#
# Builds the same wasm binaries as run-libc-tests.sh, then executes them
# via Playwright + BrowserComputer instead of Node.js.
#
# Usage:
#   scripts/run-browser-libc-tests.sh                    # run all categories
#   scripts/run-browser-libc-tests.sh functional          # run one category
#   scripts/run-browser-libc-tests.sh functional string   # run specific test(s)

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# WHY: the SDK driver finds its sysroot and glue dir by walking up from the
# current directory (find_project_root in crates/kandelo-cc/src/toolchain.rs), not from
# this script's location. Run from inside another Kandelo checkout, it would
# compile against THAT checkout's sysroot while the prerequisite check below
# validated this one. Pin the cwd so both agree. (The browser runner below
# also needs this cwd; it used to set it just before the npx call.)
cd "$REPO_ROOT"
# shellcheck source=scripts/conformance-prerequisites.sh
source "$REPO_ROOT/scripts/conformance-prerequisites.sh"
LIBC_TEST="$REPO_ROOT/tests/libc/libc-test"
BUILD_DIR="$REPO_ROOT/tests/libc/libc-test/build"

# ── Expected failures (same as Node.js version) ──────────────────

MATH_EXPECTED_FAIL=(acosh asinh erfc j0 jn jnf lgamma lgammaf lgammaf_r sinh tgamma y0 y0f ynf)

# Mirrors scripts/run-libc-tests.sh, which records why each entry fails.
# tls_init, popen, spawn, vfork, raise-race, fflush-exit, daemon-failure,
# execle-env and sigaltstack left both lists once they passed on Node and in
# the browser; keep the two lists in step.
FUNCTIONAL_EXPECTED_FAIL=(
    pthread_cancel
    # (ipc_msg/ipc_sem/ipc_shm pass — SYS_ipc removed from sysroot, uses direct syscalls)
)
REGRESSION_EXPECTED_FAIL=(
    malloc-brk-fail
    tls_get_new-dtv
)

# ── Browser-specific expected failures ──────────────────────────
# Tests that pass on Node.js but fail in the browser due to platform differences.
BROWSER_FUNCTIONAL_EXPECTED_FAIL=(
    # (sem_open now passes — shm_open works in browser VFS)
    setjmp_legacy       # timeout — unknown browser-specific hang
    # (pthread_cancel-points now passes — shm_open works in browser VFS)
)
BROWSER_REGRESSION_EXPECTED_FAIL=(
    # (regex-backref-0 now passes — fresh browser context prevents OOM)
    # (regex-bracket-icase now passes — fresh browser context prevents OOM)
    # (syscall-sign-extend now passes — CLOCK_REALTIME uses the high-resolution timer)
)
BROWSER_MATH_EXPECTED_FAIL=()


# ── Helpers ──────────────────────────────────────────────────────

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
# Identical to scripts/run-libc-tests.sh, the Node.js runner for this same
# suite. Conformance binaries must be built the way user software is built.
# `crates/kandelo-cc/src/flags.rs` is the single authority for the wasm32posix target
# triple, the guest syscall glue, crt1/libc ordering, the pinned wasm-ld, the
# host-imports allowance file that bounds what may stay undefined, and the
# process memory layout (8 MiB main-thread shadow stack, `--global-base`,
# `__heap_base` export). This runner used to hand-maintain a
# copy of that contract which had drifted (no `__heap_base` export, no
# `--global-base`), so the browser suite measured a memory layout no real
# Kandelo program runs under. See docs/sdk-guide.md.
#
# Deliberately NOT named CC. That name is already exported in the dev shell,
# and bash keeps the export attribute when you assign to an exported name, so
# `CC=.../wasm32posix-cc` would reach every child process this script starts,
# including any `cargo build -p xtask`, whose cc-rs build scripts would then
# compile host objects with a wasm cross-compiler.
WASM32_CC="$REPO_ROOT/sdk/bin/wasm32posix-cc"

# Common compile flags (CFLAGS_BASE excludes -I common for overlay builds).
# Only test-specific flags belong here; the SDK supplies the target,
# sysroot, `-nostdlib`, and the codegen/lowering flags. The SDK driver also
# contributes the whole executable link line: syscall glue, compiler-rt
# shims, crt1.o, libc.a, and every `-Wl,` flag.
CFLAGS_BASE=(
    -O2
    # Same reason as scripts/run-libc-tests.sh: without it clang compiles
    # libc-test's t_memfill() to return -1 unconditionally.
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

FORK_INSTRUMENT="$REPO_ROOT/scripts/run-wasm-fork-instrument.sh"

# Stamp each compiled test program with this checkout's ABI-contract digest.
source "$REPO_ROOT/scripts/abi-contract-stamp.sh"
# shellcheck source=scripts/browser-runner-accounting.sh
source "$REPO_ROOT/scripts/browser-runner-accounting.sh"

instrument_wasm() {
    local wasm="$1"
    "$FORK_INSTRUMENT" "$wasm" -o "$wasm.instr" &&
        mv "$wasm.instr" "$wasm" &&
        abi_contract_stamp "$wasm"
}

TEST_TIMEOUT=30000  # ms (for browser runner)

# ── Test discovery (same as Node.js version) ──────────────────────

discover_functional() {
    ls "$LIBC_TEST/src/functional/"*.c 2>/dev/null | while read -r f; do
        local name; name=$(basename "$f" .c)
        [ -f "$LIBC_TEST/src/functional/${name}.mk" ] && continue
        [[ "$name" == *_dso ]] && continue
        echo "$name"
    done
}

discover_regression() {
    ls "$LIBC_TEST/src/regression/"*.c 2>/dev/null | while read -r f; do
        local name; name=$(basename "$f" .c)
        [[ "$name" == *_dso ]] && continue
        echo "$name"
    done
}

discover_math() {
    ls "$LIBC_TEST/src/math/"*.c 2>/dev/null | while read -r f; do
        basename "$f" .c
    done
}

# ── Build helpers ──────────────────────────────────────────────────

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

# ── Main ───────────────────────────────────────────────────────────

CATEGORIES=()
SPECIFIC_TESTS=()

while [ $# -gt 0 ]; do
    case "$1" in
        functional|regression|math)
            CATEGORIES+=("$1"); shift
            while [ $# -gt 0 ] && [[ "$1" != functional ]] && [[ "$1" != regression ]] && [[ "$1" != math ]]; do
                SPECIFIC_TESTS+=("$1"); shift
            done
            ;;
        *) echo "Unknown argument: $1"; exit 1 ;;
    esac
done

if [ ${#CATEGORIES[@]} -eq 0 ]; then
    CATEGORIES=(functional regression math)
fi

conformance_preflight libc browser || exit 1
if [ ${#SPECIFIC_TESTS[@]} -eq 0 ]; then
    for category in "${CATEGORIES[@]}"; do
        if [ -z "$("discover_${category}")" ]; then
            conformance_setup_error "no libc-test tests were discovered for $category under $LIBC_TEST. Run $CONFORMANCE_SOURCE_REPAIR."
            exit 1
        fi
    done
fi
abi_contract_stamp_prepare || exit 1
WASM_POSIX_XTASK_BIN="${WASM_POSIX_XTASK_BIN:-$KANDELO_ABI_STAMP_XTASK}" conformance_check_browser_artifacts || exit 1
export WASM_POSIX_XTASK_BIN="${WASM_POSIX_XTASK_BIN:-$KANDELO_ABI_STAMP_XTASK}"

SETUP_ERROR_COUNT=0
PASS=0
FAIL=0
BUILD_FAIL=0
TIMEOUT_COUNT=0
XFAIL=0
XPASS=0
ERROR_COUNT=0
RESULTS=()
TOTAL=0


# Build all tests first, then run them all in the browser in one session
WASM_FILES=()
TEST_META=()  # parallel array: "category/test_name"

for category in "${CATEGORIES[@]}"; do
    echo ""
    echo "===== Building ${category} tests ====="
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

        # Build
        if ! "build_${category}" "$test_name" 2>/dev/null; then
            if missing=$(conformance_missing_build_input); then
                conformance_record_setup_error "${category}/${test_name}" "$missing"
                continue
            fi
            echo "BUILD ${category}/${test_name}"
            RESULTS+=("BUILD ${category}/${test_name}")
            BUILD_FAIL=$((BUILD_FAIL + 1))
            continue
        fi

        WASM_FILES+=("$BUILD_DIR/$category/${test_name}.wasm")
        TEST_META+=("${category}/${test_name}")
    done
done

# WHY: an absent upstream checkout discovers nothing. A successful empty
# browser session would conceal that provisioning failure as conformance.
if [ "$TOTAL" -eq 0 ]; then
    echo "Error: no libc-test tests were discovered or selected (categories: ${CATEGORIES[*]}); is tests/libc/libc-test checked out?" >&2
    exit 1
fi

echo ""
echo "===== Running ${#WASM_FILES[@]} tests in browser ====="
echo ""

# Run all built tests through the browser runner
if [ ${#WASM_FILES[@]} -gt 0 ]; then
    # Create a temp file to collect results
    RESULT_FILE=$(mktemp)
    trap "rm -f '$RESULT_FILE'" EXIT

    # Run the browser test runner with JSON output
    # Separate stdout (JSON) from stderr (status messages)
    STDERR_FILE=$(mktemp)
    RUNNER_RC=0
    set +e
    npx tsx scripts/browser-test-runner.ts --json --timeout "$TEST_TIMEOUT" \
        "${WASM_FILES[@]}" > "$RESULT_FILE" 2>"$STDERR_FILE"
    RUNNER_RC=$?
    set -e
    # Show browser runner status on stderr
    cat "$STDERR_FILE" >&2
    rm -f "$STDERR_FILE"

    # Parse JSON results and match with test metadata
    idx=0
    while IFS= read -r line; do
        # Skip non-JSON lines (stderr from browser runner)
        if [[ "$line" != "{"* ]]; then
            continue
        fi

        # Extract fields from JSON
        exitCode=$(echo "$line" | python3 -c "import sys,json; print(json.load(sys.stdin).get('exitCode',-1))" 2>/dev/null || echo "-1")
        error=$(echo "$line" | python3 -c "import sys,json; e=json.load(sys.stdin).get('error',''); print(e if e else '')" 2>/dev/null || echo "")
        duration=$(echo "$line" | python3 -c "import sys,json; print(json.load(sys.stdin).get('durationMs',0))" 2>/dev/null || echo "0")

        if [ $idx -ge ${#TEST_META[@]} ]; then
            break
        fi

        test_id="${TEST_META[$idx]}"
        category="${test_id%%/*}"
        test_name="${test_id#*/}"
        idx=$((idx + 1))

        # Determine xfail lists
        local_xfail_list=()
        case "$category" in
            functional) local_xfail_list=("${FUNCTIONAL_EXPECTED_FAIL[@]}" ${BROWSER_FUNCTIONAL_EXPECTED_FAIL[@]+"${BROWSER_FUNCTIONAL_EXPECTED_FAIL[@]}"}) ;;
            regression) local_xfail_list=("${REGRESSION_EXPECTED_FAIL[@]}" ${BROWSER_REGRESSION_EXPECTED_FAIL[@]+"${BROWSER_REGRESSION_EXPECTED_FAIL[@]}"}) ;;
            math)       local_xfail_list=("${MATH_EXPECTED_FAIL[@]}" ${BROWSER_MATH_EXPECTED_FAIL[@]+"${BROWSER_MATH_EXPECTED_FAIL[@]}"}) ;;
        esac

        is_xfail=false
        if [ ${#local_xfail_list[@]} -gt 0 ] && is_expected_fail "$test_name" "${local_xfail_list[@]}"; then
            is_xfail=true
        fi

        if [ -n "$error" ]; then
            if [ "$error" = "TIMEOUT" ]; then
                if $is_xfail; then
                    echo "XFAIL ${test_id} (expected — timeout)"
                    RESULTS+=("XFAIL ${test_id}")
                    XFAIL=$((XFAIL + 1))
                else
                    echo "TIME  ${test_id} (timeout)"
                    RESULTS+=("TIME  ${test_id}")
                    TIMEOUT_COUNT=$((TIMEOUT_COUNT + 1))
                fi
            else
                if $is_xfail; then
                    echo "XFAIL ${test_id} (expected — error)"
                    RESULTS+=("XFAIL ${test_id}")
                    XFAIL=$((XFAIL + 1))
                else
                    echo "ERROR ${test_id}: $error"
                    RESULTS+=("ERROR ${test_id}")
                    ERROR_COUNT=$((ERROR_COUNT + 1))
                fi
            fi
        elif [ "$exitCode" = "0" ]; then
            if $is_xfail; then
                echo "XPASS ${test_id} (expected fail, but passed!)"
                RESULTS+=("XPASS ${test_id}")
                XPASS=$((XPASS + 1))
            else
                echo "PASS  ${test_id} (${duration}ms)"
                RESULTS+=("PASS  ${test_id}")
                PASS=$((PASS + 1))
            fi
        else
            if $is_xfail; then
                echo "XFAIL ${test_id} (expected — exit $exitCode)"
                RESULTS+=("XFAIL ${test_id}")
                XFAIL=$((XFAIL + 1))
            else
                echo "FAIL  ${test_id} (exit $exitCode)"
                RESULTS+=("FAIL  ${test_id}")
                FAIL=$((FAIL + 1))
            fi
        fi
    done < "$RESULT_FILE"

    if [ "$idx" -lt "${#TEST_META[@]}" ]; then
        record_missing_browser_results "$idx" "$RUNNER_RC" "${TEST_META[@]}"
    else
        record_runner_exit_after_results "$RUNNER_RC" "browser-runner"
    fi
fi

# ── Summary ────────────────────────────────────────────────────────

echo ""
echo "===== Browser libc-test Results ====="
echo "PASS:    $PASS"
echo "FAIL:    $FAIL"
echo "XFAIL:   $XFAIL"
echo "XPASS:   $XPASS"
echo "BUILD:   $BUILD_FAIL"
echo "ERROR:   $ERROR_COUNT"
echo "TIMEOUT: $TIMEOUT_COUNT"
echo "SETUP:   $SETUP_ERROR_COUNT"
echo "TOTAL:   $TOTAL"
echo ""

# Group results by status
if [ ${#RESULTS[@]} -gt 0 ]; then
    for status in PASS XPASS FAIL XFAIL BUILD ERROR SETUP TIME; do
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
fi

if [ "$SETUP_ERROR_COUNT" -gt 0 ] || [ $FAIL -gt 0 ] || [ $XPASS -gt 0 ] || [ $BUILD_FAIL -gt 0 ] || [ $ERROR_COUNT -gt 0 ] || [ $TIMEOUT_COUNT -gt 0 ]; then
    exit 1
fi
exit 0
