#!/bin/bash
# Re-check the host-layer rows that moved the same way in both rounds:
# syscall-io (select_timeout) and mariadb-innodb (bootstrap), 5 rounds each,
# develop vs host layer alternated three times.
set -u
cd "$(dirname "$0")/dev-wt"
OUT=../bench-host; mkdir -p $OUT
use() { git checkout -q -- host docs; git clean -qfd host/src/direct; [ "$1" = base ] || git apply ../host-89068.patch || { echo "apply failed"; exit 1; }; (cd host && npm run build > ../$OUT/build-$1.log 2>&1) || { echo "host build failed ($1)"; exit 1; }; }
for round in 1 2 3; do
  for side in base full; do
    use $side; echo "=== focus round $round $side $(date +%T)"
    for suite in syscall-io mariadb-innodb; do
      npx tsx benchmarks/run.ts --suite=$suite --rounds=5 > $OUT/focus-$suite-$side-$round.log 2>&1; echo "$suite exit=$?"
    done
  done
done
git checkout -q -- host docs; git clean -qfd host/src/direct
echo done
