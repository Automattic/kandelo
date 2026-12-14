#!/bin/bash
# Host PR evidence on develop 89068a4dec (pre-#1967 host layer, f211488f70) (dev-wt, existing artifacts):
# full Node benchmark suite, develop vs host layer (stock kernel), alternating A B A B. The suite
# runs the kernel Worker from host/dist, so each side rebuilds the host bundle.
set -u
cd "$(dirname "$0")/dev-wt"
OUT=../bench-host; mkdir -p $OUT
use() { git checkout -q -- host docs; git clean -qfd host/src/direct; [ "$1" = base ] || git apply ../host-89068.patch || { echo "apply failed"; exit 1; }; (cd host && npm run build > ../$OUT/build-$1.log 2>&1) || { echo "host build failed ($1)"; exit 1; }; }
for round in 1 2; do
  for side in base full; do
    use $side; echo "=== round $round $side $(date +%T)"
    npx tsx benchmarks/run.ts --rounds=3 > $OUT/node-$side-$round.log 2>&1; echo "node exit=$?"
    grep "Results saved" $OUT/node-$side-$round.log
  done
done
for side in base full; do
  use $side; echo "=== browser $side $(date +%T)"
  npx playwright test -c benchmarks/syscall-round-trip/playwright.config.ts round-trip.spec.ts --reporter=list > $OUT/browser-$side.log 2>&1
  echo "exit=$?"; grep -E "passed|failed" $OUT/browser-$side.log | tail -2
done
git checkout -q -- host docs; git clean -qfd host/src/direct
echo done
