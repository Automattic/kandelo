#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
source "$REPO_ROOT/scripts/wasm-artifact-guards.sh"

for tool in wat2wasm wasm-objdump wasm-opt wasm-dis; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "ERROR: required test tool is unavailable: $tool" >&2
        exit 1
    fi
done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cat >"$work/abi.wat" <<'WAT'
(module
  (func $internal_abi_name (export "__abi_version") (result i32)
    i32.const 18))
WAT
wat2wasm --debug-names "$work/abi.wat" -o "$work/abi.wasm"

cat >"$work/target-aware-exec.wat" <<'WAT'
(module
  (func (export "kernel_exec_target_size"))
  (func (export "kernel_exec_target_read"))
  (func (export "kernel_exec_target_cancel"))
  (func (export "kernel_launch_exec"))
  (func (export "kernel_computer_request"))
  (func (export "kernel_launch_spawn")))
WAT
wat2wasm "$work/target-aware-exec.wat" -o "$work/target-aware-exec.wasm"

cat >"$work/hybrid-exec.wat" <<'WAT'
(module
  (func (export "kernel_exec_target_size"))
  (func (export "kernel_exec_target_read"))
  (func (export "kernel_exec_target_cancel"))
  (func (export "kernel_launch_exec"))
  (func (export "kernel_computer_request"))
  (func (export "kernel_launch_spawn"))
  (func (export "kernel_exec_prepare"))
  (func (export "kernel_exec_setup"))
  (func (export "kernel_exec_setup_for_thread"))
  (func (export "kernel_execve"))
  (func (export "kernel_execveat")))
WAT
wat2wasm "$work/hybrid-exec.wat" -o "$work/hybrid-exec.wasm"

# Legacy Asyncify is identified by its exports. A program that only
# contains the text (Binaryen's wasm-opt implements the transform) is not
# a legacy artifact; one that exports asyncify_* is.
cat >"$work/asyncify-text.wat" <<'WAT'
(module
  (memory 1)
  (data (i32.const 0) "asyncify_start_unwind asyncify_get_state")
  (func (export "main")))
WAT
wat2wasm "$work/asyncify-text.wat" -o "$work/asyncify-text.wasm"
cat >"$work/asyncify-export.wat" <<'WAT'
(module
  (func (export "asyncify_start_unwind")))
WAT
wat2wasm "$work/asyncify-export.wat" -o "$work/asyncify-export.wasm"
if ! (unset WASM_POSIX_FORK_INSTRUMENT; \
      wasm_require_no_legacy_asyncify "$work/asyncify-text.wasm"); then
    echo "ERROR: a module containing only the text asyncify_ was refused" >&2
    exit 1
fi
if (unset WASM_POSIX_FORK_INSTRUMENT; \
    wasm_require_no_legacy_asyncify "$work/asyncify-export.wasm") \
    2>"$work/asyncify-export.error"; then
    echo "ERROR: a module exporting asyncify_start_unwind was accepted" >&2
    exit 1
fi
grep -F "refusing legacy Asyncify wasm artifact" "$work/asyncify-export.error" >/dev/null || {
    echo "ERROR: the legacy Asyncify refusal did not name the failure" >&2
    cat "$work/asyncify-export.error" >&2
    exit 1
}

if ! declare -F wasm_require_target_aware_exec_authority >/dev/null; then
    echo "ERROR: target-aware exec artifact guard is unavailable" >&2
    exit 1
fi
if ! wasm_require_target_aware_exec_authority "$work/target-aware-exec.wasm"; then
    echo "ERROR: target-aware exec artifact was rejected" >&2
    exit 1
fi
if wasm_require_target_aware_exec_authority "$work/hybrid-exec.wasm"; then
    echo "ERROR: hybrid target-aware/legacy exec artifact was accepted" >&2
    exit 1
fi

real_objdump="$(command -v wasm-objdump)"
mkdir "$work/bin"
missing_structural_tool="$work/bin/missing-wasm-fork-instrument"
cat >"$work/bin/wasm-objdump" <<'SH'
#!/usr/bin/env bash
if [ "${1:-}" = "-d" ] && [ "${2:-}" = "${FAIL_WASM_OBJDUMP_PATH:-}" ]; then
    exit 1
fi
exec "$REAL_WASM_OBJDUMP" "$@"
SH
chmod +x "$work/bin/wasm-objdump"

assert_extracts_abi() {
    local path="$1"
    local description="$2"
    local actual

    actual="$(wasm_extract_abi_version "$path")"
    [ "$actual" = 18 ] || {
        echo "ERROR: primary ABI extraction returned $actual for $description" >&2
        exit 1
    }
    actual="$(
        WASM_POSIX_FORK_INSTRUMENT="$missing_structural_tool" \
            PATH="$work/bin:$PATH" REAL_WASM_OBJDUMP="$real_objdump" \
            FAIL_WASM_OBJDUMP_PATH="$path" wasm_extract_abi_version "$path"
    )"
    [ "$actual" = 18 ] || {
        echo "ERROR: Binaryen ABI extraction returned $actual for $description" >&2
        exit 1
    }
}

