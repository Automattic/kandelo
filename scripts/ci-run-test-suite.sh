#!/usr/bin/env bash
set -euo pipefail

# CI-shaped suite runner. The optional group selects deterministic shards:
#   vitest: 1/2 | 2/2 | resource-isolated | exact-abi-source
#   libc:   functional-regression | math
#   sortix: include | basic | runtime
# Omitting the group preserves the complete local suite behavior.
# Set PREPARE_BROWSER_ASSETS=1 when the caller deferred browser asset
# generation: the browser suite then runs `./run.sh prepare-browser`, the
# supported local SourceOnly build of what the browser app demands.
# Prepare-merge also sets VERIFY_BROWSER_PRODUCTION_BUILD=1 to compile the
# ordinary Pages-shaped product before closed test transport is exposed.

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

host_target() {
    rustc -vV | awk '/^host/ {print $2}'
}

# Prepared CI workspaces transport fetched programs as relative links into a
# repo-local copy of the exact content-addressed cache generations. Activate
# their shared cache/checker identity before any suite can read `binaries/`.
# Direct post-suite consumers use the same helper so the binding cannot be
# lost merely because GitHub starts a new workflow step.
source "$REPO_ROOT/scripts/activate-ci-test-workspace.sh"

suite="${1:-}"
if [ -z "$suite" ]; then
    echo "usage: $0 <cargo-workspace|cargo-xtask|runtime-workarounds|vitest|browser|libc|posix|sortix> [group]" >&2
    exit 2
fi
group="${2:-${TEST_GROUP:-all}}"
# Defines disabled_software_vitest_excludes and the evidence-class registry
# reader and coverage check used by every Vitest group.
source "$REPO_ROOT/scripts/check-vitest-evidence-classes.sh"
# shellcheck source=scripts/conformance-prerequisites.sh
source "$REPO_ROOT/scripts/conformance-prerequisites.sh"
activate_ci_test_workspace ||
    conformance_setup_error 'cannot activate the prepared CI test workspace. Run ./run.sh setup or restore the complete CI test workspace archive.'
disabled_software_cargo_test_args=(
    "--skip" "formula"
    "--skip" "bottle"
    "--skip" "tap"
)

invalid_group() {
    echo "unknown $suite test group: $group" >&2
    exit 2
}

# Reject incomplete worktrees before preparing the checker or installing JS
# dependencies. Standalone conformance wrappers also perform these checks.
case "$suite" in
    libc)
        case "$group" in all|functional-regression|math) ;; *) invalid_group ;; esac
        conformance_preflight libc node
        ;;
    posix)
        conformance_preflight posix node
        ;;
    sortix)
        case "$group" in
            include) conformance_preflight sortix node compile-only ;;
            all|basic|runtime) conformance_preflight sortix node ;;
            *) invalid_group ;;
        esac
        ;;
    vitest)
        case "$group" in all|1/2|2/2|resource-isolated|exact-abi-source) ;; *) invalid_group ;; esac
        for sysroot in sysroot sysroot64; do
            [ -f "$sysroot/lib/libc.a" ] ||
                conformance_setup_error "missing $sysroot/lib/libc.a. Run ./run.sh setup."
        done
        if [ "$group" != resource-isolated ]; then
            conformance_require_rootfs node
        fi
        conformance_require_artifact kernel.wasm './run.sh setup' >/dev/null
        if [ "$group" != exact-abi-source ]; then
            conformance_require_candidate './run.sh setup --all' programs/ruby/ruby.wasm
            conformance_require_candidate 'scripts/dev-shell.sh bash scripts/build-programs.sh' programs/exec-child.wasm
        fi
        ;;
    browser)
        if [ "${PREPARE_BROWSER_ASSETS:-0}" != 1 ] && [ "${PREPARE_BROWSER_ASSETS:-false}" != true ]; then
            conformance_require_rootfs browser
            conformance_require_artifact kernel.wasm './run.sh setup' >/dev/null
        fi
        ;;
esac

# WHY: every conformance case starts a fresh Node resolver under a short
# timeout. Prepare one exact worktree-local checker before parallel cases
# begin; each process still executes the source-freshness check, but none
# starts a competing Cargo build or waits on Cargo's target-directory lock.
case "$suite" in
    vitest|browser|libc|posix|sortix)
        prepared_xtask="${WASM_POSIX_XTASK_BIN:-}"
        if [ -d "$REPO_ROOT/.ci-test-binary-cache/programs" ]; then
            prepared_xtask="$REPO_ROOT/target/$(host_target)/release/xtask"
        elif [ -z "$prepared_xtask" ]; then
            host="$(host_target)"
            cargo build --release -p xtask --target "$host" --quiet
            prepared_xtask="$REPO_ROOT/target/$host/release/xtask"
        fi
        if [ ! -f "$prepared_xtask" ] || [ ! -x "$prepared_xtask" ]; then
            conformance_setup_error "missing executable prepared package checker: $prepared_xtask. Run ./run.sh setup."
        fi
        export WASM_POSIX_XTASK_BIN="$prepared_xtask"
        ;;
