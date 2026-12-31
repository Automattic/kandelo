#!/usr/bin/env bash
# Builds the kgpu executor module the kernel-spawned GPU worker instantiates
# (crates/gpu-executor). Its memory is private and imported (never shared):
# the executor reads commands only from bytes the worker shell copied into
# it, so no other agent can change them after validation.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"
HOST="$(rustc -vV | awk '/^host/ {print $2}')"
ARTIFACT="local-binaries/kandelo_gpu_executor32.wasm"
FEATURES=standalone
# The module the host's tests of the renderer drive: its methods as exports.
if [ "${1:-}" = --renderer-tests ]; then
    ARTIFACT="local-binaries/kandelo_gpu_renderer_tests32.wasm"
    FEATURES=renderer-tests
    shift
fi
KEY="$(cargo run -q -p xtask --target "$HOST" -- workspace-closure-sha --crates kandelo-gpu-executor,kgpu-stream,wasm-posix-shared --recipe crates/gpu-executor/build-wasm.sh)"
if [ "${1:-}" = --verify-fresh ]; then
    test -f "$ARTIFACT" && test -f "$ARTIFACT.build-key" && test "$(cat "$ARTIFACT.build-key")" = "$KEY"
    exit
fi
test "$#" = 0
TEST_EXPORTS=()
if [ "$FEATURES" = renderer-tests ]; then
    for name in $(grep -o '\bbe_[A-Za-z0-9]*(' crates/gpu-executor/src/webgl/test_exports.rs | tr -d '('); do
        TEST_EXPORTS+=(-C "link-arg=--export=$name")
    done
fi
# 2 MiB initial, 256 MiB maximum: room for a maximal record and stream plus
# per-context state, while bounding what one worker can reserve.
export RUSTFLAGS="-C target-feature=+bulk-memory -Zunstable-options -C panic=immediate-abort -C opt-level=z -C link-arg=--no-entry -C link-arg=--import-memory -C link-arg=--export-memory -C link-arg=--initial-memory=2097152 -C link-arg=--max-memory=268435456"
for name in ge_version ge_interface ge_open ge_alloc ge_free ge_submissions ge_next ge_handle ge_flush ge_poll ge_pending ge_vblank ge_clock ge_frame ge_timer ge_snapshot ge_restore ge_capture ge_replay_feed ge_replay_finish ge_replay_message; do
    RUSTFLAGS="$RUSTFLAGS -C link-arg=--export=$name"
done
cargo rustc --release -p kandelo-gpu-executor --bin kandelo-gpu-executor-module \
    --features "$FEATURES" --target wasm32-unknown-unknown -Z build-std=core,alloc -- ${TEST_EXPORTS[@]+"${TEST_EXPORTS[@]}"}
SOURCE="target/wasm32-unknown-unknown/release/kandelo-gpu-executor-module.wasm"
if [ "$FEATURES" = renderer-tests ]; then
    cp "$SOURCE" "$ARTIFACT"
    printf '%s\n' "$KEY" > "$ARTIFACT.build-key"
    exit