assert_rejects_abi() {
    local path="$1"
    local description="$2"

    if wasm_extract_abi_version "$path" >/dev/null 2>&1; then
        echo "ERROR: primary ABI extraction accepted $description" >&2
        exit 1
    fi
    if WASM_POSIX_FORK_INSTRUMENT="$missing_structural_tool" \
        PATH="$work/bin:$PATH" REAL_WASM_OBJDUMP="$real_objdump" \
        FAIL_WASM_OBJDUMP_PATH="$path" \
        wasm_extract_abi_version "$path" >/dev/null 2>&1; then
        echo "ERROR: Binaryen ABI extraction accepted $description" >&2
        exit 1
    fi
}

assert_classifies_unsafe_abi() {
    local path="$1"
    local description="$2"
    local extract_status=0

    wasm_extract_abi_version "$path" >/dev/null 2>&1 || extract_status=$?
    [ "$extract_status" -gt 1 ] || {
        echo "ERROR: ABI extraction classified $description as an absent export (status $extract_status)" >&2
        exit 1
    }
    if ! wasm_has_stale_abi "$path" 18; then
        echo "ERROR: stale-ABI predicate accepted $description" >&2
        exit 1
    fi

    extract_status=0
    WASM_POSIX_FORK_INSTRUMENT="$missing_structural_tool" \
        PATH="$work/bin:$PATH" REAL_WASM_OBJDUMP="$real_objdump" \
        FAIL_WASM_OBJDUMP_PATH="$path" \
        wasm_extract_abi_version "$path" >/dev/null 2>&1 || extract_status=$?
    [ "$extract_status" -gt 1 ] || {
        echo "ERROR: fallback ABI extraction classified $description as absent (status $extract_status)" >&2
        exit 1
    }
    if ! WASM_POSIX_FORK_INSTRUMENT="$missing_structural_tool" \
        PATH="$work/bin:$PATH" REAL_WASM_OBJDUMP="$real_objdump" \
        FAIL_WASM_OBJDUMP_PATH="$path" wasm_has_stale_abi "$path" 18; then
        echo "ERROR: stale-ABI predicate accepted $description after the primary decoder failed" >&2
        exit 1
    fi
}

mkdir "$work/no-objdump-bin"
cat >"$work/no-objdump-bin/wasm-objdump" <<'SH'
#!/usr/bin/env bash
exit 99
SH
chmod +x "$work/no-objdump-bin/wasm-objdump"

cat >"$work/bin/structural-identity-tool" <<'SH'
#!/usr/bin/env bash
case "${1:-}" in
    --artifact-identity)
        [ "$#" -eq 2 ] || exit 64
        if [ -n "${MOCK_IDENTITY_RECORD:-}" ]; then
            printf '%s\n' "$MOCK_IDENTITY_RECORD"
            exit 0
        fi
        state="${MOCK_ABI_STATE:-present}"
        case "$state" in
            present) version="${MOCK_ABI_VERSION:-18}" ;;
            missing|invalid) version=- ;;
            *) exit 65 ;;
        esac
        printf '0\t1\t0\t%s\t%s\t%s\t0\n' \
            "$state" "$version" "${MOCK_IMPORTS_FORK:-1}"
        ;;
    --reserved-env-imports)
        [ "$#" -eq 2 ] || exit 64
        [ "${MOCK_RESERVED_IMPORT_STATUS:-0}" -eq 0 ] || \
            exit "$MOCK_RESERVED_IMPORT_STATUS"
        [ -z "${MOCK_RESERVED_IMPORTS:-}" ] || \
            printf '%s\n' "$MOCK_RESERVED_IMPORTS"
        ;;
    *) exit 64 ;;
esac
SH
chmod +x "$work/bin/structural-identity-tool"

# The structural identity decoder owns these predicates when installed. A
# deliberately unusable WABT binary proves neither helper silently falls back
# to full-module text decoding for a large ABI 43 artifact.
structural_path="$work/bin/structural-identity-tool"
cat >"$work/structural-side.wat" <<'WAT'
(module
  (import "env" "memory" (memory 1))
  (func (export "side_value") (result i32)
    i32.const 17))
WAT
wat2wasm --enable-annotations "$work/structural-side.wat" \
    -o "$work/structural-side-base.wasm"
# wasm-ld puts the dylink.0 MEM_INFO custom section immediately after the
# header. WABT appends custom annotations even with a placement hint, so build
# the exact structural role marker around its otherwise normal fixture bytes.
{
    dd if="$work/structural-side-base.wasm" bs=8 count=1 2>/dev/null
    printf '\000\017\010dylink.0\001\004\000\000\000\000'
    dd if="$work/structural-side-base.wasm" bs=8 skip=1 2>/dev/null
} >"$work/structural-side.wasm"

