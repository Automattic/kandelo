#!/bin/bash
# Entry-gate PR evidence on develop 89068a4dec (dev-wt, existing artifacts):
# full Node benchmark suite, baseline vs gate, alternating A B A B. The suite
# runs the kernel Worker from host/dist, so each side rebuilds the host bundle.
set -u
cd "$(dirname "$0")/dev-wt"
OUT=../bench-gate; mkdir -p $OUT
use() { git checkout -q -- host docs; git apply "../gate-$1.patch"; (cd host && npm run build > ../$OUT/build-$1.log 2>&1) || { echo "host build failed ($1)"; exit 1; }; }
for round in 1 2; do
  for side in diag full; do
    use $side; echo "=== round $round $side $(date +%T)"
    npx tsx benchmarks/run.ts --rounds=3 > $OUT/node-$side-$round.log 2>&1; echo "node exit=$?"
    grep "Results saved" $OUT/node-$side-$round.log
  done
done
git checkout -q -- host docs
echo done
