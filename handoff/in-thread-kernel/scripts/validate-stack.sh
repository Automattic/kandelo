#!/bin/bash
# Validate each layer of the in-thread kernel PR stack in this clean worktree.
set -u
for b in t3/in-thread-kernel-kernel t3/in-thread-kernel-host t3/in-thread-kernel-experiments; do
  git checkout -q "$b"; echo "=== $b $(git rev-parse --short HEAD)"
  case "$b" in
    *kernel)
      cargo test -p runtime-core --target aarch64-apple-darwin --lib 2>&1 | grep -E "^test result|FAILED|^error" | tail -3
      cargo test -p runtime-core --features direct-entry --target aarch64-apple-darwin --lib 2>&1 | grep -E "^test result|FAILED|^error" | tail -3
      cargo test -q -p kandelo --target aarch64-apple-darwin --lib 2>&1 | grep -E "^test result|FAILED" | tail -2
      cargo build -q -p kandelo --features direct-entry -Z build-std=core,alloc --target wasm32-unknown-unknown --release 2>&1 | grep -E "^error" | head -3; echo "direct-entry build exit=${PIPESTATUS[0]}"
      cargo check -q -p kandelo --features direct-entry,lock-order -Z build-std=core,alloc --target wasm32-unknown-unknown --release 2>&1 | grep -E "^error" | head -3; echo "lock-order check exit=${PIPESTATUS[0]}"
      bash scripts/check-abi-version.sh 2>&1 | tail -2
      (cd benchmarks/in-thread-kernel/sync-check && cargo test -q --target aarch64-apple-darwin 2>&1 | grep -E "^test result" | tail -1) ;;
    *)
      (cd host && npx tsc --noEmit -p . 2>&1 | head -5; echo "tsc done"
       npx vitest run test/kernel-scratch-contract.test.ts test/kernel-entry-gate.test.ts test/process-generation-observation.test.ts test/node-worker-adapter.test.ts 2>&1 | grep -E "×|suite-health\] (files|info: failed)") ;;
  esac
done