# ABI 43 C++ side modules contain proposal encodings that the installed WABT
# can partially print before returning nonzero. Loader role and import policy
# must use the wasmparser-backed identity as one exact result, never trust
# partial WABT stdout, and never fall back after an installed decoder fails.
side_identity=$'0\t1\t0\tmissing\t-\t0\t0\t0\t1\t1\t1\t0'
role_status=0
role="$(
    WASM_POSIX_FORK_INSTRUMENT="$structural_path" \
        MOCK_IDENTITY_RECORD="$side_identity" \
        PATH="$work/no-objdump-bin:$PATH" \
        wasm_artifact_role "$work/structural-side.wasm"
)" || role_status=$?
[ "$role_status" -eq 0 ] && [ "$role" = side-module ] || {
    echo "ERROR: structural loader identity did not classify a modern side module" >&2
    exit 1
}
arch_status=0
arch="$(
    WASM_POSIX_FORK_INSTRUMENT="$structural_path" \
        MOCK_IDENTITY_RECORD="$side_identity" \
        PATH="$work/no-objdump-bin:$PATH" \
        wasm_validate_side_module_imports "$work/structural-side.wasm"
)" || arch_status=$?
[ "$arch_status" -eq 0 ] && [ "$arch" = wasm32 ] || {
    echo "ERROR: structural loader identity did not validate modern side imports" >&2
    exit 1
}

role_status=0
WASM_POSIX_FORK_INSTRUMENT="$structural_path" \
    MOCK_IDENTITY_RECORD=malformed \
    wasm_artifact_role "$work/structural-side.wasm" >/dev/null 2>&1 || \
    role_status=$?
[ "$role_status" -gt 1 ] || {
    echo "ERROR: side role fell back after structural decoder failure" >&2
    exit 1
}
arch_status=0
WASM_POSIX_FORK_INSTRUMENT="$structural_path" \
    MOCK_IDENTITY_RECORD=malformed \
    wasm_validate_side_module_imports "$work/structural-side.wasm" \
        >/dev/null 2>&1 || arch_status=$?
[ "$arch_status" -gt 1 ] || {
    echo "ERROR: side import policy fell back after structural decoder failure" >&2
    exit 1
}

role_status=0
WASM_POSIX_FORK_INSTRUMENT="$missing_structural_tool" \
    PATH="$work/no-objdump-bin:$PATH" \
    wasm_artifact_role "$work/structural-side.wasm" >/dev/null 2>&1 || \
    role_status=$?
[ "$role_status" -gt 1 ] || {
    echo "ERROR: side role accepted when both structural and WABT decoders failed" >&2
    exit 1
}
arch_status=0
WASM_POSIX_FORK_INSTRUMENT="$missing_structural_tool" \
    PATH="$work/no-objdump-bin:$PATH" \
    wasm_validate_side_module_imports "$work/structural-side.wasm" \
        >/dev/null 2>&1 || arch_status=$?
[ "$arch_status" -gt 1 ] || {
    echo "ERROR: side import policy accepted when both decoders failed" >&2
    exit 1
}

actual="$(
    WASM_POSIX_FORK_INSTRUMENT="$structural_path" \
        PATH="$work/no-objdump-bin:$PATH" wasm_extract_abi_version "$work/abi.wasm"
)"
[ "$actual" = 18 ] || {
    echo "ERROR: structural ABI extraction returned $actual" >&2
    exit 1
}
if ! WASM_POSIX_FORK_INSTRUMENT="$structural_path" \
    PATH="$work/no-objdump-bin:$PATH" wasm_imports_kernel_fork "$work/abi.wasm"; then
    echo "ERROR: structural identity lost the kernel_fork import" >&2
    exit 1
fi
if WASM_POSIX_FORK_INSTRUMENT="$structural_path" MOCK_IMPORTS_FORK=0 \
    PATH="$work/no-objdump-bin:$PATH" wasm_imports_kernel_fork "$work/abi.wasm"; then
    echo "ERROR: structural identity invented a kernel_fork import" >&2
    exit 1
fi

structural_status=0
WASM_POSIX_FORK_INSTRUMENT="$structural_path" MOCK_ABI_STATE=missing \
    PATH="$work/no-objdump-bin:$PATH" \
    wasm_extract_abi_version "$work/abi.wasm" >/dev/null 2>&1 || structural_status=$?
[ "$structural_status" -eq 1 ] || {
    echo "ERROR: structural identity returned $structural_status for a missing ABI export" >&2
    exit 1
}
structural_status=0
WASM_POSIX_FORK_INSTRUMENT="$structural_path" MOCK_ABI_STATE=invalid \
    PATH="$work/no-objdump-bin:$PATH" \
    wasm_extract_abi_version "$work/abi.wasm" >/dev/null 2>&1 || structural_status=$?
[ "$structural_status" -gt 1 ] || {
    echo "ERROR: structural identity returned $structural_status for an invalid ABI export" >&2
    exit 1
}
structural_status=0
WASM_POSIX_FORK_INSTRUMENT="$structural_path" MOCK_IDENTITY_RECORD=malformed \
    PATH="$work/no-objdump-bin:$PATH" \
    wasm_extract_abi_version "$work/abi.wasm" >/dev/null 2>&1 || structural_status=$?
[ "$structural_status" -eq 2 ] || {
    echo "ERROR: malformed structural identity returned $structural_status instead of 2" >&2
    exit 1
}

assert_extracts_abi "$work/abi.wasm" "an implicit return"

