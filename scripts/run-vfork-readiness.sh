#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "usage: scripts/run-vfork-readiness.sh mechanism|integration" >&2
  exit 2
fi

case "$1" in
  mechanism) integration=false ;;
  integration) integration=true ;;
  *) echo "usage: scripts/run-vfork-readiness.sh mechanism|integration" >&2;
     exit 2 ;;
esac
test -n "${IN_NIX_SHELL:-}" || {
  echo "run through scripts/dev-shell.sh" >&2
  exit 2
}

repo_root="$(cd "$(dirname "$0")/.." && pwd -P)"
if [ "$(pwd -P)" != "$repo_root" ]; then
  echo "run scripts/run-vfork-readiness.sh from the repository root" >&2
  exit 2
fi

bash scripts/test-vfork-readiness-interface.sh

bash scripts/build-programs.sh

(
  cd host
  npm run build
)

host_tests=(
  test/fork-references.test.ts
  test/vfork-production-mechanism.test.ts
  test/vfork-mechanism-trace.test.ts
  test/vfork-side-module-fixture.test.ts
  test/worker-quiescence.test.ts
  test/vfork-lifecycle-guest.test.ts
  test/fork-from-dlopen-side-module-e2e.test.ts
  test/fork-memory-clone-guest.test.ts
  test/process-table-replication.test.ts
  test/process-libraries.test.ts
)
browser_tests=(
  test/vfork-lifecycle.spec.ts
)

if $integration; then
  host_tests+=(
    test/prepared-exec-target.test.ts
    test/secure-exec.test.ts
  )
  browser_tests+=(
    test/prepared-exec-target.spec.ts
  )
fi

# Vitest and Playwright pass over a name that matches no file, as long as
# another one does.
for file in "${host_tests[@]/#/host/}" "${browser_tests[@]/#/apps/browser-demos/}"; do
  [ -f "$file" ] || { echo "$file is gone; take it out of this script or name what replaced it" >&2; exit 2; }
done

(
  cd host
  KANDELO_REQUIRE_SIDE_MODULE_FORK_E2E=1 npx vitest run "${host_tests[@]}"
)

host_target="$(rustc -vV | sed -n 's/^host: //p')"
if [ -z "$host_target" ]; then
  echo "rustc -vV did not report a host target" >&2
  exit 2
fi
cargo test -p fork-instrument --target "$host_target"

if $integration; then
  cargo test -p runtime-core --lib --target "$host_target" credentials:: -- --list | grep -q ': test$' ||
    { echo "no test of credentials in runtime-core" >&2; exit 1; }
  cargo test -p runtime-core --lib --target "$host_target" credentials::
fi

(
  cd apps/browser-demos
  npx playwright test "${browser_tests[@]}" \
    --project=chromium --project=firefox --project=webkit
)