fi
# [RUNTIME-WORKAROUND: BINARYEN-133-CONSTRAINT-ANALYSIS] -Oz schedules
# Binaryen 133's constraint-analysis pass, which aborts on some LLVM 23 code
# and measured no worthwhile win; Kandelo skips it everywhere until a
# re-measured decision (docs/future-improvements.md) says otherwise.
wasm-opt -Oz --skip-pass=constraint-analysis --enable-bulk-memory --enable-nontrapping-float-to-int "$SOURCE" -o "$SOURCE.opt"
node --input-type=module - "$SOURCE.opt" <<'JS'
import { readFileSync } from "node:fs";
const module = new WebAssembly.Module(readFileSync(process.argv[2]));
// The executor may reach the platform only through the shell's two import
// tables. A shell without one of these names fails to instantiate the module.
const imports = WebAssembly.Module.imports(module);
const tables = { gl: {}, shell: {} };
for (const { module: from, name, kind } of imports) {
  if (from === "env" && name === "memory" && kind === "memory") continue;
  if (!(from in tables) || kind !== "function") {
    throw new Error(`Executor module imports ${from}.${name} (${kind}), outside its shell's tables`);
  }
  tables[from][name] = from === "shell" ? () => 0
    : () => { throw new Error(`gl.${name} was called with no renderer`); };
}
if (!imports.some(({ module: from }) => from === "env")) throw new Error("Executor module does not import env.memory");
const exportNames = WebAssembly.Module.exports(module).map((e) => e.name).sort();
const expected = ["ge_alloc", "ge_capture", "ge_clock", "ge_flush", "ge_frame", "ge_free", "ge_handle", "ge_interface", "ge_next", "ge_open", "ge_pending", "ge_poll", "ge_replay_feed", "ge_replay_finish", "ge_replay_message", "ge_restore", "ge_snapshot", "ge_submissions", "ge_timer", "ge_vblank", "ge_version", "memory"];
if (JSON.stringify(exportNames) !== JSON.stringify(expected)) {
  throw new Error(`Executor module exports ${exportNames.join(",")}, expected ${expected.join(",")}`);
}
// Smoke the crossing with no renderer (no ge_open): a context create must come
// back ContextLost (2) with -ENODEV, and no GL call may be made.
const memory = new WebAssembly.Memory({ initial: 32, maximum: 4096 });
const instance = new WebAssembly.Instance(module, { env: { memory }, ...tables });
const e = instance.exports;
if (e.ge_version() !== 3) throw new Error("Unexpected executor protocol version");
// The shell's interface version must be the one built here.
const shell = readFileSync("host/src/kgpu/gpu-worker.ts", "utf8").match(/^const GE_INTERFACE_VERSION = (\d+);$/m);
if (!shell || Number(shell[1]) !== e.ge_interface()) {
  throw new Error(`Executor interface ${e.ge_interface()} but host/src/kgpu/gpu-worker.ts expects ${shell?.[1]}`);
}
if (e.memory.buffer instanceof SharedArrayBuffer) throw new Error("Executor memory must be private");
// Since protocol 2: a 32-byte header and a 32-byte completion.
const record = e.ge_alloc(32);
// ge_handle writes up to two completions (a faulted run, then its own).
const out = e.ge_alloc(64);
const next = e.ge_alloc(65552);
if (record === 0 || out === 0 || next === 0) throw new Error("ge_alloc failed");
const view = new DataView(e.memory.buffer);
for (let i = 0; i < 32; i += 4) view.setUint32(record + i, 0, true);
view.setUint32(record, 2, true); // ContextCreate
view.setUint32(record + 4, 7, true);
if (e.ge_handle(0, 0, out, 64) !== -14) throw new Error("ge_handle invented a record");
if (e.ge_next(next, 65552) !== -1) throw new Error("ge_next invented a record");
if (e.ge_submissions(record, 32) !== 0) throw new Error("ge_submissions refused a valid range");
if (e.ge_next(next, 65551) !== -14) throw new Error("ge_next accepted too little room");
if (e.ge_next(next, 65552) !== 0) throw new Error("ge_next found no record");
if (e.ge_handle(0, 0, out, 64) !== 32) throw new Error("ge_handle refused a valid record");
const done = new DataView(e.memory.buffer, out, 32);
if (done.getUint32(0, true) !== 2 || done.getUint32(4, true) !== 7 || done.getInt32(16, true) !== -19) {
  throw new Error("A renderer-less context create did not answer ContextLost/-ENODEV");
}
if (e.ge_handle(0, 0, 16, 64) !== -14) throw new Error("ge_handle accepted an unallocated output");
if (e.ge_handle(0, 0, out, 32) !== -14) throw new Error("ge_handle accepted room for one completion");
if (e.ge_flush() !== 0) throw new Error("ge_flush reported a device fault");
if (e.ge_pending() !== 0 || e.ge_poll(out, 32) !== 0) throw new Error("A control record left a completion to poll");
if (e.ge_poll(16, 32) !== -14) throw new Error("ge_poll accepted an unallocated output");
e.ge_free(record, 32);
e.ge_free(next, 65552);
e.ge_free(out, 64);
JS
mkdir -p local-binaries
cp "$SOURCE.opt" "$ARTIFACT"
printf '%s\n' "$KEY" > "$ARTIFACT.build-key"