cat >"$work/folded-command-wrapper-abi.wat" <<'WAT'
(module
  (func $__wasm_call_ctors)
  (func $__wasm_posix_user_abi_version.command_export
      (export "__abi_version") (result i32)
    call $__wasm_call_ctors
    i32.const 18))
WAT
wat2wasm --debug-names "$work/folded-command-wrapper-abi.wat" \
    -o "$work/folded-command-wrapper-abi.wasm"
assert_extracts_abi \
    "$work/folded-command-wrapper-abi.wasm" \
    "a constant-folded wasm-ld command wrapper"

cat >"$work/malformed-folded-leading-signature-abi.wat" <<'WAT'
(module
  (func $unexpected_result (result i32)
    i32.const 7)
  (func (export "__abi_version") (result i32)
    call $unexpected_result
    i32.const 18))
WAT
wat2wasm --no-check --debug-names "$work/malformed-folded-leading-signature-abi.wat" \
    -o "$work/malformed-folded-leading-signature-abi.wasm"
assert_rejects_abi \
    "$work/malformed-folded-leading-signature-abi.wasm" \
    "a folded wrapper whose leading callee is not () -> ()"
assert_classifies_unsafe_abi \
    "$work/malformed-folded-leading-signature-abi.wasm" \
    "a malformed folded wrapper signature"

cat >"$work/malformed-delegated-leading-signature-abi.wat" <<'WAT'
(module
  (func $unexpected_result (result i32)
    i32.const 7)
  (func $constant_abi (result i32)
    i32.const 18)
  (func (export "__abi_version") (result i32)
    call $unexpected_result
    call $constant_abi))
WAT
wat2wasm --no-check --debug-names "$work/malformed-delegated-leading-signature-abi.wat" \
    -o "$work/malformed-delegated-leading-signature-abi.wasm"
assert_rejects_abi \
    "$work/malformed-delegated-leading-signature-abi.wasm" \
    "a delegated wrapper whose leading callee is not () -> ()"
assert_classifies_unsafe_abi \
    "$work/malformed-delegated-leading-signature-abi.wasm" \
    "a malformed delegated leading signature"

cat >"$work/malformed-delegated-abi-signature.wat" <<'WAT'
(module
  (func $initializer)
  (func $wrong_result (result i64)
    i32.const 18)
  (func (export "__abi_version") (result i32)
    call $initializer
    call $wrong_result))
WAT
wat2wasm --no-check --debug-names "$work/malformed-delegated-abi-signature.wat" \
    -o "$work/malformed-delegated-abi-signature.wasm"
assert_rejects_abi \
    "$work/malformed-delegated-abi-signature.wasm" \
    "a delegated constant callee that is not () -> i32"
assert_classifies_unsafe_abi \
    "$work/malformed-delegated-abi-signature.wasm" \
    "a malformed delegated ABI signature"

cat >"$work/nested-folded-command-wrapper-abi.wat" <<'WAT'
(module
  (func $__wasm_call_ctors)
  (func $__wasm_posix_user_abi_version.folded (result i32)
    call $__wasm_call_ctors
    i32.const 18)
  (func $__wasm_posix_user_abi_version.command_export
      (export "__abi_version") (result i32)
    call $__wasm_call_ctors
    call $__wasm_posix_user_abi_version.folded))
WAT
wat2wasm --debug-names "$work/nested-folded-command-wrapper-abi.wat" \
    -o "$work/nested-folded-command-wrapper-abi.wasm"
assert_rejects_abi \
    "$work/nested-folded-command-wrapper-abi.wasm" \
    "a delegating wrapper that targets another folded wrapper"

cat >"$work/explicit-return-abi.wat" <<'WAT'
(module
  (func $internal_abi_name (export "__abi_version") (result i32)
    i32.const 18
    return))
WAT
wat2wasm --debug-names "$work/explicit-return-abi.wat" -o "$work/explicit-return-abi.wasm"
assert_extracts_abi "$work/explicit-return-abi.wasm" "an explicit return"

cat >"$work/dynamic-abi.wat" <<'WAT'
(module
  (global $abi i32 (i32.const 18))
  (func (export "__abi_version") (result i32)
    i32.const 18
    drop
    global.get $abi))
WAT
wat2wasm "$work/dynamic-abi.wat" -o "$work/dynamic-abi.wasm"
assert_rejects_abi "$work/dynamic-abi.wasm" "a nonconstant export"

cat >"$work/conditional-dynamic-abi.wat" <<'WAT'
(module
  (global $choose i32 (i32.const 0))
  (global $abi i32 (i32.const 19))
  (func (export "_start"))
  (func (export "__abi_version") (result i32)
    global.get $choose
    if
      i32.const 18
      return
    end
    global.get $abi))
WAT
wat2wasm "$work/conditional-dynamic-abi.wat" -o "$work/conditional-dynamic-abi.wasm"
assert_rejects_abi "$work/conditional-dynamic-abi.wasm" "a conditionally constant export"
assert_classifies_unsafe_abi "$work/conditional-dynamic-abi.wasm" "a conditionally computed ABI export"
if wasm_has_missing_exports "$work/conditional-dynamic-abi.wasm" __abi_version _start; then
    echo "ERROR: resolver-shaped fixture is missing its required exports" >&2
    exit 1
