#!/usr/bin/env bash
# Run one daily validation job in the dev shell with the candidate checked out.
set -euo pipefail

suite="${1:?missing suite}"
base="${2:?missing captured main SHA}"
candidate="${3:?missing candidate SHA}"
reports="${4:?missing evidence directory}"
test "$(git rev-parse HEAD)" = "$candidate"
mkdir -p "$reports"
reports="$(cd "$reports" && pwd)"
export KANDELO_TEST_REPORT_DIR="$reports"

install_root_deps() {
    npm ci --no-audit --no-fund
}

install_host_deps() {
    install_root_deps
    npm --prefix host ci --no-audit --no-fund
}

install_browser_deps() {
    npm --prefix apps/browser-demos ci --no-audit --no-fund
}

install_browsers() (
    cd apps/browser-demos
    if [ "$(uname -s)" = Linux ]; then
        env PATH="/usr/bin:/bin:$PATH" npx playwright install --with-deps "$@"
    else
        npx playwright install "$@"
    fi
)

# The host finds artifacts by running xtask. Give the tests the one from the
# prepared workspace, so parallel test files don't each start a Cargo build.
use_prepared_xtask() {
    local host_target
    host_target="$(rustc -vV | awk '/^host:/ {print $2}')"
    export WASM_POSIX_XTASK_BIN="$PWD/target/$host_target/release/xtask"
}

case "$suite" in
    prepare)
        ./run.sh setup --all
        bash scripts/build-programs.sh
        # Transport the built outputs, including the SourceOnly projection and
        # its manifests. Keep them at their checkout-relative paths.
        host_target="$(rustc -vV | awk '/^host:/ {print $2}')"
        tar --zstd -cf "${5:?missing prepared workspace archive}" \
            sysroot sysroot64 local-binaries host/wasm host/dist \
            tools/bin/wasm-fork-instrument tools/bin/wasm-fork-instrument.input-hash \
            "target/$host_target/release/xtask" examples/*.wasm benchmarks/wasm/*.wasm
        ;;
    cargo-workspace|cargo-xtask|vitest|libc|posix|sortix|browser|runtime-workarounds)
        bash scripts/ci-run-test-suite.sh "$suite"
        ;;
    abi)
        bash scripts/build-musl.sh --ensure
        bash scripts/build-musl.sh --ensure --arch wasm64posix
        ABI_CHECK_BASE_REF="$base" bash scripts/check-abi-version.sh
        ;;
    browser-libc|browser-posix|browser-sortix)
        install_host_deps
        install_browser_deps
        install_browsers chromium
        use_prepared_xtask
        case "$suite" in
            browser-libc) bash scripts/run-browser-libc-tests.sh ;;
            browser-posix) bash scripts/run-browser-posix-tests.sh ;;
            browser-sortix) bash scripts/run-browser-sortix-tests.sh --all ;;
        esac
        ;;
    browser-memory)
        install_browser_deps
        install_browsers chromium firefox webkit
        bash scripts/check-browser-memory.sh
        ;;
    browser-extended)
        install_host_deps
        install_browser_deps
        install_browsers chromium
        use_prepared_xtask
        (
            cd apps/browser-demos
            bash ../../scripts/record-test-report.sh playwright \
                npx playwright test --project=chromium --grep "@slow|@trap-signal"
        )
        ;;
    browser-unit)
        install_host_deps
        install_browser_deps
        use_prepared_xtask
        npm --prefix apps/browser-demos run test:unit
        ;;
    package-build-roots)
        bash scripts/test-package-build-roots.sh
        ;;
    agent-skills)
        bash scripts/test-agent-skills.sh
        ;;
    agent-job)
        python3 evals/build-waiting/test_agent_job.py
        ;;
    sdk-link-contract)
        bash scripts/test-check-sdk-link-contract.sh
        python3 scripts/check-sdk-link-contract.py
        ;;
    program-imports)
        # Built programs may import from env only what the host provides.
        bash scripts/check-program-env-imports.sh
        ;;
    host-types)
        install_host_deps
        npm --prefix host run typecheck
        ;;
    docs)
        install_root_deps
        npm run docs:build
        ;;
    sdk)
        npm --prefix sdk ci --no-audit --no-fund
        (cd sdk && npm test)
        ;;
    proxy-unit)
        install_root_deps
        npm --prefix apps/spacefast-cors-proxy test
        ;;
    proxy-database|signalling)
        install_root_deps
        KANDELO_SIGNALLING_TEST_TOOLS=$("$KANDELO_NIX_BIN" build --impure --no-link --print-out-paths -f apps/signalling/spacefast/test/tools.nix)
        export KANDELO_SIGNALLING_TEST_TOOLS
        case "$suite" in
            proxy-database) npm --prefix apps/spacefast-cors-proxy run test:database ;;
            signalling) npm --prefix apps/signalling/spacefast test ;;
        esac
        ;;
    web-release)
        # Smoke-test the production bytes that the next step will package.
        install_host_deps
        ./run.sh build-browser
        install_browsers chromium
        (
            cd apps/browser-demos
            KANDELO_PLAYWRIGHT_SERVE_DIST=1 PLAYWRIGHT_JSON_OUTPUT_FILE="$reports/web-release.json" \
                npx playwright test test/shell-lazy-data.spec.ts \
                --project=chromium --forbid-only --reporter=list,json
        )
        if ! jq -e '.stats | .expected > 0 and .skipped == 0 and .flaky == 0 and .unexpected == 0' \
                "$reports/web-release.json" >/dev/null; then
            echo "The web release smoke test did not complete cleanly. See $reports/web-release.json." >&2
            exit 1
        fi
        ;;
    *)
        echo "Unknown daily validation suite: $suite" >&2
        exit 2
        ;;
esac

test "$(git rev-parse HEAD)" = "$candidate"
git diff --exit-code HEAD
