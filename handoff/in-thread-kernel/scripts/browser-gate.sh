#!/bin/bash
# #2030 browser check: syscall round-trip harness (real browser kernel Worker,
# entry gate) in Chromium, Firefox and WebKit, develop vs develop + #2030.
set -u
cd "$(dirname "$0")/dev-wt"
OUT=../browser-gate; mkdir -p $OUT
for side in base gate; do
  git checkout -q -- host docs
  [ $side = gate ] && git apply ../gate-full.patch
  echo "=== $side $(date +%T)"
  npx playwright test -c benchmarks/syscall-round-trip/playwright.config.ts round-trip.spec.ts --reporter=list > $OUT/$side.log 2>&1
  echo "exit=$?"; grep -E "passed|failed|flaky|skipped" $OUT/$side.log | tail -3
done
git checkout -q -- host docs