fi
wasm_require_fork_instrumentation_if_needed "$work/conditional-dynamic-abi.wasm"

cat >"$work/multiple-constant-abi.wat" <<'WAT'
(module
  (func (export "__abi_version") (result i32)
    i32.const 18
    i32.const 19
    drop))
WAT
wat2wasm "$work/multiple-constant-abi.wat" -o "$work/multiple-constant-abi.wasm"
assert_rejects_abi "$work/multiple-constant-abi.wasm" "multiple constants"

cat >"$work/argument-abi.wat" <<'WAT'
(module
  (func (export "__abi_version") (param i32) (result i32)
    i32.const 18))
WAT
wat2wasm "$work/argument-abi.wat" -o "$work/argument-abi.wasm"
assert_rejects_abi "$work/argument-abi.wasm" "an argument-bearing export"
assert_classifies_unsafe_abi "$work/argument-abi.wasm" "an argument-bearing ABI export"

cat >"$work/no-abi.wat" <<'WAT'
(module
  (func (export "_start")))
WAT
wat2wasm "$work/no-abi.wat" -o "$work/no-abi.wasm"
no_abi_status=0
wasm_extract_abi_version "$work/no-abi.wasm" >/dev/null 2>&1 || no_abi_status=$?
[ "$no_abi_status" -eq 1 ] || {
    echo "ERROR: absent optional ABI export returned status $no_abi_status instead of 1" >&2
    exit 1
}
if wasm_has_stale_abi "$work/no-abi.wasm" 18; then
    echo "ERROR: stale-ABI predicate rejected a genuinely absent optional ABI export" >&2
    exit 1
fi

cat >"$work/unapproved-reserved-import.wat" <<'WAT'
(module
  (import "env" "__wasm_posix_after_fork_child" (func))
  (func (export "_start")))
WAT
wat2wasm "$work/unapproved-reserved-import.wat" \
    -o "$work/unapproved-reserved-import.wasm"
reserved_import_error="$work/unapproved-reserved-import.error"
if WASM_POSIX_FORK_INSTRUMENT="$missing_structural_tool" \
    wasm_require_approved_reserved_env_imports \
    "$work/unapproved-reserved-import.wasm" 2>"$reserved_import_error"; then
    echo "ERROR: unapproved reserved env import was accepted" >&2
    exit 1
fi
grep -Fqx \
    '       env.__wasm_posix_after_fork_child' \
    "$reserved_import_error" || {
    echo "ERROR: rejected reserved env import was not identified exactly" >&2
    cat "$reserved_import_error" >&2
    exit 1
}

cat >"$work/approved-reserved-import.wat" <<'WAT'
(module
  (import "env" "__wasm_posix_example" (func))
  (func (export "_start")))
WAT
wat2wasm "$work/approved-reserved-import.wat" \
    -o "$work/approved-reserved-import.wasm"

# The approval comes from the generated allowance
# (libc/glue/kandelo-host-imports.txt, from HOST_ENV_IMPORTS), not from a list
# in the guard: a name counts as approved only when the allowance has it, on
# both inspection paths.
example_imports="$work/example-imports.txt"
{ cat "$REPO_ROOT/libc/glue/kandelo-host-imports.txt"; echo __wasm_posix_example; } >"$example_imports"
for tool in "$missing_structural_tool" ""; do
    if ! KANDELO_HOST_IMPORTS_FILE="$example_imports" \
        WASM_POSIX_FORK_INSTRUMENT="$tool" \
        wasm_require_approved_reserved_env_imports \
        "$work/approved-reserved-import.wasm"; then
        echo "ERROR: reserved import refused though the host-import allowance has it (tool='$tool')" >&2
        exit 1
    fi
    if WASM_POSIX_FORK_INSTRUMENT="$tool" \
        wasm_require_approved_reserved_env_imports \
        "$work/approved-reserved-import.wasm" 2>/dev/null; then
        echo "ERROR: reserved import approved without an entry in the host-import allowance (tool='$tool')" >&2
        exit 1
    fi
done
if KANDELO_HOST_IMPORTS_FILE="$work/does-not-exist.txt" \
    wasm_require_approved_reserved_env_imports \
    "$work/approved-reserved-import.wasm" 2>/dev/null; then
    echo "ERROR: reserved import approved with a missing host-import allowance" >&2
    exit 1
fi

cat >"$work/nonreserved-import.wat" <<'WAT'
(module
  (import "env" "package_owned_callback" (func))
  (func (export "_start")))
WAT
wat2wasm "$work/nonreserved-import.wat" -o "$work/nonreserved-import.wasm"
WASM_POSIX_FORK_INSTRUMENT="$missing_structural_tool" \
    wasm_require_approved_reserved_env_imports "$work/nonreserved-import.wasm"

# Entry points of the sysroot platform libraries. The host implements none of
# them, so an import is always a link that missed sysroot/lib/lib{drm,gbm,EGL,
# GLESv2}.a — the shape that shipped an sdl2.wasm dying on env.drmAuthMagic.
cat >"$work/platform-library-import.wat" <<'WAT'
(module
  (import "env" "drmAuthMagic" (func (param i32 i32) (result i32)))
  (import "env" "gbm_surface_create" (func (result i32)))
  (import "env" "eglGetPlatformDisplay" (func (result i32)))
  (import "env" "glPixelStorei" (func (param i32 i32)))
  (func (export "_start")))
