#!/bin/bash
# Re-check syscall-io/lock_dense_* rows: develop vs host layer (#2033),
# stock kernel, alternated six times, 5 rounds each. Side order flips
# every round so warm-up order does not favour one side.
set -u
cd "$(dirname "$0")/dev-wt"
OUT=../bench-host; mkdir -p $OUT
use() { git checkout -q -- host docs; git clean -qfd host/src/direct; [ "$1" = base ] || git apply ../host-89068.patch || { echo "apply failed"; exit 1; }; (cd host && npm run build > ../$OUT/build-$1.log 2>&1) || { echo "host build failed ($1)"; exit 1; }; }
for round in 1 2 3 4 5 6; do
  if [ $((round % 2)) = 1 ]; then sides="base full"; else sides="full base"; fi
  for side in $sides; do
    use $side; echo "=== lock round $round $side $(date +%T)"
    npx tsx benchmarks/run.ts --suite=syscall-io --rounds=5 > $OUT/lock-$side-$round.log 2>&1; echo "exit=$?"
  done
done
git checkout -q -- host docs; git clean -qfd host/src/direct
echo done
