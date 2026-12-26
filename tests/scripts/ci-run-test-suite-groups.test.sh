#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
TMP_DIR="$(mktemp -d)"
# Vitest reports physical paths; macOS resolves /tmp through /private/tmp.
TMP_DIR="$(cd "$TMP_DIR" && pwd -P)"
trap 'rm -rf "$TMP_DIR"' EXIT

# WHY: ordinary files stay in Vitest's deterministic two-way partition while
# declared heavyweight cases run separately. Exercise the real CLI so an
# upgrade cannot make the shards overlap, omit the isolated file, or execute
# more than the one selected case in each fresh process.
vitest_fixture="$TMP_DIR/vitest-shard-fixture"
vitest_expected="$TMP_DIR/vitest-regular-expected"
vitest_all_expected="$TMP_DIR/vitest-all-expected"
vitest_seen="$TMP_DIR/vitest-seen"
mkdir -p "$vitest_fixture"
for number in 1 2 3 4 5 6 7; do
    printf 'test("case %s", () => {});\n' "$number" \
        > "$vitest_fixture/case-$number.test.js"
done
resource_fixture="$vitest_fixture/resource-isolated.test.js"
resource_names=(
    "RESOURCE_CASE_ALPHA"
    "RESOURCE_CASE_BRAVO"
    "RESOURCE_CASE_CHARLIE"
    "RESOURCE_CASE_DELTA"
    "RESOURCE_CASE_ECHO"
)
printf 'describe("nested resource suite", () => {\n' > "$resource_fixture"
for resource_name in "${resource_names[@]}"; do
    printf '  test("%s", () => {});\n' "$resource_name" \
        >> "$resource_fixture"
done
printf '});\n' >> "$resource_fixture"
find "$vitest_fixture" -name 'case-*.test.js' -print | LC_ALL=C sort \
    > "$vitest_expected"
find "$vitest_fixture" -name '*.test.js' -print | LC_ALL=C sort \
    > "$vitest_all_expected"
: > "$vitest_seen"
for shard in 1 2; do
    report="$TMP_DIR/vitest-$shard-of-2.json"
    paths="$TMP_DIR/vitest-$shard-of-2"
    "$REPO_ROOT/host/node_modules/.bin/vitest" run \
        --root "$vitest_fixture" \
        --globals \
        --shard="$shard/2" \
        --exclude="$resource_fixture" \
        --reporter=json \
        --outputFile="$report" \
        > "$TMP_DIR/vitest-$shard-of-2.out"
    jq -r '.testResults[].name' "$report" | LC_ALL=C sort > "$paths"
    if comm -12 "$vitest_seen" "$paths" | grep -q .; then
        echo "Vitest shard $shard/2 overlaps an earlier shard" >&2
        exit 1
    fi
    LC_ALL=C sort -m "$vitest_seen" "$paths" \
        > "$TMP_DIR/vitest-union"
    mv "$TMP_DIR/vitest-union" "$vitest_seen"
done
cmp "$vitest_expected" "$vitest_seen"
if grep -Fxq "$resource_fixture" "$vitest_seen"; then
    echo "ordinary Vitest shards included the resource-isolated file" >&2
    exit 1
fi
printf '%s\n' "$resource_fixture" >> "$vitest_seen"
LC_ALL=C sort -o "$vitest_seen" "$vitest_seen"
cmp "$vitest_all_expected" "$vitest_seen"

resource_expected="$TMP_DIR/vitest-resource-expected"
resource_seen="$TMP_DIR/vitest-resource-seen"
resource_list_json="$TMP_DIR/vitest-resource-list.json"
: > "$resource_expected"
: > "$resource_seen"
"$REPO_ROOT/host/node_modules/.bin/vitest" list \
    --root "$vitest_fixture" \
    --globals \
    "$resource_fixture" \
    --json="$resource_list_json" \
    > "$TMP_DIR/vitest-resource-list.out"
[ "$(jq 'length' "$resource_list_json")" -eq "${#resource_names[@]}" ]
resource_number=0
for marker in "${resource_names[@]}"; do
    resource_number=$((resource_number + 1))
    test_pattern="(^|[^A-Z0-9_])${marker}([^A-Z0-9_]|$)"
    [ "$(jq --arg pattern "$test_pattern" \
        '[.[] | select(.name | test($pattern))] | length' \
        "$resource_list_json")" -eq 1 ] || {
        echo "fixture marker does not identify exactly one nested test: $marker" >&2
        exit 1
    }
    printf 'nested resource suite %s\n' "$marker" \
        >> "$resource_expected"
    report="$TMP_DIR/vitest-resource-$resource_number.json"
    "$REPO_ROOT/host/node_modules/.bin/vitest" run \
        --root "$vitest_fixture" \
        --globals \
        "$resource_fixture" \
        --testNamePattern="$test_pattern" \
        --reporter=json \
        --outputFile="$report" \
        > "$TMP_DIR/vitest-resource-$resource_number.out"
    jq -r '
      .testResults[].assertionResults[]
      | select(.status == "passed")
      | .fullName
    ' "$report" >> "$resource_seen"
