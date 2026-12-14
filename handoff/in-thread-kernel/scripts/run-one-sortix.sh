#!/usr/bin/env bash
# Replicates _run_runtime_test_worker for one Sortix test, keeping all output.
set -u
suite=$1; test=$2
F=$(mktemp -d); mkdir -p "$F/$suite/$(dirname "$test")"
cp tests/sortix/os-test/build/$suite/$test.wasm "$F/$suite/$test"
KERNEL_CWD= KANDELO_RUNNER_NETWORK=offline-egress KANDELO_GUEST_OUTPUT_FILE=$F/out \
KANDELO_RUNNER_FIXTURE_ROOT=$F KANDELO_RUNNER_FIXTURE_CWD=$suite KANDELO_RUNNER_GUEST_PROGRAM=$suite/$test \
KANDELO_RUNNER_VFS=isolated KANDELO_RUNNER_BUILTINS=explicit TIMEOUT=30000 \
node --experimental-wasm-exnref --import tsx/esm examples/run-example.ts "$F/$suite/$test" </dev/null 2>&1
echo "rc=$?"; echo "--- guest output:"; cat $F/out 2>/dev/null; rm -rf "$F"
