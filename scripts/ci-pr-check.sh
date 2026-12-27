#!/usr/bin/env bash
# Run one targeted check with its own tools.
set -euo pipefail

check="$1"
shift
case "$check" in
    selector) python3 scripts/test-ci-pr-checks.py ;;
    workflow)
        # Use the locked nixpkgs tools without realizing the full SDK shell.
        nix shell --inputs-from . nixpkgs#actionlint nixpkgs#shellcheck --command actionlint "$@"
        ;;
    changelog)
        scripts/dev-shell.sh --shell changelog-render python3 -m unittest discover -s tests/changelog -v
        ;;
    docs)
        npm ci --no-audit --no-fund
        npm run docs:build
        ;;
    host)
        npm ci --no-audit --no-fund
        npm --prefix host ci --no-audit --no-fund
        npm --prefix host run typecheck
        ;;
    host-boundary)
        npm --prefix host ci --no-audit --no-fund
        # CI checks out the merge of the PR into its base, so the first parent
        # is the base without this PR, also for a PR in a stack. The PR's own
        # base SHA can be older and would blame it for others' additions.
        # Elsewhere the test finds the merge base with origin/develop itself.
        if git rev-parse --verify --quiet 'HEAD^2' >/dev/null; then
            SYNTH_BASE_SHA="$(git rev-parse --verify 'HEAD^1')"
            export SYNTH_BASE_SHA
        fi
        npm --prefix host test -- run --config test/vitest.host-boundary.config.ts
        ;;
    test-classes)
        # Listing files needs Vitest and its config's imports, but no built
        # artifact: the check stops before any test or global setup runs.
        npm ci --no-audit --no-fund
        npm --prefix host ci --no-audit --no-fund
        bash scripts/check-vitest-evidence-classes.sh
        ;;
    browser-unit)
        npm ci --no-audit --no-fund
        npm --prefix host ci --no-audit --no-fund
        npm --prefix apps/browser-demos ci --no-audit --no-fund
        (
            cd apps/browser-demos
            npm run pretest:unit
            git ls-files -z -- '*.test.ts' |
                xargs -0 node --import tsx/esm --test --
        )
        ;;
    sdk)
        npm --prefix sdk ci --no-audit --no-fund
        (cd sdk && npm test -- test/config-site.test.ts)
        ;;
    proxy-unit)
        npm ci --no-audit --no-fund
        npm --prefix apps/spacefast-cors-proxy test
        ;;
    rust)
        target="$(rustc -vV | awk '/^host: / { print $2 }')"
        if [ "$#" -eq 0 ]; then
            cargo check --locked --workspace --target "$target"
        else
            for crate in "$@"; do
                case "$crate" in
                    # These packages have tests that need built artifacts or
                    # dev-shell tools this runner lacks: kandelo-glsl's
                    # emitter tests validate their output with
                    # glslangValidator from flake.nix. Type-check the
                    # selected package here; the cargo-workspace suite runs
                    # its tests in the dev shell daily and before merge.
                    # kandelo-syscall-submit is a Wasm-only binary with no
                    # host tests (`test = false`) and no library target.
                    runtime-core)
                        cargo check --locked --package "$crate" --target "$target"
                        # The in-thread kernel's runtime-core half exists only
                        # with this feature. Its kandelo half is Wasm-only; the
                        # cargo-workspace suite builds it.
                        cargo check --locked --package "$crate" --target "$target" \
                            --features direct-entry,lock-order ;;
                    kandelo|host-native|kandelo-glsl|kandelo-program-policy|kandelo-syscall-submit|xtask)
                        cargo check --locked --package "$crate" --target "$target" ;;
                    # The syscall submit module is a binary with no library
                    # or tests; the kernel build compiles it for wasm32.
                    kandelo-syscall-submit)
                        cargo check --locked --package "$crate" --target "$target" ;;
                    *)
                        cargo test --locked --package "$crate" --target "$target" --lib ;;
                esac
            done
        fi
        ;;
    sdk-sandbox-linux|sdk-sandbox-macos)
        # SDK tool delegation on each sandbox it uses (Landlock, sandbox-exec):
        # the supervisor's unit tests, whose sandbox and terminal code differs
        # by system, and delegated compiles with the real toolchain
        # (crates/kandelo-cc/tests/delegate_sandbox.rs).
        case "$check:$(uname -s)" in
            sdk-sandbox-linux:Linux | sdk-sandbox-macos:Darwin) ;;
            *) echo "ci-pr-check.sh: $check does not run on $(uname -s)" >&2; exit 1 ;;
        esac
        scripts/dev-shell.sh --shell sdk-sandbox bash -c '
            set -euo pipefail
            target="$(rustc -vV | awk "/^host: / { print \$2 }")"
            cargo test --locked --package kandelo-cc --target "$target" --lib delegate::
            cargo test --locked --package kandelo-cc --target "$target" --test delegate_sandbox'
        ;;
    package-inputs)
        # Selection parses build.toml. Also parse package
        # recipes here to catch TOML syntax errors before source builds.
        python3 -c 'from pathlib import Path; import tomllib
for path in sorted(Path("packages/registry").glob("*/package.toml")):
    try:
        tomllib.loads(path.read_text())
    except ValueError as exc:
        raise SystemExit(f"{path}: {exc}") from exc'
        ;;
    shell-syntax)
        for path in "$@"; do bash -n "$path"; done
        ;;
    *) echo "Unknown PR check: $check" >&2; exit 2 ;;
esac