esac

# run_exact_abi_source_vitest <inventory-root>
# Runs only source-only evidence. <inventory-root>/evidence holds the
# registry lists from read_vitest_evidence_classes, already checked against
# Vitest's live inventory by the caller.
run_exact_abi_source_vitest() {
    local inventory_root="$1"
    local classes="$REPO_ROOT/$vitest_evidence_classes_registry"
    local source_declared="$inventory_root/evidence/source-only"
    local source_shared_declared="$inventory_root/source-shared-declared"
    local selected="$inventory_root/selected"
    local selected_raw="$inventory_root/selected-raw"
    local resource_cases
    local resource_line
    local resource_file_number
    local test_file
    local test_marker
    local test_pattern
    local inventory_json
    local mapped_names
    local listed_names
    local matches
    local excluded_arg
    local index
    local path
    local line_number=0
    local selected_path
    local -a prepared_excludes=()
    local -a source_resource_files=()
    local -a source_resource_markers=()
    local -a source_resource_excludes=()
    local seen_source_resource_files="|"

    while IFS= read -r path; do
        case "$path" in
            host/*) selected_path="${path#host/}" ;;
            *) selected_path="../$path" ;;
        esac
        prepared_excludes+=("--exclude=$selected_path")
    done < "$inventory_root/evidence/prepared-product"
    LC_ALL=C sort "$source_declared" > "$source_shared_declared"

    # Resource-isolated tests retain their fresh-process boundary even when
    # they are source-only. Exclude each such file from the shared exact run,
    # prove that its marker inventory is exhaustive, and restore every case in
    # a separate Vitest process below.
    resource_cases="$REPO_ROOT/scripts/ci-vitest-resource-isolated-cases.tsv"
    line_number=0
    while IFS= read -r resource_line || [ -n "${resource_line:-}" ]; do
        line_number=$((line_number + 1))
        case "${resource_line:-}" in
            ""|\#*) continue ;;
        esac
        case "$resource_line" in
            *$'\t'*) ;;
            *)
                echo "ci-run-test-suite: invalid resource-isolated case at $resource_cases:$line_number" >&2
                exit 2
                ;;
        esac
        test_file="${resource_line%%$'\t'*}"
        test_marker="${resource_line#*$'\t'}"
        if [ -z "$test_file" ] || [ -z "$test_marker" ] || \
           [[ "$test_marker" == *$'\t'* ]] || \
           [ ! -f "$REPO_ROOT/$test_file" ]; then
            echo "ci-run-test-suite: invalid resource-isolated case at $resource_cases:$line_number" >&2
            exit 2
        fi
        case "$test_marker" in
            [A-Z]*) ;;
            *)
                echo "ci-run-test-suite: invalid resource-isolated marker at $resource_cases:$line_number" >&2
                exit 2
                ;;
        esac
        case "$test_marker" in
            *[!A-Z0-9_]*)
                echo "ci-run-test-suite: invalid resource-isolated marker at $resource_cases:$line_number" >&2
                exit 2
                ;;
        esac
        grep -Fxq "$test_file" "$source_declared" || continue
        for index in "${!source_resource_files[@]}"; do
            if [ "${source_resource_files[$index]}" = "$test_file" ] && \
               [ "${source_resource_markers[$index]}" = "$test_marker" ]; then
                echo "ci-run-test-suite: duplicate resource-isolated case at $resource_cases:$line_number" >&2
                exit 2
            fi
        done
        source_resource_files+=("$test_file")
        source_resource_markers+=("$test_marker")
        case "$seen_source_resource_files" in
            *"|$test_file|"*) ;;
            *)
                case "$test_file" in
                    host/*) selected_path="${test_file#host/}" ;;
                    *) selected_path="../$test_file" ;;
                esac
                source_resource_excludes+=("--exclude=$selected_path")
                prepared_excludes+=("--exclude=$selected_path")
                awk -v omitted="$test_file" '$0 != omitted' \
                    "$source_shared_declared" \
                    > "$source_shared_declared.next"
                mv "$source_shared_declared.next" "$source_shared_declared"
                seen_source_resource_files="${seen_source_resource_files}${test_file}|"
                ;;
        esac
    done < "$resource_cases"

    resource_file_number=0
    for excluded_arg in "${source_resource_excludes[@]}"; do
        resource_file_number=$((resource_file_number + 1))
        selected_path="${excluded_arg#--exclude=}"
        case "$selected_path" in
            test/*) test_file="host/$selected_path" ;;
            ../*) test_file="${selected_path#../}" ;;
            *)
                echo "ci-run-test-suite: invalid source-only resource path: $selected_path" >&2
                exit 2
                ;;
        esac
        inventory_json="$inventory_root/resource-$resource_file_number.json"
        mapped_names="$inventory_root/resource-$resource_file_number-mapped"
        listed_names="$inventory_root/resource-$resource_file_number-listed"
        if ! (
            cd host
            npx vitest list --config vitest.inventory.config.ts \
                --no-static-parse "$selected_path" --json="$inventory_json"
        ); then
            echo "ci-run-test-suite: could not enumerate source-only resource-isolated file: $test_file" >&2
            exit 2
        fi
        if ! jq -e \
            --arg expected_file "$REPO_ROOT/$test_file" '
              type == "array" and
              length > 0 and
              all(.[];
                type == "object" and
                .file == $expected_file and
                (.name | type) == "string" and
                (.name | length) > 0
              )
            ' "$inventory_json" >/dev/null; then
            echo "ci-run-test-suite: invalid source-only resource-isolated inventory for $test_file" >&2
            exit 2
        fi
        : > "$mapped_names"
        for index in "${!source_resource_files[@]}"; do
            [ "${source_resource_files[$index]}" = "$test_file" ] || continue
            test_marker="${source_resource_markers[$index]}"
            test_pattern="(^|[^A-Z0-9_])${test_marker}([^A-Z0-9_]|$)"
            matches="$(jq \
                --arg pattern "$test_pattern" \
                '[.[] | select(.name | test($pattern))] | length' \
                "$inventory_json")"
            if [ "$matches" -ne 1 ]; then
                echo "ci-run-test-suite: source-only resource-isolated marker must select exactly one test in $test_file: $test_marker" >&2
                exit 2
            fi
            jq -r \
                --arg pattern "$test_pattern" \
                '.[] | select(.name | test($pattern)) | .name' \
                "$inventory_json" >> "$mapped_names"
        done
        jq -r '.[].name' "$inventory_json" | LC_ALL=C sort > "$listed_names"
        LC_ALL=C sort -o "$mapped_names" "$mapped_names"
        if [ "$(LC_ALL=C uniq -d "$mapped_names" | wc -l | tr -d '[:space:]')" -ne 0 ] || \
           ! cmp -s "$listed_names" "$mapped_names"; then
            echo "ci-run-test-suite: source-only resource-isolated manifest does not exactly cover $test_file" >&2
            exit 2
        fi
    done

    node --input-type=module - "$REPO_ROOT" "$classes" <<'NODE'
import {
  existsSync,
  lstatSync,
  readFileSync,
  realpathSync,
} from "node:fs";
import {
  dirname,
  extname,
  isAbsolute,
  join,
  normalize,
  relative,
  resolve,
  sep,
} from "node:path";

import { createRequire } from "node:module";

const [rootInput, classesPath] = process.argv.slice(2);
const root = realpathSync(rootInput);
const ts = createRequire(join(root, "host/package.json"))("typescript");
const rows = readFileSync(classesPath, "utf8")
  .split("\n")
  .filter((line) => line.length > 0 && !line.startsWith("#"))
  .map((line) => line.split("\t"));
const prepared = new Set(
  rows
    .filter(([, evidenceClass]) => evidenceClass === "prepared-product")
    .map(([path]) => resolve(root, path)),
);
const sources = rows
  .filter(([, evidenceClass]) => evidenceClass === "source-only")
  .map(([path]) => resolve(root, path));
const extensions = [".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".json"];
const specifiersByFile = new Map();

function importSpecifiers(file) {
  if (extname(file) === ".json") return [];
  const cached = specifiersByFile.get(file);
  if (cached !== undefined) return cached;
  const ast = ts.createSourceFile(file, readFileSync(file, "utf8"), ts.ScriptTarget.Latest, true);
  const result = new Set();
  function visit(node) {
    let specifier;
    if (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) {
      specifier = node.moduleSpecifier;
    } else if (ts.isExternalModuleReference(node)) {
      specifier = node.expression;
    } else if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument)) {
      specifier = node.argument.literal;
    } else if (ts.isCallExpression(node) && (
      node.expression.kind === ts.SyntaxKind.ImportKeyword ||
      (ts.isIdentifier(node.expression) && node.expression.text === "require")
    )) {
      specifier = node.arguments[0];
    }
    if (specifier && ts.isStringLiteralLike(specifier)) result.add(specifier.text);
    ts.forEachChild(node, visit);
  }
  visit(ast);
  specifiersByFile.set(file, result);
  return result;
}

function candidates(base) {
  const values = [base];
  const extension = extname(base);
  for (const candidateExtension of extensions) values.push(base + candidateExtension);
  if (extension) {
    const stem = base.slice(0, -extension.length);
    for (const candidateExtension of extensions) values.push(stem + candidateExtension);
  } else {
    for (const candidateExtension of extensions) values.push(base + candidateExtension);
    for (const candidateExtension of extensions) {
      values.push(join(base, "index" + candidateExtension));
    }
  }
  return [...new Set(values)];
}

function localImport(from, specifier) {
  const clean = specifier.replace(/[?#].*$/, "");
  let base = null;
  if (clean.startsWith(".")) base = resolve(dirname(from), clean);
  else if (clean === "@host") base = resolve(root, "host/src/index");
  else if (clean.startsWith("@host/")) {
    base = resolve(root, "host/src", clean.slice("@host/".length));
  } else {
    return null;
  }
  for (const candidate of candidates(base)) {
    if (!existsSync(candidate)) continue;
    const metadata = lstatSync(candidate);
    if (metadata.isSymbolicLink() || !metadata.isFile()) continue;
    const exact = normalize(candidate);
    const rel = relative(root, exact);
    if (rel === "" || rel === ".." || rel.startsWith(`..${sep}`) || isAbsolute(rel)) {
      throw new Error(`source-only import escapes the repository: ${specifier}`);
    }
    return exact;
  }
  throw new Error(
    `source-only local import cannot be resolved: ${relative(root, from)} -> ${specifier}`,
  );
}

for (const source of sources) {
  const pending = [source];
  const visited = new Set();
  while (pending.length > 0) {
    const current = pending.pop();
    if (visited.has(current)) continue;
    visited.add(current);
    const rel = relative(root, current);
    if (rel === "host/src/binary-resolver.ts") {
      throw new Error(`source-only import closure reaches binary-resolver: ${relative(root, source)}`);
    }
    if (current !== source && prepared.has(current)) {
      throw new Error(`source-only import closure reaches prepared-product test: ${relative(root, source)} -> ${rel}`);
    }
    for (const specifier of importSpecifiers(current)) {
      const imported = localImport(current, specifier);
      if (imported !== null) pending.push(imported);
    }
  }
}
NODE

    if [ -s "$source_shared_declared" ]; then
        (
            cd host
            npx vitest list --filesOnly \
                "${prepared_excludes[@]}" \
                "${disabled_software_vitest_excludes[@]}"
        ) > "$selected_raw"
    else
        : > "$selected_raw"
    fi
    vitest_relative_paths "$REPO_ROOT" < "$selected_raw" > "$selected"
    LC_ALL=C sort -o "$selected" "$selected"
    if [ -n "$(LC_ALL=C uniq -d "$selected")" ] ||
       ! cmp -s "$source_shared_declared" "$selected"; then
        echo "ci-run-test-suite: Vitest source-only selection differs from the protected evidence classes" >&2
        diff -u "$source_shared_declared" "$selected" >&2 || true
        exit 2
    fi

    npx --prefix host playwright install chromium
    if [ -s "$source_shared_declared" ]; then
        (
            cd host
            bash "$REPO_ROOT/scripts/record-test-report.sh" vitest \
                npx vitest run \
                "${prepared_excludes[@]}" \
                "${disabled_software_vitest_excludes[@]}"
        )
    fi
    for index in "${!source_resource_files[@]}"; do
        test_file="${source_resource_files[$index]}"
        case "$test_file" in
            host/*) selected_path="${test_file#host/}" ;;
            *) selected_path="../$test_file" ;;
        esac
        test_marker="${source_resource_markers[$index]}"
        test_pattern="(^|[^A-Z0-9_])${test_marker}([^A-Z0-9_]|$)"
        (
            cd host
            bash "$REPO_ROOT/scripts/record-test-report.sh" vitest \
                npx vitest run "$selected_path" \
                --testNamePattern="$test_pattern"
        )
    done
}

install_node_deps() {
    PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1 npm ci --no-audit --no-fund
    (
        cd host
        PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1 npm ci --no-audit --no-fund
    )
}

run_timed() {
    local limit="$1"
    local label="$2"
    shift 2

    echo "::group::$label"
    set +e
    if command -v timeout >/dev/null 2>&1; then
        timeout --kill-after=30s "$limit" "$@"
    else
        "$@"
    fi
    local status=$?
    set -e
    if [ "$status" -ne 0 ]; then
        echo "::error::$label failed with status $status"
    fi
    echo "::endgroup::"
    return "$status"
}

run_pages_shaped_browser_build() {
    local app="$REPO_ROOT/apps/browser-demos"
    local dist="$app/dist"
    local output

    if [ -e "$dist" ] || [ -L "$dist" ]; then
        echo "ci-run-test-suite: ordinary browser build found stale output: $dist" >&2
        return 1
    fi
    # WHY: the narrow shell proof selects two Vite entries and later exposes
    # private mirror bytes. Prepare-merge must first compile the ordinary
    # Pages-shaped product so neither test-only setting can hide a broken
    # gallery entry, production base path, or service-worker build.
    (
        cd "$app"
        env \
            -u KANDELO_BROWSER_DEMO_INPUTS \
            -u KANDELO_PLAYWRIGHT_SERVE_DIST \
            WASM_POSIX_RESOLUTION_POLICY=source-only-v1 \
            WASM_POSIX_SOURCE_ONLY_BINARY_ROOT="$REPO_ROOT/local-binaries/source-only-v1" \
            VITE_BASE=/kandelo/ \
            VITE_CORS_PROXY_URL='https://wordpress-playground-cors-proxy.net/?' \
            npm run build
        for output in \
            index.html \
            pages/kandelo/index.html \
            service-worker.js
        do
            [ -f "$dist/$output" ] || {
                echo "ci-run-test-suite: ordinary browser build omitted $output" >&2
                return 1
            }
        done
    )
    rm -rf -- "$dist"
}

case "$suite" in
    cargo-workspace)
        python3 "$REPO_ROOT/scripts/build-program-baseline.py"
        # Host-run unit + integration tests for every workspace crate EXCEPT
        # xtask: kandelo (kernel), fork-instrument, wasm-posix-shared,
        # wasm-local-root-spill. `--workspace` is
        # closed-by-default: a new crate under crates/ is gated with no
        # allow-list edit, and each crate's integration tests run too (no
        # `--lib`, which would silently run 0 tests for a bin-only crate such
        # as wasm-local-root-spill). xtask is excluded because it is gated
        # separately as the always-run `cargo-xtask` suite -- it lives under
        # tools/ (outside the kernel change-scope) and its regressions are
        # independent of kernel changes. `--target <host>` is REQUIRED: the
        # default wasm32-unknown-unknown target has no host test runner, and
        # host-only deps (getrandom; xtask's ring/zstd) do not cross-compile.
        HOST_TARGET="$(host_target)"
        # kandelo-glsl's dEQP shader-corpus test fails loudly without its
        # corpus, which is derived from the pinned VK-GL-CTS archive and
        # never committed. Stage it first; xtask fetches the archive
        # through the sha256-verified source cache local builds share
        # (KANDELO_SOURCE_CACHE_ROOT, else ~/.cache/kandelo/source-only).
        deqp_glsl_corpus="$REPO_ROOT/target/deqp-glsl-corpus"
        cargo run -q -p xtask --target "$HOST_TARGET" -- \
            deqp-glsl-corpus "$deqp_glsl_corpus"
        KANDELO_DEQP_GLSL_CORPUS="$deqp_glsl_corpus" \
            cargo test --workspace --exclude xtask --target "$HOST_TARGET"
        # The in-thread kernel (docs/in-thread-kernel.md): direct-entry is a
        # default feature of the kandelo crate, so the workspace run above
        # tests it, but not with the lock-order checker. Test that, build the
        # shipped (direct-entry) and debug (lock-order) Wasm kernels in their
        # own target directory (the ordinary kernel artifact stays untouched),
        # check each one's lock with several instances on one memory, and
        # model-check the kernel lock with loom in its standalone workspace.
        cargo test -p runtime-core --lib --target "$HOST_TARGET" \
            --features direct-entry,lock-order
        for features in direct-entry direct-entry,lock-order; do
            CARGO_TARGET_DIR="$REPO_ROOT/target/direct-entry" \
                cargo build --release -p kandelo -Z build-std=core,alloc \
                --features "$features"
            node tests/kernel-sync/direct-kernel-check.mjs \
                "$REPO_ROOT/target/direct-entry/wasm32-unknown-unknown/release/kandelo_kernel.wasm"
        done
        (
            cd tests/kernel-sync
            cargo test --locked --target "$HOST_TARGET"
            RUSTFLAGS="--cfg loom" CARGO_TARGET_DIR=target-loom \
                cargo test --locked --target "$HOST_TARGET" --test loom --release
        )
        ;;
    cargo-xtask)
        # Package-system automation unit tests (tools/xtask/**): package
        # resolver, binaries-dir placement, and archive staging/naming. The
        # program preparation integration tests embed the pinned ABI fixtures.
        # The process import audit reads the kernel import contract from both
        # sysroots' libc.a, so prepare both before running any tests.
        python3 "$REPO_ROOT/scripts/build-program-baseline.py"
        bash "$REPO_ROOT/scripts/build-musl.sh" --ensure
        bash "$REPO_ROOT/scripts/build-musl.sh" --ensure --arch wasm64posix
        HOST_TARGET="$(host_target)"
        cargo test -p xtask --target "$HOST_TARGET" -- \
            "${disabled_software_cargo_test_args[@]}"
        ;;
    runtime-workarounds)
        # Does each confirmed outside-runtime defect still reproduce? Runs
        # the registry's standalone reproductions (tests/runtime-workarounds/)
        # in the runtimes installed on this machine and compares each verdict
        # with its entry.toml. The driver imports Playwright from
        # apps/browser-demos and needs its browsers installed.
        install_node_deps
        (
            cd apps/browser-demos
            PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1 npm ci --no-audit --no-fund
            # chromium is what driver.test.mjs drives; firefox and webkit are
            # the other engines registry entries target. An engine that is
            # missing would otherwise surface as "could not launch" verdicts.
            if [ "$(uname -s)" = "Linux" ]; then
                run_timed 30m "Install Playwright browsers" \
                    env PATH="/usr/bin:/bin:$PATH" \
                    npx playwright install --with-deps chromium firefox webkit
            else
                run_timed 30m "Install Playwright browsers" \
                    npx playwright install chromium firefox webkit
            fi
        )
        node --test tests/runtime-workarounds/driver.test.mjs
        cargo run -p xtask --target "$(host_target)" --quiet -- runtime-workarounds run
        ;;
    vitest)
        vitest_inventory_dir="$(
            mktemp -d \
                "${RUNNER_TEMP:-/tmp}/kandelo-vitest-inventory.XXXXXX"
        )"
        cleanup_vitest_inventory() {
            rm -rf -- "$vitest_inventory_dir"
        }
        trap cleanup_vitest_inventory EXIT
        # WHY: every group, not only exact-abi-source, proves that the
        # evidence-class registry and Vitest's file inventory agree before any
        # test runs. Stale rows fail before dependency installation.
        read_vitest_evidence_classes "$REPO_ROOT" "$vitest_inventory_dir/evidence"
        install_node_deps
        check_vitest_evidence_coverage "$REPO_ROOT" "$vitest_inventory_dir/evidence"
        if [ "$group" = "exact-abi-source" ]; then
            # This workspace contains the rootfs fixture and its source. Tests
            # that create or inspect VFS images need the exact reader as well.
            image_module_builder="$REPO_ROOT/crates/kandelo-image-module/build-wasm.sh"
            if ! bash "$image_module_builder" --verify-fresh; then
                bash "$image_module_builder"
            fi
            run_exact_abi_source_vitest "$vitest_inventory_dir"
            exit 0
        fi
        # Missing or refused fixtures used to yield an empty Ruby inventory
        # when its describe block was conditionally skipped. Check the actual
        # resolver results before starting collection.
        ruby_wasm=$(conformance_require_artifact programs/ruby/ruby.wasm './run.sh setup --all')
        exec_child_wasm=$(conformance_require_artifact programs/exec-child.wasm \
            'scripts/dev-shell.sh bash scripts/build-programs.sh')
        resource_cases="$REPO_ROOT/scripts/ci-vitest-resource-isolated-cases.tsv"
        resource_files=()
        resource_markers=()
        resource_excludes=()
        seen_resource_files="|"
        line_number=0
        while IFS= read -r resource_line || [ -n "${resource_line:-}" ]; do
            line_number=$((line_number + 1))
            case "${resource_line:-}" in
                ""|\#*) continue ;;
            esac
            case "$resource_line" in
                *$'\t'*) ;;
                *)
                    echo "ci-run-test-suite: invalid resource-isolated case at $resource_cases:$line_number" >&2
                    exit 2
                    ;;
            esac
            test_file="${resource_line%%$'\t'*}"
            test_marker="${resource_line#*$'\t'}"
            if [ -z "$test_file" ] || [ -z "$test_marker" ] || \
                [[ "$test_marker" == *$'\t'* ]] || \
                [ ! -f "$REPO_ROOT/$test_file" ]; then
                echo "ci-run-test-suite: invalid resource-isolated case at $resource_cases:$line_number" >&2
                exit 2
            fi
            case "$test_marker" in
                [A-Z]*) ;;
                *)
                    echo "ci-run-test-suite: invalid resource-isolated marker at $resource_cases:$line_number" >&2
                    exit 2
                    ;;
            esac
            case "$test_marker" in
                *[!A-Z0-9_]*)
                    echo "ci-run-test-suite: invalid resource-isolated marker at $resource_cases:$line_number" >&2
                    exit 2
                    ;;
            esac
            for index in "${!resource_files[@]}"; do
                if [ "${resource_files[$index]}" = "$test_file" ] && \
                    [ "${resource_markers[$index]}" = "$test_marker" ]; then
                    echo "ci-run-test-suite: duplicate resource-isolated case at $resource_cases:$line_number" >&2
                    exit 2
                fi
            done
            resource_files+=("$test_file")
            resource_markers+=("$test_marker")
            case "$seen_resource_files" in
                *"|$test_file|"*) ;;
                *)
                    resource_excludes+=("--exclude=../$test_file")
                    seen_resource_files="${seen_resource_files}${test_file}|"
                    ;;
            esac
        done < "$resource_cases"
        if [ "${#resource_files[@]}" -eq 0 ]; then
            echo "ci-run-test-suite: resource-isolated case manifest is empty" >&2
            exit 2
        fi

        case "$group" in
            all) vitest_args=() ;;
            1/2|2/2) vitest_args=("--shard=$group") ;;
            resource-isolated) vitest_args=() ;;
            *) invalid_group ;;
        esac

        # The ordinary shards exclude each whole declared file. Prove that the
        # manifest is a bijection with the file's live Vitest inventory before
        # doing so: a new, removed, misspelled, or duplicate case must fail
        # loudly rather than silently losing or multiplying coverage.
        vitest_resource_inventory_dir="$vitest_inventory_dir"
        resource_file_number=0
        for excluded_arg in "${resource_excludes[@]}"; do
            resource_file_number=$((resource_file_number + 1))
            test_file="${excluded_arg#--exclude=../}"
            inventory_json="$vitest_resource_inventory_dir/inventory-$resource_file_number.json"
            mapped_names="$vitest_resource_inventory_dir/mapped-$resource_file_number"
            listed_names="$vitest_resource_inventory_dir/listed-$resource_file_number"
            if ! (
                cd host
                npx vitest list --config vitest.inventory.config.ts --no-static-parse \
                    "../$test_file" \
                    --json="$inventory_json"
            ); then
                echo "ci-run-test-suite: could not enumerate resource-isolated file: $test_file" >&2
                exit 2
            fi
            if ! jq -e \
                --arg expected_file "$REPO_ROOT/$test_file" '
                  type == "array" and
                  length > 0 and
                  all(.[];
                    type == "object" and
                    .file == $expected_file and
                    (.name | type) == "string" and
                    (.name | length) > 0
                  )
                ' "$inventory_json" >/dev/null; then
                echo "ci-run-test-suite: invalid resource-isolated inventory for $test_file" >&2
                exit 2
            fi
            : > "$mapped_names"
            for index in "${!resource_files[@]}"; do
                [ "${resource_files[$index]}" = "$test_file" ] || continue
                test_marker="${resource_markers[$index]}"
                test_pattern="(^|[^A-Z0-9_])${test_marker}([^A-Z0-9_]|$)"
                matches="$(jq \
                    --arg pattern "$test_pattern" \
                    '[.[] | select(.name | test($pattern))] | length' \
                    "$inventory_json")"
                if [ "$matches" -ne 1 ]; then
                    echo "ci-run-test-suite: resource-isolated marker must select exactly one test in $test_file: $test_marker" >&2
                    exit 2
                fi
                jq -r \
                    --arg pattern "$test_pattern" \
                    '.[] | select(.name | test($pattern)) | .name' \
                    "$inventory_json" >> "$mapped_names"
            done
            jq -r '.[].name' "$inventory_json" | LC_ALL=C sort \
                > "$listed_names"
            LC_ALL=C sort -o "$mapped_names" "$mapped_names"
            if [ "$(LC_ALL=C uniq -d "$mapped_names" | wc -l | tr -d '[:space:]')" -ne 0 ] || \
                ! cmp -s "$listed_names" "$mapped_names"; then
                echo "ci-run-test-suite: resource-isolated manifest does not exactly cover $test_file" >&2
                exit 2
            fi
        done

        npx --prefix host playwright install chromium
        if [ "$group" != "resource-isolated" ]; then
            # WHY: Vitest owns the hash-based ordinary-file partition. The
            # declarative heavyweight files are excluded from both shards and
            # restored below, one case per fresh process, so the combined jobs
            # retain exact coverage without carrying their observed resident
            # memory from one case into the next.
            (
                cd host
                bash "$REPO_ROOT/scripts/record-test-report.sh" vitest \
                    npx vitest run \
                    "${vitest_args[@]}" \
                    "${resource_excludes[@]}" \
                    "${disabled_software_vitest_excludes[@]}"
            )
        fi
        if [ "$group" = "all" ] || [ "$group" = "resource-isolated" ]; then
            for index in "${!resource_files[@]}"; do
                # WHY: host/options/program-byte WeakRefs cleared after each
                # measured case, but RSS stayed elevated in a long-lived
                # Vitest process. Fresh OS-process exit is the deterministic
                # reclamation boundary.
                test_marker="${resource_markers[$index]}"
                test_pattern="(^|[^A-Z0-9_])${test_marker}([^A-Z0-9_]|$)"
                if [ "${resource_files[$index]}" = packages/registry/ruby/test/posix-spawn.test.ts ]; then
                    [ -f "$ruby_wasm" ] ||
                        conformance_setup_error "missing $ruby_wasm. Run ./run.sh setup --all."
                    [ -f "$exec_child_wasm" ] ||
                        conformance_setup_error "missing $exec_child_wasm. Run scripts/dev-shell.sh bash scripts/build-programs.sh."
                fi
                (
                    cd host
                    bash "$REPO_ROOT/scripts/record-test-report.sh" vitest \
                        npx vitest run \
                        "../${resource_files[$index]}" \
                        --testNamePattern="$test_pattern"
                )
            done
        fi
        # [RUNTIME-WORKAROUND: JSC-TERMINATE-ATOMICS-WAIT-LEAK]
        # Re-run the teardown-reclamation tests on JSC (Bun) as well as V8,
        # since the workaround exists for JSC (Safari and Bun) and is a no-op
        # on V8. `bun` comes from the flake dev shell.
        # See docs/jsc-terminate-atomics-wait-workaround.md.
        # The heap-safepoint test runs here too: only JSC receives repeated
        # bounded waits (docs/browser-support.md, "JavaScriptCore garbage
        # collection and blocked workers").
        # WHY: this is a separate cross-runtime check, not part of Vitest's V8
        # partition. Run it on one shard so CI retains the check exactly once.
        if [ "$group" = "all" ] || [ "$group" = "1/2" ]; then
            (
                cd host
                KANDELO_VITEST_RUNTIME=bun bash "$REPO_ROOT/scripts/record-test-report.sh" vitest \
                    bun x --bun vitest run \
                    test/teardown-reclaim.test.ts \
                    test/pthread.test.ts \
                    test/heap-safepoint.test.ts
            )
        fi
        ;;
    browser)
        install_node_deps
        (
            cd apps/browser-demos
            PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1 npm ci --no-audit --no-fund
        )
        if [ "${PREPARE_BROWSER_ASSETS:-false}" = "true" ] || \
            [ "${PREPARE_BROWSER_ASSETS:-0}" = "1" ]; then
            # Publication-pending packages are deliberately absent from the
            # prepared release ledger. Materialize their exact PR recipes as
            # local test generations in the prepared binaries/ tree.
            bash scripts/materialize-ci-publication-blockers.sh
            # WHY plain `prepare-browser`: browser commands build the local
            # SourceOnly graph and reject the retired binary-selection modes.
            # `--already-materialized` exits 2 there, and run.sh no longer
            # parses `--fetch-only` at all (it becomes an unknown command),
            # so the old spelling failed before preparing anything.
            ./run.sh prepare-browser
            if [ "${VERIFY_BROWSER_PRODUCTION_BUILD:-false}" = "true" ] || \
                [ "${VERIFY_BROWSER_PRODUCTION_BUILD:-0}" = "1" ]; then
                run_pages_shaped_browser_build
            fi
        fi
        # The product asset check follows the projection prepared by run.sh.
        WASM_POSIX_RESOLUTION_POLICY=source-only-v1 \
            WASM_POSIX_SOURCE_ONLY_BINARY_ROOT="$REPO_ROOT/local-binaries/source-only-v1" \
            bash scripts/ci-check-browser-assets.sh
        (
            cd apps/browser-demos
            # Playwright exercises both product artifacts and SDK-built
            # standalone programs that live outside the package projection.
            unset WASM_POSIX_RESOLUTION_POLICY WASM_POSIX_SOURCE_ONLY_BINARY_ROOT
            if [ "$(uname -s)" = "Linux" ]; then
                run_timed 30m "Install Playwright browsers" \
                    env PATH="/usr/bin:/bin:$PATH" \
                    npx playwright install --with-deps chromium firefox webkit
            else
                run_timed 30m "Install Playwright browsers" \
                    npx playwright install chromium firefox webkit
            fi
            run_timed 20m "Run Chromium browser demo smoke suite" \
                bash "$REPO_ROOT/scripts/record-test-report.sh" playwright \
                    npx playwright test --grep-invert "@slow|@trap-signal" \
                    --project=chromium
            run_timed 10m "Run cross-browser contract smoke suite" \
                bash "$REPO_ROOT/scripts/record-test-report.sh" playwright \
                    npx playwright test \
                    test/boot-current-boundary.spec.ts \
                    test/bundled-process-churn.spec.ts \
                    test/coi.spec.ts \
                    test/machine-audio-activation.spec.ts \
                    test/playwright-worker-evaluate.spec.ts \
                    test/vfs-import-seal-boundary.spec.ts \
                    test/wasm-gc-reference-transport.spec.ts \
                    test/wasm-trap-signal.spec.ts \
                    test/worker-exit-trap.spec.ts \
                    --project=chromium --project=firefox --project=webkit
            if ! bash "$REPO_ROOT/crates/program-policy/build-wasm.sh" --verify-fresh; then
                bash "$REPO_ROOT/crates/program-policy/build-wasm.sh"
            fi
            run_timed 10m "Run offline program policy against the bundled worker" \
                bash "$REPO_ROOT/scripts/record-test-report.sh" playwright \
                    npx playwright test --config playwright-program-policy.config.ts \
                    --project=chromium --project=firefox --project=webkit
        )
        ;;
    libc)
        install_node_deps
        case "$group" in
            all)                   bash scripts/run-libc-tests.sh ;;
            functional-regression) bash scripts/run-libc-tests.sh functional regression ;;
            math)                  bash scripts/run-libc-tests.sh math ;;
            *)                     invalid_group ;;
        esac
        ;;
    posix)
        install_node_deps
        bash scripts/run-posix-tests.sh
        ;;
    sortix)
        install_node_deps
        case "$group" in
            all)     bash scripts/run-sortix-tests.sh --all ;;
            include) bash scripts/run-sortix-tests.sh include ;;
            basic)   bash scripts/run-sortix-tests.sh basic ;;
            runtime) bash scripts/run-sortix-tests.sh limits malloc stdio io signal process paths udp ;;
            *)       invalid_group ;;
        esac
        ;;
    *)
        echo "unknown CI test suite: $suite" >&2
        exit 2
        ;;
esac
