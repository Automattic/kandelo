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
KEY="$(cargo run -q -p xtask --target "$HOST" -- workspace-closure-sha --crates kandelo-gpu-executor,kgpu-stream,wasm-posix-shared --recipe crates/gpu-executor/build-wasm.sh)"
if [ "${1:-}" = --verify-fresh ]; then
    test -f "$ARTIFACT" && test -f "$ARTIFACT.build-key" && test "$(cat "$ARTIFACT.build-key")" = "$KEY"
    exit
fi
test "$#" = 0
# 2 MiB initial, 256 MiB maximum: room for a maximal record and stream plus
# per-context state, while bounding what one worker can reserve.
export RUSTFLAGS="-C target-feature=+bulk-memory -Zunstable-options -C panic=immediate-abort -C opt-level=z -C link-arg=--no-entry -C link-arg=--import-memory -C link-arg=--export-memory -C link-arg=--initial-memory=2097152 -C link-arg=--max-memory=268435456"
for name in ge_version ge_interface ge_alloc ge_free ge_submissions ge_next ge_handle ge_flush ge_poll ge_pending ge_vblank ge_clock ge_frame ge_timer ge_capture ge_replay_feed ge_replay_finish ge_replay_message; do
    RUSTFLAGS="$RUSTFLAGS -C link-arg=--export=$name"
done
cargo build --release -p kandelo-gpu-executor --bin kandelo-gpu-executor-module \
    --features standalone --target wasm32-unknown-unknown -Z build-std=core,alloc