done
LC_ALL=C sort -o "$resource_expected" "$resource_expected"
LC_ALL=C sort -o "$resource_seen" "$resource_seen"
cmp "$resource_expected" "$resource_seen" || {
    echo "resource-isolated selectors did not cover the fixture exactly once" >&2
    diff -u "$resource_expected" "$resource_seen" >&2 || true
    exit 1
}
(
    cd "$REPO_ROOT/host"
    npx vitest list --filesOnly
) > "$TMP_DIR/vitest-repository-inventory"
[ -s "$TMP_DIR/vitest-repository-inventory" ]

FIXTURE="$TMP_DIR/repo"
mkdir -p \
    "$FIXTURE/scripts" \
    "$FIXTURE/host" \
    "$FIXTURE/host/src" \
    "$FIXTURE/host/test" \
    "$FIXTURE/host/wasm" \
    "$FIXTURE/local-binaries" \
    "$FIXTURE/apps/browser-demos" \
    "$FIXTURE/apps/browser-demos/public" \
    "$FIXTURE/crates/program-policy" \
    "$FIXTURE/crates/shared/src" \
    "$FIXTURE/packages/registry/zip/test" \
    "$FIXTURE/bin"
cp \
    "$REPO_ROOT/scripts/check-vitest-evidence-classes.sh" \
    "$REPO_ROOT/scripts/ci-run-test-suite.sh" \
    "$REPO_ROOT/scripts/ci-vitest-resource-isolated-cases.tsv" \
    "$REPO_ROOT/scripts/conformance-prerequisites.sh" \
    "$REPO_ROOT/scripts/record-test-report.sh" \
    "$FIXTURE/scripts/"
printf 'export const safeFixture = true;\n' \
    > "$FIXTURE/host/src/safe-fixture.ts"
printf 'import { safeFixture } from "../src/safe-fixture";\ntest("source", () => safeFixture);\n' \
    > "$FIXTURE/host/test/source-only.test.ts"
printf 'export const resolveBinary = () => "prepared";\n' \
    > "$FIXTURE/host/src/binary-resolver.ts"
printf 'import { resolveBinary } from "../src/binary-resolver";\ntest("prepared", () => resolveBinary());\n' \
    > "$FIXTURE/host/test/prepared-product.test.ts"
printf 'test("host zip", () => {});\n' \
    > "$FIXTURE/host/test/zip.test.ts"
printf 'import { resolveBinary } from "../../../../host/src/binary-resolver";\ntest("prepared zip", () => resolveBinary());\n' \
    > "$FIXTURE/packages/registry/zip/test/zip.test.ts"
printf '%s\t%s\n' \
    'host/test/prepared-product.test.ts' prepared-product \
    'host/test/source-only.test.ts' source-only \
    'host/test/zip.test.ts' source-only \
    'packages/registry/ruby/test/posix-spawn.test.ts' source-only \
    'packages/registry/zip/test/zip.test.ts' prepared-product \
    > "$FIXTURE/scripts/ci-vitest-evidence-classes.tsv"
printf '%s\n' 'pub const ABI_VERSION: u32 = 42;' \
    > "$FIXTURE/crates/shared/src/lib.rs"
printf '%s\n' '#!/bin/bash' '[ "${1:-}" = --verify-fresh ]' \
    > "$FIXTURE/crates/program-policy/build-wasm.sh"
mkdir -p "$FIXTURE/crates/kandelo-image-module"
printf '%s\n' '#!/bin/bash' '[ "${1:-}" = --verify-fresh ] && [ -f local-binaries/kandelo_image_module32.wasm ]' \
    > "$FIXTURE/crates/kandelo-image-module/build-wasm.sh"
mkdir -p "$FIXTURE/packages/registry/ruby/test"
: > "$FIXTURE/packages/registry/ruby/test/posix-spawn.test.ts"

printf '#!/usr/bin/env bash\nexit 0\n' > "$FIXTURE/bin/npm"

cat > "$FIXTURE/bin/npx" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = playwright ]; then
    [ -z "${WASM_POSIX_RESOLUTION_POLICY+x}" ] &&
        [ -z "${WASM_POSIX_SOURCE_ONLY_BINARY_ROOT+x}" ]
    exit $?
