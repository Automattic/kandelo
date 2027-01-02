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
    graphics-native) scripts/run-graphics-native-tests.sh ;;
    host)
        npm ci --no-audit --no-fund
        npm --prefix host ci --no-audit --no-fund
        npm --prefix host run typecheck
        host/node_modules/.bin/tsc -p images/tsconfig.typecheck.json
        ;;
    host-boundary)
        python3 scripts/test-check-host-boundary.py
        python3 scripts/check-host-boundary.py
        ;;
    source-tests)
        # Every Vitest file that its class says needs no kernel, package or
        # image. Many of them read our source as text or keep lists of places in
        # it, so a change that only moves lines can break them.
        npm ci --no-audit --no-fund
        npm --prefix host ci --no-audit --no-fund
        # Some ask xtask. Without this, the first would build it in its own time.
        # WHY not prepare-xtask.sh: where there is Nix, it enters the
        # development shell, whose linker takes 20 minutes to build in CI.
        target="$(rustc -vV | awk '/^host: / { print $2 }')"
        cargo build --locked --release --package xtask --target "$target"
        export KANDELO_XTASK_BIN="$PWD/target/$target/release/xtask"
        # shellcheck source=check-vitest-evidence-classes.sh
        source scripts/check-vitest-evidence-classes.sh
        lists="${RUNNER_TEMP:-$PWD/.scratch}/vitest-classes"
        read_vitest_evidence_classes "$PWD" "$lists"
        files=()
        while IFS= read -r file; do
            case "$file" in
                host/*) files+=("${file#host/}") ;;
                *) files+=("../$file") ;;
            esac
        done < "$lists/source-only"
        # Vitest runs each file whose path contains one of these, so
        # test/zip.test.ts also asks for packages/registry/zip/test/zip.test.ts.
        while IFS= read -r file; do
            case "$file" in
                host/*) files+=(--exclude "${file#host/}") ;;
                *) files+=(--exclude "../$file") ;;
            esac
        done < "$lists/prepared-product"
        cd host
        # Some assemble a small Wasm module or make an archive. The development
        # shell has the tools; elsewhere, take the same ones from its lock file.
        run=()
        if ! command -v wat2wasm > /dev/null || ! command -v python3.14 > /dev/null; then
            run=(nix shell --inputs-from .. nixpkgs#wabt nixpkgs#python3 --command)
        fi
        KANDELO_TEST_SETUP=none ${run[@]+"${run[@]}"} npx vitest run "${files[@]}"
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
    image-size)
        target="$(rustc -vV | awk '/^host: / { print $2 }')"
        # A filter that matches no test passes, so ask for the one result.
        cargo test --locked --package xtask --bin xtask --target "$target" \
            -- the_file_list_of_an_image_stays_small | tee "$RUNNER_TEMP/image-size.log"
        grep -q '1 passed' "$RUNNER_TEMP/image-size.log"
        ;;
    crate-lists)
        # These tests build nothing; they read Cargo's metadata.
        target="$(rustc -vV | awk '/^host: / { print $2 }')"
        cargo test --locked --package xtask --bin xtask --target "$target" \
            -- stage_crates:: fork_instrument_tool_input_hash | tee "$RUNNER_TEMP/crate-lists.log"
        # A filter that matches no test passes, so ask for each result.
        for name in recipes_take_crates_from_cargo_and_name_them_as_inputs \
            a_staged_workspace_has_every_crate_that_its_manifests_name \
            the_kernel_package_names_every_crate_that_the_kernel_embeds \
            fork_instrument_tool_input_hash_shell_script_matches_cargo_closure; do
            grep -q "$name \.\.\. ok" "$RUNNER_TEMP/crate-lists.log" || { echo "$name did not run" >&2; exit 1; }
        done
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
                    kandelo|host-wasmtime|kandelo-glsl|kandelo-syscall-submit|xtask)
                        cargo check --locked --package "$crate" --target "$target" ;;
                    # The syscall submit module and the Wasm reader module are
                    # binaries with no library or tests; the kernel build
                    # compiles them for wasm32.
                    kandelo-syscall-submit|wasm-reader)
                        cargo check --locked --package "$crate" --target "$target" ;;
                    *)
                        cargo test --locked --package "$crate" --target "$target" --lib ;;
                esac
            done
        fi
        ;;
    libc-shared)
        # What libc.so needs from a program, by the recipe's own script. The
        # sandbox check's shell has the compiler without the SDK's linker,
        # which has no binary cache; the libc build needs these tools, too.
        work="${RUNNER_TEMP:-$PWD/.scratch}/libc-shared"
        mkdir -p "$work"
        nix build --inputs-from . --out-link "$work/tool" \
            nixpkgs#python3 nixpkgs#perl nixpkgs#nodejs_24 nixpkgs#gitMinimal
        tools="$(printf ':%s' "$work"/tool*/bin)"
        scripts/dev-shell.sh --shell sdk-sandbox bash -c \
            'PATH="$PATH$1"; bash packages/registry/libc-shared/compile-objects.sh "$2"' _ "$tools" "$work"
        ;;
    libc-shared-programs)
        # Build libc.so by its recipe, link programs with the SDK, and run them
        # with it on Node. The shell and the tools are those of the CI image:
        # they have the SDK's linker and wasm-opt, but not the default shell's
        # other compilers.
        work="${RUNNER_TEMP:-$PWD/.scratch}/libc-shared-programs"
        mkdir -p "$work"
        # Our linker and wasm-opt, as built from develop
        # (scripts/ci-linker-cache.sh). Without them, Nix builds both.
        cache=()
        if [ -f .scratch/nix-cache/nix-cache-info ]; then
            cache=(--extra-substituters "file://$PWD/.scratch/nix-cache?trusted=true")
        fi
        nix build ${cache[@]+"${cache[@]}"} --inputs-from . --out-link "$work/tool" .#ci-base-native \
            nixpkgs#python3 nixpkgs#perl nixpkgs#gitMinimal nixpkgs#jq nixpkgs#wabt
        tools="$(printf ':%s' "$work"/tool*/bin)"
        scripts/dev-shell.sh --shell ci-base-build bash -c '
            set -euo pipefail
            export PATH="$PWD/scripts/bin:$PWD/sdk/bin:$PATH$1"
            export KANDELO_BINARY_CACHE_ROOT="$2/packages" PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1
            npm ci --no-audit --no-fund
            npm --prefix host ci --no-audit --no-fund
            KANDELO_XTASK_BIN="$(bash scripts/prepare-xtask.sh)"
            export KANDELO_XTASK_BIN
            bash scripts/build-musl.sh --ensure --core-only
            for target in kernel fork-instrument; do "$KANDELO_XTASK_BIN" bootstrap "$target"; done
            built="$("$KANDELO_XTASK_BIN" build-deps --arch wasm32 resolve libc-shared | tail -1)"
            cd host
            KANDELO_TEST_LIBC_SHARED="$built/libc-shared.so" KANDELO_TEST_SETUP=none \
                npx vitest run test/libc-shared.test.ts' _ "$tools" "$work"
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