SOURCE="target/wasm32-unknown-unknown/release/kandelo-gpu-executor-module.wasm"
# [RUNTIME-WORKAROUND: BINARYEN-133-CONSTRAINT-ANALYSIS] -Oz schedules
# Binaryen 133's constraint-analysis pass, which aborts on some LLVM 23 code
# and measured no worthwhile win; Kandelo skips it everywhere until a
# re-measured decision (docs/future-improvements.md) says otherwise.
wasm-opt -Oz --skip-pass=constraint-analysis --enable-bulk-memory "$SOURCE" -o "$SOURCE.opt"
node --input-type=module - "$SOURCE.opt" <<'JS'
import { readFileSync } from "node:fs";
const module = new WebAssembly.Module(readFileSync(process.argv[2]));
// The executor may reach the platform only through its declared backend.
const backend = {
  create_context: "function", destroy_context: "function", create_surface: "function",
  destroy_surface: "function", bind_surface: "function", viewport: "function",
  clear_color: "function", clear: "function", read_pixels: "function", is_lost: "function",
  scissor: "function", set_enabled: "function", color_mask: "function", depth_mask: "function",
  stencil_mask: "function", clear_depth: "function", clear_stencil: "function",
  get_parameter: "function", extension: "function", create_texture: "function", destroy_texture: "function",
  texture_image: "function", texture_sub_image: "function", texture_copy: "function",
  texture_copy_sub: "function", texture_blit_sub: "function", read_rgba8: "function",
  texture_sub_image_bytes: "function", texture_param: "function", generate_mipmap: "function",
  tex_image_3d: "function", tex_sub_image_3d: "function", tex_sub_image_3d_bytes: "function",
  depth_stencil_sub_image: "function",
  tex_copy_sub_3d: "function", tex_sub_image_from_buffer: "function", tex_storage: "function",
  texture_param_f: "function", create_sampler: "function", destroy_sampler: "function", sampler_param: "function",
  sampler_param_f: "function", sampler_bind: "function",
  create_buffer: "function", destroy_buffer: "function", buffer_data: "function", buffer_sub_data: "function",
  seed_buffer: "function", read_buffer: "function", read_guest: "function", create_program: "function",
  create_program_es3: "function", uniform_buffer: "function",
  destroy_program: "function", use_program: "function", uniform: "function", attrib_pointer: "function", attrib_enable: "function", attrib_current: "function", draw_state: "function", texture_bind: "function", texture_bind_black: "function", draw: "function", draw_indexed: "function",
  attrib_i_pointer: "function", attrib_current_i: "function", attrib_divisor: "function",
  draw_instanced: "function", draw_indexed_instanced: "function",
  feedback_range: "function", feedback_draw: "function", attrib_detach: "function",
  query_begin: "function", query_end: "function", query_result: "function", query_delete: "function",
  post_readback: "function",
  copy_buffer: "function", read_pixels_to_buffer: "function",
  create_renderbuffer: "function", destroy_renderbuffer: "function", renderbuffer_storage: "function",
  create_framebuffer: "function", destroy_framebuffer: "function", framebuffer_attach: "function",
  framebuffer_attach_layer: "function", framebuffer_buffers: "function", clear_buffer: "function",
  blit_framebuffer: "function", invalidate_framebuffer: "function", renderbuffer_storage_multisample: "function",
  bind_framebuffer: "function", fence_insert: "function", fence_status: "function", fence_delete: "function",
  get_error: "function", release_bindings: "function", run_checked: "function", diag: "function",
  bo_create: "function", bo_destroy: "function", surface_bo: "function", surface_color: "function",
  surface_resolve: "function",
  zero_bo: "function", texture_from_bo: "function", renderbuffer_from_bo: "function",
  image_create: "function", image_destroy: "function", texture_from_image: "function",
  renderbuffer_from_image: "function", texture_orphan: "function", texture_keep: "function",
  scanout_upload: "function", cursor_upload: "function", gamma_upload: "function", present: "function",
  capture_write: "function", capture_copy: "function", replay_backing: "function", replay_poke: "function",
};
const imports = WebAssembly.Module.imports(module);
const seen = new Set();
for (const { module: from, name, kind } of imports) {
  const ok = (from === "env" && name === "memory" && kind === "memory")
    || (from === "kgpu_backend" && backend[name] === kind);
  if (!ok) throw new Error(`Executor module imports ${from}.${name} (${kind}), outside its backend`);
  seen.add(`${from}.${name}`);
}
for (const name of ["env.memory", ...Object.keys(backend).map((n) => `kgpu_backend.${n}`)]) {
  if (!seen.has(name)) throw new Error(`Executor module does not import ${name}`);
}
const exportNames = WebAssembly.Module.exports(module).map((e) => e.name).sort();
const expected = ["ge_alloc", "ge_capture", "ge_clock", "ge_flush", "ge_frame", "ge_free", "ge_handle", "ge_interface", "ge_next", "ge_pending", "ge_poll", "ge_replay_feed", "ge_replay_finish", "ge_replay_message", "ge_submissions", "ge_timer", "ge_vblank", "ge_version", "memory"];
if (JSON.stringify(exportNames) !== JSON.stringify(expected)) {
  throw new Error(`Executor module exports ${exportNames.join(",")}, expected ${expected.join(",")}`);
}
// Smoke the crossing with a backend that has no renderer: a context create
// must come back ContextLost (2) with -ENODEV, per the null-renderer rule.
const memory = new WebAssembly.Memory({ initial: 32, maximum: 4096 });
const stub = Object.fromEntries(Object.keys(backend).map((n) => [n, () => 0]));
stub.create_context = () => -19;
const instance = new WebAssembly.Instance(module, { env: { memory }, kgpu_backend: stub });
const e = instance.exports;
if (e.ge_version() !== 2) throw new Error("Unexpected executor protocol version");
// The shell's interface version must be the one built here.
const shell = readFileSync("host/src/kgpu/gpu-worker.ts", "utf8").match(/^const GE_INTERFACE_VERSION = (\d+);$/m);
if (!shell || Number(shell[1]) !== e.ge_interface()) {
  throw new Error(`Executor interface ${e.ge_interface()} but host/src/kgpu/gpu-worker.ts expects ${shell?.[1]}`);
}
if (e.memory.buffer instanceof SharedArrayBuffer) throw new Error("Executor memory must be private");
// Protocol 2: a 32-byte header and a 32-byte completion.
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