fi
select_vitest_files() {
    local -a filters=()
    local -a excludes=()
    local arg file filter excluded
    for arg in "$@"; do
        case "$arg" in
            vitest|list|run|--filesOnly) ;;
            --exclude=*) excludes+=("${arg#--exclude=}") ;;
            --*) ;;
            *) filters+=("$arg") ;;
        esac
    done
    while IFS= read -r file || [ -n "$file" ]; do
        [ -n "$file" ] || continue
        if [ "${#filters[@]}" -gt 0 ]; then
            selected=false
            for filter in "${filters[@]}"; do
                if [[ "$file" == *"$filter"* ]]; then
                    selected=true
                    break
                fi
            done
            [ "$selected" = true ] || continue
        fi
        excluded=false
        for filter in "${excludes[@]}"; do
            if [ "$file" = "$filter" ]; then
                excluded=true
                break
            fi
        done
        [ "$excluded" = false ] && printf '%s\n' "$file"
    done <<< "${VITEST_FILES_ONLY_INVENTORY:-}"
}

if [ "${1:-}" = "vitest" ] && [ "${2:-}" = "list" ] &&
   printf '%s\n' "$@" | grep -Fxq -- --filesOnly; then
    [ -n "${VITEST_FILES_ONLY_INVENTORY:-}" ] || exit 2
    select_vitest_files "$@"
    exit 0
fi
if [ "${1:-}" = "vitest" ] && [ "${2:-}" = "list" ]; then
    [ -n "${VITEST_LIST_INVENTORY:-}" ] || exit 2
    output=""
    for arg in "$@"; do
        case "$arg" in
            --json=*) output="${arg#--json=}" ;;
        esac
    done
    [ -n "$output" ] || exit 2
    cp "$VITEST_LIST_INVENTORY" "$output"
    exit 0
fi
if [ "${1:-}" = "vitest" ] && [ -n "${VITEST_CAPTURE:-}" ]; then
    printf '%s\n' "$*" >> "$VITEST_CAPTURE"
    if [ -n "${VITEST_SELECTED_CAPTURE:-}" ] &&
       ! printf '%s\n' "$@" | grep -q '^--testNamePattern='; then
        select_vitest_files "$@" > "$VITEST_SELECTED_CAPTURE"
    fi
    exit 0
fi
exit 0
EOF

cat > "$FIXTURE/bin/bun" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = "x" ] && [ "${2:-}" = "--bun" ] &&
    [ "${3:-}" = "vitest" ] && [ "${KANDELO_VITEST_RUNTIME:-}" = "bun" ] &&
    [ -n "${BUN_CAPTURE:-}" ]; then
    printf '%s\n' "$*" >> "$BUN_CAPTURE"
    exit 0
fi
exit 2
EOF

cat > "$FIXTURE/bin/uname" <<'EOF'
#!/usr/bin/env bash
echo Darwin
EOF

cat > "$FIXTURE/bin/rustc" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = "-vV" ]; then
    echo "host: fixture-host"
    exit 0
fi
exit 2
EOF

cat > "$FIXTURE/bin/cargo" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$CARGO_CAPTURE"
exit 0
EOF

# The cargo-workspace suite checks each direct-entry kernel's lock with this
# script; record which kernel it was given.
mkdir -p "$FIXTURE/tests/kernel-sync"
cat > "$FIXTURE/tests/kernel-sync/direct-kernel-check.mjs" <<'EOF'
import { appendFileSync } from "node:fs";
appendFileSync(process.env.CARGO_CAPTURE, `direct-kernel-check ${process.argv.slice(2).join(" ")}\n`);
EOF

cat > "$FIXTURE/scripts/ci-check-browser-assets.sh" <<'EOF'
#!/usr/bin/env bash
[ "${WASM_POSIX_RESOLUTION_POLICY:-}" = source-only-v1 ] &&
    [ "${WASM_POSIX_SOURCE_ONLY_BINARY_ROOT:-}" = "$PWD/local-binaries/source-only-v1" ]
EOF

cat > "$FIXTURE/scripts/resolve-binary.sh" <<'EOF'
#!/usr/bin/env bash
case "$1" in
    --check-candidates|--browser-rootfs) exit 0 ;;
    kernel.wasm|programs/ruby/ruby.wasm|programs/exec-child.wasm)
        printf '%s\n' "$PWD/host/wasm/$1"
        ;;
    *) exit 2 ;;
esac
EOF

for runner in run-libc-tests.sh run-sortix-tests.sh; do
    cat > "$FIXTURE/scripts/$runner" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" > "$TEST_CAPTURE"