WAT
wat2wasm "$work/platform-library-import.wat" \
    -o "$work/platform-library-import.wasm"
platform_import_error="$work/platform-library-import.error"
if WASM_POSIX_FORK_INSTRUMENT="$missing_structural_tool" \
    wasm_require_approved_reserved_env_imports \
    "$work/platform-library-import.wasm" 2>"$platform_import_error"; then
    echo "ERROR: unresolved sysroot platform-library import was accepted" >&2
    exit 1
fi
for identity in env.drmAuthMagic env.gbm_surface_create \
    env.eglGetPlatformDisplay env.glPixelStorei; do
    grep -Fqx "       $identity" "$platform_import_error" || {
        echo "ERROR: platform-library rejection did not name $identity" >&2
        cat "$platform_import_error" >&2
        exit 1
    }
done

# The platform-library families match on an uppercase tail (or `gbm_`), so
# ordinary lowercase package symbols that merely share a prefix stay legal.
cat >"$work/platform-lookalike-import.wat" <<'WAT'
(module
  (import "env" "glob" (func (result i32)))
  (import "env" "drmgetenv" (func (result i32)))
  (import "env" "eglue" (func (result i32)))
  (import "env" "gbmfoo" (func (result i32)))
  (func (export "_start")))
WAT
wat2wasm "$work/platform-lookalike-import.wat" \
    -o "$work/platform-lookalike-import.wasm"
WASM_POSIX_FORK_INSTRUMENT="$missing_structural_tool" \
    wasm_require_approved_reserved_env_imports \
    "$work/platform-lookalike-import.wasm"

# Modern ABI 43 modules use the wasmparser-backed structural decoder. An
# unusable WABT fallback proves this check does not reinterpret a decoder
# limitation as either approval or rejection.
if ! WASM_POSIX_FORK_INSTRUMENT="$structural_path" \
    KANDELO_HOST_IMPORTS_FILE="$example_imports" \
    MOCK_RESERVED_IMPORTS=$'func\tenv.__wasm_posix_example' \
    PATH="$work/no-objdump-bin:$PATH" \
    wasm_require_approved_reserved_env_imports "$work/approved-reserved-import.wasm"; then
    echo "ERROR: structural reserved-import guard rejected its approved host API" >&2
    exit 1
fi
structural_reserved_error="$work/structural-reserved-import.error"
if WASM_POSIX_FORK_INSTRUMENT="$structural_path" \
    MOCK_RESERVED_IMPORTS=$'func\tenv.__wasm_posix_after_fork_child' \
    PATH="$work/no-objdump-bin:$PATH" \
    wasm_require_approved_reserved_env_imports \
        "$work/unapproved-reserved-import.wasm" 2>"$structural_reserved_error"; then
    echo "ERROR: structural reserved-import guard accepted a private libc helper" >&2
    exit 1
fi
grep -Fqx '       env.__wasm_posix_after_fork_child' \
    "$structural_reserved_error" || {
    echo "ERROR: structural reserved-import rejection lost its exact identity" >&2
    cat "$structural_reserved_error" >&2
    exit 1
}
if WASM_POSIX_FORK_INSTRUMENT="$structural_path" \
    MOCK_RESERVED_IMPORT_STATUS=1 PATH="$work/no-objdump-bin:$PATH" \
    wasm_require_approved_reserved_env_imports \
        "$work/unapproved-reserved-import.wasm" >/dev/null 2>&1; then
    echo "ERROR: reserved-import guard fell back after a structural decoder failure" >&2
    exit 1
fi

# The bottle inspector limits each validator child to 16 MiB of regular-file
# output. Large programs such as Ruby legitimately produce more structural
# decoder text than that, so ABI validation must consume it as a stream rather
# than asking Bash to materialize it as a here-string temporary file.
mkdir "$work/inflated-details-bin"
cat >"$work/inflated-details-bin/wasm-objdump" <<'SH'
#!/usr/bin/env bash
if [ "${1:-}" = "-x" ]; then
    awk 'BEGIN {
        line = "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"
        for (i = 0; i < 265000; i++) print line
    }'
fi
exec "$REAL_WASM_OBJDUMP" "$@"
SH
chmod +x "$work/inflated-details-bin/wasm-objdump"
inflated_details_bytes="$(
    PATH="$work/inflated-details-bin:$PATH" REAL_WASM_OBJDUMP="$real_objdump" \
        wasm-objdump -x "$work/abi.wasm" | wc -c | tr -d ' '
)"
[ "$inflated_details_bytes" -gt $((16 * 1024 * 1024)) ] || {
    echo "ERROR: large ABI fixture did not cross the inspector's 16 MiB boundary" >&2
    exit 1
}

python3 - \
    "$REPO_ROOT/scripts/wasm-artifact-guards.sh" \
    "$work/abi.wasm" \
    "$work/no-abi.wasm" \
    "$work/argument-abi.wasm" \
    "$work/inflated-details-bin" \
    "$real_objdump" <<'PY'
