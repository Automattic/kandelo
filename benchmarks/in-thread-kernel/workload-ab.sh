#!/usr/bin/env bash
# Alternate the baseline and direct variants (ABBA order) for whole
# workloads, switching the checkout with variant.sh before each run.
# Usage (inside scripts/dev-shell.sh): workload-ab.sh <workload> <reps-per-run> <runs>
set -u
cd "$(dirname "$0")/../.."
w=$1; reps=$2; runs=$3
for run in $(seq 1 "$runs"); do
  order="baseline direct"; [ $((run % 2)) -eq 0 ] && order="direct baseline"
  for v in $order; do
    benchmarks/in-thread-kernel/variant.sh "$v" >&2 || { echo "run=$run variant=$v SWITCH FAILED"; exit 1; }
    load=$(/usr/sbin/sysctl -n vm.loadavg | awk '{print $2}')
    out=$(TIMEOUT=1800000 npx tsx benchmarks/in-thread-kernel/workload.ts "$w" "$reps" 2>&1)
    echo "$out" | grep -E '_ms=' | sed "s/^/run=$run variant=$v load=$load /"
    echo "$out" | grep -qE '_ms=' || echo "run=$run variant=$v FAILED: $(echo "$out" | tail -3 | tr '\n' ' ')"
  done
done