if [ -n "${XTASK_CAPTURE:-}" ]; then
    printf '%s\n' "${WASM_POSIX_XTASK_BIN:-}" > "$XTASK_CAPTURE"
fi
EOF
    chmod +x "$FIXTURE/scripts/$runner"
done

prepared_xtask="$FIXTURE/target/fixture-host/release/xtask"
mkdir -p "$(dirname "$prepared_xtask")"
printf '#!/usr/bin/env bash\nexit 2\n' > "$prepared_xtask"

chmod +x \
    "$FIXTURE/bin/bun" \
    "$FIXTURE/bin/cargo" \
    "$FIXTURE/bin/npm" \
    "$FIXTURE/bin/npx" \
    "$FIXTURE/bin/rustc" \
    "$FIXTURE/bin/uname" \
    "$FIXTURE/scripts/ci-check-browser-assets.sh" \
    "$FIXTURE/scripts/resolve-binary.sh" \
    "$prepared_xtask"

# Cargo dispatch prepares these inputs itself. Keep those calls inside the
# disposable fixture as well, since this test observes only the dispatch.
printf '#!/bin/sh\nexit 0\n' > "$FIXTURE/scripts/build-musl.sh"
printf '# Stubbed native baseline preparation.\n' > "$FIXTURE/scripts/build-program-baseline.py"

# Required setup inputs for the CI dispatch fixture. These files are never
# read by the stubbed conformance runners or Vitest CLI.
mkdir -p "$FIXTURE"/{sysroot/lib,sysroot64/lib,tests/libc/libc-test/src/common,tests/sortix/os-test,host/wasm/programs/ruby}
touch "$FIXTURE"/{sysroot/lib/libc.a,sysroot64/lib/libc.a,tests/libc/libc-test/src/common/test.h,tests/sortix/os-test/Makefile}
touch "$FIXTURE"/host/wasm/{kernel.wasm,programs/ruby/ruby.wasm,programs/exec-child.wasm}
touch "$FIXTURE/local-binaries/kandelo_image_module32.wasm"



git -C "$FIXTURE" init -q
git -C "$FIXTURE" config user.name "Kandelo CI fixture"
git -C "$FIXTURE" config user.email "ci-fixture@invalid.example"
git -C "$FIXTURE" add .
git -C "$FIXTURE" commit -qm "fixture source identity"
CARGO_CAPTURE="$TMP_DIR/cargo-build.args"
export CARGO_CAPTURE

run_group() {
    local suite="$1"
    local group="$2"
    local expected="$3"
    local capture="$TMP_DIR/${suite}-${group}.args"
    PATH="$FIXTURE/bin:$PATH" TEST_CAPTURE="$capture" \
        bash "$FIXTURE/scripts/ci-run-test-suite.sh" "$suite" "$group"
    grep -Fxq -- "$expected" "$capture" || {
        echo "$suite/$group mapped to '$(cat "$capture")', expected '$expected'" >&2
        exit 1
    }
}

run_group libc functional-regression "functional regression"
run_group libc math "math"
run_group libc all ""
run_group sortix include "include"
run_group sortix basic "basic"
run_group sortix runtime "limits malloc stdio io signal process paths udp"
run_group sortix all "--all"

# Every Vitest group lists the live file inventory to prove the evidence-class
# registry covers it exactly; the stub npx answers with this fixture inventory.
exact_vitest_inventory=$'../packages/registry/ruby/test/posix-spawn.test.ts\n../packages/registry/zip/test/zip.test.ts\ntest/prepared-product.test.ts\ntest/source-only.test.ts\ntest/zip.test.ts'

run_vitest_group() {
    local group="$1"
    local expected_vitest="$2"
    local expected_bun_count="$3"
    local safe_group="${group//\//-}"
    local vitest_capture="$TMP_DIR/vitest-$safe_group.args"
    local bun_capture="$TMP_DIR/bun-$safe_group.args"
    : > "$vitest_capture"
    : > "$bun_capture"
    PATH="$FIXTURE/bin:$PATH" \
        VITEST_CAPTURE="$vitest_capture" \
        VITEST_FILES_ONLY_INVENTORY="$exact_vitest_inventory" \
        VITEST_LIST_INVENTORY="$resource_inventory" \
        BUN_CAPTURE="$bun_capture" \
        bash "$FIXTURE/scripts/ci-run-test-suite.sh" vitest "$group"
    [ "$(cat "$vitest_capture")" = "$expected_vitest" ] || {
        echo "vitest/$group did not select its expected file shard" >&2
        printf 'actual:\n%s\nexpected:\n%s\n' \
            "$(cat "$vitest_capture")" "$expected_vitest" >&2
        exit 1
    }
    [ "$(wc -l < "$bun_capture" | tr -d '[:space:]')" \
        -eq "$expected_bun_count" ] || {
        echo "vitest/$group ran the Bun teardown check unexpectedly" >&2
        exit 1
    }
}