import os
import resource
import subprocess
import sys

(
    guards,
    valid_abi,
    missing_abi,
    malformed_abi,
    inflated_bin,
    real_objdump,
) = sys.argv[1:]
limit = 16 * 1024 * 1024
environment = os.environ.copy()
environment["PATH"] = f"{inflated_bin}:{environment['PATH']}"
environment["REAL_WASM_OBJDUMP"] = real_objdump
# Exercise the bounded source-only decoder under the file-size limit instead
# of letting the installed structural decoder make this fallback test vacuous.
environment["WASM_POSIX_FORK_INSTRUMENT"] = os.path.join(
    os.path.dirname(inflated_bin), "missing-wasm-fork-instrument"
)


def set_file_limit() -> None:
    resource.setrlimit(resource.RLIMIT_FSIZE, (limit, limit))


def extract(path: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            "bash",
            "-c",
            'source "$1"\nshift\nwasm_extract_abi_version "$1"',
            "_",
            guards,
            path,
        ],
        check=False,
        capture_output=True,
        text=True,
        env=environment,
        preexec_fn=set_file_limit,
    )


valid = extract(valid_abi)
if valid.returncode != 0 or valid.stdout.strip() != "18":
    raise SystemExit(
        f"large streamed ABI extraction failed ({valid.returncode}): {valid.stderr}"
    )

missing = extract(missing_abi)
if missing.returncode != 1 or missing.stdout:
    raise SystemExit(
        "large streamed ABI extraction did not report an absent export truthfully: "
        f"status={missing.returncode} stdout={missing.stdout!r} stderr={missing.stderr!r}"
    )

malformed = extract(malformed_abi)
if malformed.returncode <= 1 or malformed.stdout:
    raise SystemExit(
        "large streamed ABI extraction did not classify a malformed export as unsafe: "
        f"status={malformed.returncode} stdout={malformed.stdout!r} "
        f"stderr={malformed.stderr!r}"
    )

PY

# The rules of fork support have their tests in crates/wasm-artifact. Here is
# what the shell functions make of each answer of the real tool. The files are
# the instrumenter's own output, and small broken ones.
instrument() {
    bash "$REPO_ROOT/scripts/run-wasm-fork-instrument.sh" "$@"
}

cat >"$work/fork.wat" <<'WAT'
(module
  (import "kernel" "kernel_fork" (func $kernel_fork (param i32) (result i32)))
  (memory 1)
  (func (export "_start")
    i32.const 0
    call $kernel_fork
    drop))
WAT
cat >"$work/fork-object.wat" <<'WAT'
(module
  (import "kernel" "kernel_fork" (func $kernel_fork (param i32) (result i32)))
  (@custom "linking" "\02"))
WAT
# The names in data are not the thing.
cat >"$work/fork-names.wat" <<'WAT'
(module
  (memory 1)
  (data (i32.const 0) "dylink.0 wpk_fork_unwind_begin wpk_fork_state")
  (func $initialize)
  (start $initialize)
  (func (export "_start")))
WAT
for name in fork fork-object fork-names; do
    wat2wasm --enable-annotations "$work/$name.wat" -o "$work/$name.wasm"
done
sed 's/(memory 1)/(memory i64 1)/' "$work/fork.wat" >"$work/fork64.wat"
wat2wasm --enable-memory64 "$work/fork64.wat" -o "$work/fork64.wasm"
instrument "$work/fork.wasm" -o "$work/complete-fork.wasm"
instrument "$work/fork64.wasm" -o "$work/complete-fork64.wasm"
instrument "$work/structural-side.wasm" -o "$work/complete-side.wasm"
# The same length, so that only the export's name is wrong.
LC_ALL=C sed 's/wpk_fork_state/xpk_fork_state/' "$work/complete-fork.wasm" \
    >"$work/incomplete-fork.wasm"
printf '#!/bin/sh\n' >"$work/script"

# FILE, then whether each function accepts it (0) or not (1): has complete,
# has any, require if needed, require none.
assert_fork_answers() {
    local path="$work/$1" expected="$2" actual="" name status
    for name in wasm_has_complete_fork_instrumentation wasm_has_any_fork_instrumentation \
        wasm_require_fork_instrumentation_if_needed wasm_require_no_fork_instrumentation; do
        status=0
        "$name" "$path" 2>"$work/fork-answer.error" || status=$?
        actual="$actual$status"
    done
    [ "$actual" = "$expected" ] || {
        echo "ERROR: the fork guards answered $actual, not $expected, for $1" >&2
        exit 1
    }
}
assert_fork_answers script 1100
assert_fork_answers fork-names.wasm 1100
assert_fork_answers fork-object.wasm 1100
assert_fork_answers fork.wasm 1110
assert_fork_answers structural-side.wasm 1110
assert_fork_answers complete-fork.wasm 0001
assert_fork_answers complete-fork64.wasm 0001
assert_fork_answers complete-side.wasm 0001
assert_fork_answers incomplete-fork.wasm 1011

wasm_require_fork_instrumentation_if_needed "$work/incomplete-fork.wasm" \
    2>"$work/incomplete-fork.error" || true
