#!/bin/bash
# Repeat the round-trip harness in WebKit, alternating develop and #2030 twice.
set -u
cd "$(dirname "$0")/dev-wt"
OUT=../browser-gate; mkdir -p $OUT
for round in 2 3; do
  for side in base gate; do
    git checkout -q -- host docs
    [ $side = gate ] && git apply ../gate-full.patch
    echo "=== $side round $round $(date +%T)"
    npx playwright test -c benchmarks/syscall-round-trip/playwright.config.ts round-trip.spec.ts --project=webkit -g "in the browser" --reporter=list > $OUT/webkit-$side-$round.log 2>&1
    echo "exit=$?"
  done
done
git checkout -q -- host docs