resource_path=../packages/registry/ruby/test/posix-spawn.test.ts
resource_exclude="--exclude=$resource_path"
# The runner appends the disabled-software exclusions to every ordinary and
# exact Vitest run. Mirror that exact suffix so the captured command lines match.
disabled_software_excludes="--exclude=**/*brew* --exclude=../**/*brew* --exclude=**/*bottle* --exclude=../**/*bottle* --exclude=**/*formula* --exclude=../**/*formula* --exclude=**/*tap* --exclude=../**/*tap* --exclude=../packages/registry/erlang/test/** --exclude=test/abi-staging-mini-vfs.test.ts --exclude=test/abi-staging-product-builders.test.ts"
resource_manifest="$FIXTURE/scripts/ci-vitest-resource-isolated-cases.tsv"
resource_manifest_valid="$TMP_DIR/vitest-resource-manifest-valid.tsv"
resource_inventory="$TMP_DIR/vitest-resource-inventory"
cp "$resource_manifest" "$resource_manifest_valid"
jq -Rn \
    --arg file "$FIXTURE/packages/registry/ruby/test/posix-spawn.test.ts" '
      [
        inputs
        | select(length > 0 and (startswith("#") | not))
        | split("\t")
        | {
            name: (
              "Ruby Process.spawn on Kandelo > " +
              .[1] +
              " preserves process semantics"
            ),
            file: $file
          }
      ]
    ' < "$resource_manifest" > "$resource_inventory"
resource_invocations=""
while IFS=$'\t' read -r test_file test_marker; do
    case "$test_file" in ""|\#*) continue ;; esac
    test_pattern="(^|[^A-Z0-9_])${test_marker}([^A-Z0-9_]|$)"
    invocation="vitest run ../$test_file --testNamePattern=$test_pattern"
    if [ -n "$resource_invocations" ]; then
        resource_invocations="$resource_invocations"$'\n'
    fi
    resource_invocations="$resource_invocations$invocation"
done < "$REPO_ROOT/scripts/ci-vitest-resource-isolated-cases.tsv"

run_vitest_group all \
    "vitest run $resource_exclude $disabled_software_excludes"$'\n'"$resource_invocations" 1
run_vitest_group 1/2 \
    "vitest run --shard=1/2 $resource_exclude $disabled_software_excludes" 1
run_vitest_group 2/2 \
    "vitest run --shard=2/2 $resource_exclude $disabled_software_excludes" 0
run_vitest_group resource-isolated "$resource_invocations" 0

mkdir -p "$FIXTURE/host/node_modules"
ln -s "$REPO_ROOT/host/node_modules/typescript" "$FIXTURE/host/node_modules/typescript"
# Test data that contains import syntax must remain data to the closure check.
printf '%s\n' "const example = 'import \"./missing-example\";';" \
    >> "$FIXTURE/host/test/source-only.test.ts"

exact_vitest_capture="$TMP_DIR/vitest-exact-abi-source.args"
exact_vitest_selected="$TMP_DIR/vitest-exact-abi-source.selected"
: > "$exact_vitest_capture"
PATH="$FIXTURE/bin:$PATH" \
    VITEST_CAPTURE="$exact_vitest_capture" \
    VITEST_SELECTED_CAPTURE="$exact_vitest_selected" \
    VITEST_FILES_ONLY_INVENTORY="$exact_vitest_inventory" \
    VITEST_LIST_INVENTORY="$resource_inventory" \
    bash "$FIXTURE/scripts/ci-run-test-suite.sh" \
        vitest exact-abi-source
[ "$(cat "$exact_vitest_selected")" = \
    $'test/source-only.test.ts\ntest/zip.test.ts' ] || {
    echo "vitest/exact-abi-source expanded into prepared-product evidence" >&2
    cat "$exact_vitest_selected" >&2
    exit 1
}
[ "$(cat "$exact_vitest_capture")" = \
    "vitest run --exclude=test/prepared-product.test.ts --exclude=../packages/registry/zip/test/zip.test.ts --exclude=../packages/registry/ruby/test/posix-spawn.test.ts $disabled_software_excludes"$'\n'"$resource_invocations" ] || {
    echo "vitest/exact-abi-source did not select only source evidence" >&2
    cat "$exact_vitest_capture" >&2
    exit 1
}
if grep -Fq prepared-product "$exact_vitest_selected"; then
    echo "vitest/exact-abi-source selected prepared-product evidence" >&2
    exit 1
fi

