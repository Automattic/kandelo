#!/bin/bash
# The three sortix TIMEOUTs from the full run, develop vs host layer, 3 times each.
set -u
cd "$(dirname "$0")/dev-wt"
OUT=../conformance-host; mkdir -p $OUT
use() { git checkout -q -- host docs; git clean -qfd host/src/direct; [ "$1" = base ] || git apply ../host-89068.patch || { echo "apply failed"; exit 1; }; (cd host && npm run build > ../$OUT/build-$1.log 2>&1) || { echo "host build failed ($1)"; exit 1; }; }
for side in base full; do
  use $side
  for r in 1 2 3; do
    scripts/run-sortix-tests.sh basic poll/poll sys_select/select sys_time/select > $OUT/sortix-time-$side-$r.log 2>&1
    echo "$side $r exit=$? $(grep -E '^(PASS|FAIL|TIMEOUT):' $OUT/sortix-time-$side-$r.log | tr '\n' ' ')"
  done
done
git checkout -q -- host docs; git clean -qfd host/src/direct; (cd host && npm run build > ../$OUT/build-restore.log 2>&1)
echo done