grep -Fqx '       incomplete wasm-fork-instrument exports; missing wpk_fork_state' \
    "$work/incomplete-fork.error" || {
    echo "ERROR: the refusal of incomplete fork instrumentation did not name the missing export" >&2
    cat "$work/incomplete-fork.error" >&2
    exit 1
}

# Without an answer each function takes the unsafe side, also for a file that
# would pass, and says why.
WASM_POSIX_FORK_INSTRUMENT="$work/not-installed/wasm-fork-instrument" \
    assert_fork_answers fork-names.wasm 2011
grep -F 'WASM_POSIX_FORK_INSTRUMENT is not executable' "$work/fork-answer.error" >/dev/null || {
    echo "ERROR: a fork guard without its tool did not say what is missing" >&2
    cat "$work/fork-answer.error" >&2
    exit 1
}
head -c 60 "$work/complete-fork.wasm" >"$work/truncated.wasm"
assert_fork_answers truncated.wasm 2011

mkdir "$work/failing-bin"
cat >"$work/failing-bin/wasm-objdump" <<'SH'
#!/usr/bin/env bash
exit 1
SH
chmod +x "$work/failing-bin/wasm-objdump"

decoder_path="$work/failing-bin:$PATH"
if ! WASM_POSIX_FORK_INSTRUMENT="$missing_structural_tool" \
    PATH="$decoder_path" wasm_has_stale_abi "$work/abi.wasm" 18; then
    echo "ERROR: stale-ABI predicate accepted an artifact after decoder failure" >&2
    exit 1
fi
if ! PATH="$decoder_path" wasm_has_missing_exports "$work/abi.wasm" __abi_version; then
    echo "ERROR: missing-export predicate accepted an artifact after decoder failure" >&2
    exit 1
fi
if PATH="$decoder_path" wasm_require_exports "$work/abi.wasm" __abi_version >/dev/null 2>&1; then
    echo "ERROR: required-export guard accepted an artifact after decoder failure" >&2
    exit 1
fi
for version in 1 2 3; do
    cat >"$work/mapper.wat" <<WAT
(module
  (import "kandelo.loader.v$version" "__kandelo_map_module_v$version"
    (func (param i32 i32 i32) (result i32))))
WAT
    wat2wasm "$work/mapper.wat" -o "$work/mapper.wasm"
    if ! wasm_imports_module_mapper "$work/mapper.wasm"; then
        echo "ERROR: loader v$version module mapper import was not detected" >&2
        exit 1
    fi
done
if wasm_imports_module_mapper "$work/abi.wasm"; then
    echo "ERROR: module mapper import was invented" >&2
    exit 1
fi

# A program that uses guest-local continuations is found by its provider's
# link exports, not by mentioning their names.
cat >"$work/continuations.wat" <<'EOF'
(module
  (func (export "__kandelo_local_continuation_dispatch_v2")))
EOF
cat >"$work/names-continuations.wat" <<'EOF'
(module
  (memory 1)
  (data (i32.const 0) "__kandelo_local_continuation_dispatch_v2")
  (func (export "_start")))
EOF
wat2wasm "$work/continuations.wat" -o "$work/continuations.wasm"
wat2wasm "$work/names-continuations.wat" -o "$work/names-continuations.wasm"
if ! wasm_links_local_continuations "$work/continuations.wasm"; then
    echo "ERROR: guest-local continuations were not found" >&2
    exit 1
fi
for other in names-continuations abi; do
    if wasm_links_local_continuations "$work/$other.wasm"; then
        echo "ERROR: $other.wasm was taken for a program with continuations" >&2
        exit 1
    fi
done

cat >"$work/build-only.wat" <<'WAT'
(module
  (memory 1)
  (data (i32.const 0) "SECTION-TEXT .debug_info")
  (func $kept_name (export "_start"))
  (@custom ".debug_info" "DWARF")
  (@custom ".debug_line" "DWARF")
  (@custom "kandelo.calltypes" "FACTS")
  (@custom "kandelo.calltypes.code-sha256" "FACTS")
  (@custom "kandelo.abi.contract" "CONTRACT"))
WAT
wat2wasm --enable-annotations --debug-names "$work/build-only.wat" -o "$work/build-only.wasm"
chmod 0555 "$work/build-only.wasm"
wasm_drop_build_only_sections "$work/build-only.wasm"
sections="$(wasm-objdump -h "$work/build-only.wasm" | sed -n 's/^ *Custom .*"\(.*\)"$/\1/p' | sort | tr '\n' ' ')"
if [ "$sections" != "kandelo.abi.contract name " ]; then
    echo "ERROR: unexpected custom sections after dropping build-only ones: $sections" >&2
    exit 1
fi
if [ ! -x "$work/build-only.wasm" ]; then
    echo "ERROR: dropping build-only sections changed the program's mode" >&2
    exit 1
fi
# The text alone, in a data segment, leaves the program as it is.
cp "$work/build-only.wasm" "$work/build-only-again.wasm"
wasm_drop_build_only_sections "$work/build-only-again.wasm"
cmp "$work/build-only.wasm" "$work/build-only-again.wasm"

echo "test-wasm-artifact-guards.sh: ok"