exact_manifest="$FIXTURE/scripts/ci-vitest-evidence-classes.tsv"
exact_manifest_valid="$TMP_DIR/vitest-exact-manifest-valid.tsv"
source_only_valid="$TMP_DIR/vitest-exact-source-only-valid.ts"
cp "$exact_manifest" "$exact_manifest_valid"
cp "$FIXTURE/host/test/source-only.test.ts" "$source_only_valid"

run_invalid_exact_manifest() {
    local label="$1"
    local expected="$2"
    local inventory="${3:-$exact_vitest_inventory}"
    local output="$TMP_DIR/vitest-exact-invalid-$label.out"
    if PATH="$FIXTURE/bin:$PATH" \
        VITEST_CAPTURE="$TMP_DIR/vitest-exact-invalid-$label.args" \
        VITEST_FILES_ONLY_INVENTORY="$inventory" \
        VITEST_LIST_INVENTORY="$resource_inventory" \
        bash "$FIXTURE/scripts/ci-run-test-suite.sh" \
            vitest exact-abi-source > "$output" 2>&1; then
        echo "exact-abi-source manifest accepted $label" >&2
        exit 1
    fi
    grep -Fq "$expected" "$output" || {
        echo "exact-abi-source manifest reported the wrong $label error" >&2
        cat "$output" >&2
        exit 1
    }
}

# The exact route may run only an exhaustive, immutable two-class inventory.
# Mutation coverage keeps new files, duplicate rows, class typos, and resolver
# dependencies from silently entering the source-only evidence lane.
printf '%s\t%s\n' \
    'host/test/source-only.test.ts' source-only \
    >> "$exact_manifest"
run_invalid_exact_manifest duplicate \
    "Vitest evidence classes must be sorted and duplicate-free"

cp "$exact_manifest_valid" "$exact_manifest"
sed 's/source-only$/unknown/' "$exact_manifest_valid" > "$exact_manifest"
run_invalid_exact_manifest unknown-class \
    "unknown Vitest evidence class"

cp "$exact_manifest_valid" "$exact_manifest"
run_invalid_exact_manifest missing-file \
    "do not exactly cover the live file inventory" \
    $'test/prepared-product.test.ts\ntest/source-only.test.ts\ntest/unclassified.test.ts'

cp "$exact_manifest_valid" "$exact_manifest"
printf '%s\n' \
    'import { resolveBinary } from "../src/binary-resolver";' \
    'test("source", () => resolveBinary());' \
    > "$FIXTURE/host/test/source-only.test.ts"
run_invalid_exact_manifest binary-resolver \
    "source-only import closure reaches binary-resolver"

cp "$source_only_valid" "$FIXTURE/host/test/source-only.test.ts"
printf '%s\n' \
    'import "./prepared-product.test";' \
    >> "$FIXTURE/host/test/source-only.test.ts"
run_invalid_exact_manifest prepared-test \
    "source-only import closure reaches prepared-product test"

cp "$exact_manifest_valid" "$exact_manifest"
cp "$source_only_valid" "$FIXTURE/host/test/source-only.test.ts"

run_invalid_vitest_registry() {
    local group="$1"
    local label="$2"
    local expected="$3"
    local inventory="${4:-$exact_vitest_inventory}"
    local safe_group="${group//\//-}"
    local output="$TMP_DIR/vitest-registry-$safe_group-$label.out"
    local capture="$TMP_DIR/vitest-registry-$safe_group-$label.args"
    : > "$capture"
    if PATH="$FIXTURE/bin:$PATH" \
        VITEST_CAPTURE="$capture" \
        VITEST_FILES_ONLY_INVENTORY="$inventory" \
        VITEST_LIST_INVENTORY="$resource_inventory" \
        BUN_CAPTURE="$TMP_DIR/vitest-registry-$safe_group-$label.bun" \
        bash "$FIXTURE/scripts/ci-run-test-suite.sh" vitest "$group" \
            > "$output" 2>&1; then
        echo "vitest/$group accepted a registry with $label" >&2
        exit 1
    fi
    grep -Fq -- "$expected" "$output" || {
        echo "vitest/$group reported the wrong $label error" >&2
        cat "$output" >&2
        exit 1
    }
    if grep -q '^vitest run' "$capture"; then
        echo "vitest/$group ran tests despite a registry with $label" >&2
        exit 1
    fi
}

# Every Vitest group, not only exact-abi-source, rejects registry drift in
# both directions before any test runs: a row whose file is gone, a collected
# file without a row, and a row for a file Vitest does not collect.
for vitest_group in all 1/2 2/2 resource-isolated exact-abi-source; do
    {
        cat "$exact_manifest_valid"
        printf '%s\t%s\n' 'host/test/deleted.test.ts' prepared-product
    } | LC_ALL=C sort > "$exact_manifest"
    run_invalid_vitest_registry "$vitest_group" stale-row \
        "stale row at scripts/ci-vitest-evidence-classes.tsv:1: host/test/deleted.test.ts is not a regular file"
    cp "$exact_manifest_valid" "$exact_manifest"

    : > "$FIXTURE/host/test/unclassified.test.ts"
    run_invalid_vitest_registry "$vitest_group" unclassified \
        "unclassified test: Vitest collects host/test/unclassified.test.ts" \
        "$exact_vitest_inventory"$'\ntest/unclassified.test.ts'
    rm "$FIXTURE/host/test/unclassified.test.ts"

    run_invalid_vitest_registry "$vitest_group" uncollected \
        "uncollected row: scripts/ci-vitest-evidence-classes.tsv classifies host/test/zip.test.ts" \
        "${exact_vitest_inventory%$'\n'test/zip.test.ts}"
done
cp "$exact_manifest_valid" "$exact_manifest"

run_invalid_resource_manifest() {
    local label="$1"
    local expected="$2"
    local output="$TMP_DIR/vitest-resource-invalid-$label.out"
    if PATH="$FIXTURE/bin:$PATH" \
        VITEST_CAPTURE="$TMP_DIR/vitest-resource-invalid-$label.args" \
        VITEST_FILES_ONLY_INVENTORY="$exact_vitest_inventory" \
        VITEST_LIST_INVENTORY="$resource_inventory" \
        BUN_CAPTURE="$TMP_DIR/vitest-resource-invalid-$label.bun" \
        bash "$FIXTURE/scripts/ci-run-test-suite.sh" \
            vitest resource-isolated > "$output" 2>&1; then
        echo "resource-isolated manifest accepted $label" >&2
        exit 1
    fi
    grep -Fq "$expected" "$output" || {
        echo "resource-isolated manifest reported the wrong $label error" >&2
        cat "$output" >&2
        exit 1
    }
}

# Every excluded file must be represented by an exact one-to-one case list.
# Exercise each drift mode so future runner changes cannot silently skip or
# multiply tests while retaining a superficially green isolated job.
cp "$resource_manifest_valid" "$resource_manifest"
printf 'malformed-row-without-a-tab\n' >> "$resource_manifest"
run_invalid_resource_manifest malformed \
    "invalid resource-isolated case"

cp "$resource_manifest_valid" "$resource_manifest"
printf '%s\t\t%s\n' \
    "packages/registry/ruby/test/posix-spawn.test.ts" \
    "RUBY_POSIX_SPAWN_DOUBLE_TAB" \
    >> "$resource_manifest"
run_invalid_resource_manifest double-tab \
    "invalid resource-isolated case"

awk -F '\t' 'BEGIN { OFS = "\t" }
    !changed && !/^#/ && NF {
        $2 = "UNSAFE.*MARKER"
        changed = 1
    }
    { print }
' "$resource_manifest_valid" > "$resource_manifest"
run_invalid_resource_manifest unsafe-marker \
    "invalid resource-isolated marker"

cp "$resource_manifest_valid" "$resource_manifest"
awk -F '\t' '!/^#/ && NF { print; exit }' "$resource_manifest_valid" \
    >> "$resource_manifest"
run_invalid_resource_manifest duplicate \
    "duplicate resource-isolated case"

awk -F '\t' 'BEGIN { OFS = "\t" }
    !changed && !/^#/ && NF {
        $2 = $2 "_TYPO"
        changed = 1
    }
    { print }
' "$resource_manifest_valid" > "$resource_manifest"
run_invalid_resource_manifest typo \
    "marker must select exactly one test"

awk 'BEGIN { omitted = 0 }
    !omitted && !/^#/ && NF {
        omitted = 1
        next
    }
    { print }
' "$resource_manifest_valid" > "$resource_manifest"
run_invalid_resource_manifest omission \
    "manifest does not exactly cover"

cp "$resource_manifest_valid" "$resource_manifest"
cp "$resource_inventory" "$TMP_DIR/vitest-resource-inventory-valid"
jq \
    --arg file "$FIXTURE/packages/registry/ruby/test/posix-spawn.test.ts" '
      . + [{
        name: "Ruby Process.spawn on Kandelo > EXTRA_CASE preserves process semantics",
        file: $file
      }]
    ' "$TMP_DIR/vitest-resource-inventory-valid" \
    > "$resource_inventory"
run_invalid_resource_manifest extra-case \
    "manifest does not exactly cover"
cp "$TMP_DIR/vitest-resource-inventory-valid" "$resource_inventory"
cp "$resource_manifest_valid" "$resource_manifest"

if PATH="$FIXTURE/bin:$PATH" \
    VITEST_CAPTURE="$TMP_DIR/vitest-invalid.args" \
    BUN_CAPTURE="$TMP_DIR/bun-invalid.args" \
    bash "$FIXTURE/scripts/ci-run-test-suite.sh" vitest 3/2 \
        > "$TMP_DIR/vitest-invalid.out" 2>&1; then
    echo "invalid Vitest shard unexpectedly succeeded" >&2
    exit 1
fi
grep -Fq "unknown vitest test group: 3/2" \
    "$TMP_DIR/vitest-invalid.out"

capture="$TMP_DIR/env-group.args"
PATH="$FIXTURE/bin:$PATH" TEST_CAPTURE="$capture" TEST_GROUP=math \
    bash "$FIXTURE/scripts/ci-run-test-suite.sh" libc
grep -Fxq math "$capture"

if PATH="$FIXTURE/bin:$PATH" TEST_CAPTURE="$TMP_DIR/invalid.args" \
    bash "$FIXTURE/scripts/ci-run-test-suite.sh" libc invalid \
    > "$TMP_DIR/invalid.out" 2>&1; then
    echo "invalid libc group unexpectedly succeeded" >&2
    exit 1
fi
grep -Fq "unknown libc test group: invalid" "$TMP_DIR/invalid.out"

runner_temp="$TMP_DIR/runner"
mkdir "$runner_temp"
PATH="$FIXTURE/bin:$PATH" \
    RUNNER_TEMP="$runner_temp" \
    WASM_POSIX_RESOLUTION_POLICY=source-only-v1 \
    WASM_POSIX_SOURCE_ONLY_BINARY_ROOT="$TMP_DIR/inherited-source-only" \
    bash "$FIXTURE/scripts/ci-run-test-suite.sh" browser

if ! awk '
    $0 != "build --release -p xtask --target fixture-host --quiet" {
        exit 1
    }
' "$CARGO_CAPTURE"; then
    echo "ci-run-test-suite.sh used an unexpected package-checker build command:" >&2
    cat "$CARGO_CAPTURE" >&2
    exit 1
fi
[ -s "$CARGO_CAPTURE" ] || {
    echo "ci-run-test-suite.sh did not prepare the source-workspace package checker" >&2
    exit 1
}

: > "$CARGO_CAPTURE"
PATH="$FIXTURE/bin:$PATH" \
    bash "$FIXTURE/scripts/ci-run-test-suite.sh" cargo-xtask all
grep -Fxq \
    "test -p xtask --target fixture-host -- --skip formula --skip bottle --skip tap" \
    "$CARGO_CAPTURE" || {
    echo "ci-run-test-suite.sh did not dispatch the cargo-xtask suite" >&2
    cat "$CARGO_CAPTURE" >&2
    exit 1
}
: > "$CARGO_CAPTURE"
PATH="$FIXTURE/bin:$PATH" \
    bash "$FIXTURE/scripts/ci-run-test-suite.sh" cargo-workspace all
grep -Fxq \
    "test --workspace --exclude xtask --target fixture-host" \
    "$CARGO_CAPTURE" || {
    echo "ci-run-test-suite.sh did not dispatch cargo-workspace" >&2
    cat "$CARGO_CAPTURE" >&2
    exit 1
}
direct_entry_kernel="$FIXTURE/target/direct-entry/wasm32-unknown-unknown/release/kandelo_kernel.wasm"
[ "$(grep -Fxc "direct-kernel-check $direct_entry_kernel" "$CARGO_CAPTURE")" -eq 2 ] || {
    echo "ci-run-test-suite.sh did not check both direct-entry kernels" >&2
    cat "$CARGO_CAPTURE" >&2
    exit 1
}

# A local qualification may already have an exact tool outside Cargo's
# target directory. Keep it selected throughout the suite.
caller_xtask="$TMP_DIR/verified-local-xtask"
cp "$prepared_xtask" "$caller_xtask"
: > "$CARGO_CAPTURE"
PATH="$FIXTURE/bin:$PATH" \
    TEST_CAPTURE="$TMP_DIR/local-prepared-tool.args" \
    XTASK_CAPTURE="$TMP_DIR/local-prepared-tool.xtask" \
    WASM_POSIX_XTASK_BIN="$caller_xtask" \
    bash "$FIXTURE/scripts/ci-run-test-suite.sh" libc all
grep -Fxq "$caller_xtask" "$TMP_DIR/local-prepared-tool.xtask"
[ ! -s "$CARGO_CAPTURE" ]

echo "ci-run-test-suite: conformance group mappings passed"
