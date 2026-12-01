// Measures what the executor-to-renderer crossing costs in each browser
// engine: the real GPU executor module (crates/gpu-executor) handles one
// submission of 8,191 viewport-and-clear pairs (the most one stream may
// hold, KGPU_STREAM_MAX_RECORDS) against the real WebGL 2
// backend (host/src/kgpu/webgl2-backend.ts) on an OffscreenCanvas, making
// one `kgpu_backend` import call per command, and the spec reports the
// median time per backend call.
//
// WHY a browser spec: the decision it supports (one import per backend
// call; docs/measurements/2026-11-27-kgpu-crossing.md and the design doc's
// Backends section) is about the cost of a Wasm-to-JavaScript import call
// next to the WebGL work it carries, and only a browser engine has both.
// Re-run it before revisiting that decision, for example when the command
// set grows or a backend moves off WebGL 2.
//
// The executor runs on the page's thread rather than in a GPU worker: the
// crossing and the WebGL calls cost the same on either thread, and the bench
// must not include ring or doorbell transport, which is not being measured.
// A setup submission first creates and binds the context's 4x4 surface.
// Each repetition hands the executor the same record and stream, already in
// executor memory, so only `ge_handle` is timed; a read of the surface after
// each repetition (outside the timed window) drains queued GPU work and
// proves the clears happened. A submit's `Retired` comes from its batch's
// fence (kernel-executor protocol 2), so each repetition then flushes and
// polls, in later tasks, until it arrives, also outside the timed window.
//
// Run: npx playwright test test/kgpu-crossing-bench.spec.ts --project=<engine>
import { test, expect } from '../playwright-test';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { resolveBinary } from '../../../host/src/binary-resolver';
import { assertFreshGpuExecutor } from '../../../host/test/support/kgpu-executor-fresh';

const root = resolve(import.meta.dirname, '../../..');

/** crates/kgpu-stream KGPU_STREAM_VERSION, which every hand-made stream
 * here carries; the executor refuses any other. Read from the header
 * `cargo xtask dump-abi` derives from the crate, so a version bump cannot
 * leave the benchmarks stale. Passed into the page. */
const STREAM_HEADER = readFileSync(join(root, 'crates/kgpu-stream/include/kandelo/kgpu_stream.h'), 'utf8');
const headerConstant = (name: string) => {
    const found = new RegExp(`#define ${name} \\((0x[0-9a-f]+)u\\)`).exec(STREAM_HEADER);
    if (!found) throw new Error(`kgpu_stream.h names no ${name}`);
    return Number(found[1]);
};
const STREAM_VERSION = headerConstant('KGPU_STREAM_VERSION');
/** Viewport-and-clear pairs per timed stream: as many as one stream may
 * hold after its ClearColor. Since stream version 20 the executor refuses
 * a stream of more than KGPU_STREAM_MAX_RECORDS records (EPROTO, naming
 * the cause); the former 10,000 pairs (20,001 records) exceeded it. */
const PAIRS = Math.floor((headerConstant('KGPU_STREAM_MAX_RECORDS') - 1) / 2);
const WARMUP = 3;
const REPEATS = 20;
let out: string;

test.beforeAll(() => {
    // The executor this spec serves must be the one this tree builds
    // (Task 3 review M8), not a stale copy of the same interface.
    assertFreshGpuExecutor(root);
    mkdirSync(join(root, '.scratch'), { recursive: true });
    out = mkdtempSync(join(root, '.scratch/kgpu-crossing-'));
    writeFileSync(join(out, 'executor.wasm'), readFileSync(resolveBinary('kandelo_gpu_executor32.wasm')));
    writeFileSync(join(out, 'index.html'), '<!doctype html><title>kgpu crossing bench</title>');
});
test.afterAll(() => { if (out) rmSync(out, { recursive: true, force: true }); });

test('kgpu executor crossing cost per backend call @slow', async ({ page }, info) => {
    test.setTimeout(180000);
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await page.goto(`/@fs${out}/index.html`);
    const result = await page.evaluate(async ({ root, out, PAIRS, WARMUP, REPEATS, STREAM_VERSION }) => {
        const abi = await import(`/@fs${root}/host/src/generated/abi.ts`);
        const { createOffscreenWebgl2, createWebgl2Backend } = await import(`/@fs${root}/host/src/kgpu/webgl2-backend.ts`);
        const { GPU_EXECUTOR_INITIAL_PAGES, GPU_EXECUTOR_MAX_PAGES } = await import(`/@fs${root}/host/src/kgpu/protocol.ts`);
        const { SHELL_INTERFACE_VERSION } = await import(`/@fs${root}/host/src/kgpu/gpu-worker.ts`);
        const F = abi.KGPU_RECORD_FIELDS;
        const CONTEXT = 1;

        // The command stream, in the crates/kgpu-stream wire format. The
        // executor validates every byte, so a format slip fails the
        // completion check below instead of timing a refusal.
        const stream = new Uint8Array(16 + 24 + PAIRS * (24 + 12));
        const s = new DataView(stream.buffer);
        let at = 16;
        const record = (op: number, payload: number) => {
            s.setUint16(at, op, true); s.setUint16(at + 2, 0, true); s.setUint32(at + 4, payload, true);
            at += 8;
        };
        record(2, 16);
        [0.2, 0.4, 0.6, 1.0].forEach((v, i) => s.setFloat32(at + i * 4, v, true));
        at += 16;
        for (let i = 0; i < PAIRS; i++) {
            record(1, 16);
            [0, 0, 4, 4].forEach((v, j) => s.setInt32(at + j * 4, v, true));
            at += 16;
            record(3, 4);
            s.setUint32(at, 0x4000, true);
            at += 4;
        }
        const header = (view: DataView, end: number) => {
            view.setUint32(0, 0x5547_4b4b, true);
            view.setUint16(4, STREAM_VERSION, true);
            view.setUint32(8, CONTEXT, true);
            view.setUint32(12, end - 16, true);
        };
        header(s, at);
        const calls = 1 + 2 * PAIRS;

        // Setup: SurfaceCreate(1, 4, 4, no depth or stencil) and
        // SurfaceBind(1), since a new context holds no surface.
        const setup = new Uint8Array(16 + 8 + 16 + 8 + 4);
        const sv = new DataView(setup.buffer);
        sv.setUint16(16, 5, true); sv.setUint32(20, 16, true);
        [1, 4, 4].forEach((v, i) => sv.setUint32(24 + i * 4, v, true));
        sv.setUint16(40, 7, true); sv.setUint32(44, 4, true);
        sv.setUint32(48, 1, true);
        header(sv, setup.byteLength);

        const create = new Uint8Array(abi.KGPU_SUBMISSION_HEADER_SIZE);
        const c = new DataView(create.buffer);
        c.setUint32(F.submission.kind, abi.KGPU_SUBMISSION_CONTEXT_CREATE, true);
        c.setUint32(F.submission.context, CONTEXT, true);
        c.setBigUint64(F.submission.seqno, 1n, true);
        const submit = new Uint8Array(abi.KGPU_SUBMISSION_HEADER_SIZE + abi.KGPU_EXTENT_SIZE);
        const u = new DataView(submit.buffer);
        u.setUint32(F.submission.kind, abi.KGPU_SUBMISSION_SUBMIT, true);
        u.setUint32(F.submission.context, CONTEXT, true);
        u.setBigUint64(F.submission.seqno, 3n, true);
        u.setUint32(F.submission.streamExtentCount, 1, true);
        u.setUint32(abi.KGPU_SUBMISSION_HEADER_SIZE + F.extent.len, stream.byteLength, true);
        const setupSubmit = submit.slice();
        const su = new DataView(setupSubmit.buffer);
        su.setBigUint64(F.submission.seqno, 2n, true);
        su.setUint32(abi.KGPU_SUBMISSION_HEADER_SIZE + F.extent.len, setup.byteLength, true);

        const expectedPixels = Array.from({ length: 16 }, () => '51,102,153,255').join();
        // Instantiates the executor over its own renderer and returns one
        // timed repetition.
        const instantiate = async (file: string) => {
            const bytes = await fetch(`/@fs${out}/${file}`).then(response => response.arrayBuffer());
            const rendered = createOffscreenWebgl2();
            if (!rendered) throw new Error('no WebGL 2 on OffscreenCanvas');
            const backend = createWebgl2Backend(rendered);
            const memory = new WebAssembly.Memory({ initial: GPU_EXECUTOR_INITIAL_PAGES, maximum: GPU_EXECUTOR_MAX_PAGES });
            const diags: string[] = [];
            const { instance } = await WebAssembly.instantiate(bytes, {
                env: { memory },
                kgpu_backend: {
                    create_context: (ctx: number) => backend.createContext(ctx >>> 0),
                    destroy_context: (ctx: number) => backend.destroyContext(ctx >>> 0),
                    create_surface: (ctx: number, sf: number, w: number, h: number, d: number, st: number, rgb: number) =>
                        backend.createSurface(ctx >>> 0, sf >>> 0, w >>> 0, h >>> 0, d >>> 0, st >>> 0, rgb !== 0),
                    destroy_surface: (ctx: number, sf: number) => backend.destroySurface(ctx >>> 0, sf >>> 0),
                    bind_surface: (ctx: number, sf: number) => backend.bindSurface(ctx >>> 0, sf >>> 0),
                    viewport: (ctx: number, x: number, y: number, w: number, h: number) => backend.viewport(ctx >>> 0, x, y, w, h),
                    clear_color: (ctx: number, r: number, g: number, b: number, a: number) => backend.clearColor(ctx >>> 0, r, g, b, a),
                    scissor: (ctx: number, x: number, y: number, w: number, h: number) => backend.scissor(ctx >>> 0, x, y, w, h),
                    set_enabled: (ctx: number, cap: number, on: number) => backend.setEnabled(ctx >>> 0, cap >>> 0, on >>> 0),
                    color_mask: (ctx: number, r: number, g: number, b: number, a: number) =>
                        backend.colorMask(ctx >>> 0, r >>> 0, g >>> 0, b >>> 0, a >>> 0),
                    depth_mask: (ctx: number, on: number) => backend.depthMask(ctx >>> 0, on >>> 0),
                    stencil_mask: (ctx: number, front: number, back: number) => backend.stencilMask(ctx >>> 0, front >>> 0, back >>> 0),
                    clear_depth: (ctx: number, depth: number) => backend.clearDepth(ctx >>> 0, depth),
                    clear_stencil: (ctx: number, stencil: number) => backend.clearStencil(ctx >>> 0, stencil),
                    get_parameter: (pname: number, index: number) => backend.getParameter(pname >>> 0, index >>> 0),
                    clear: (ctx: number, mask: number) => backend.clear(ctx >>> 0, mask >>> 0),
                    read_pixels: () => -abi.ERRNO.EINVAL,
                    // Executor interface 12: required renderer extensions
                    // (`REQUIRED_EXTENSIONS`) are enabled by name.
                    extension: (ptr: number, len: number) =>
                        backend.extension(new TextDecoder().decode(new Uint8Array(memory.buffer, ptr >>> 0, len >>> 0).slice())) ? 1 : 0,
                    // The benchmark's streams use no textures.
                    create_texture: () => -abi.ERRNO.EINVAL,
                    destroy_texture: () => {},
                    texture_image: () => -abi.ERRNO.EINVAL,
                    texture_sub_image: () => -abi.ERRNO.EINVAL,
                    texture_copy: () => -abi.ERRNO.EINVAL,
                    texture_copy_sub: () => -abi.ERRNO.EINVAL,
                    texture_blit_sub: () => -abi.ERRNO.EINVAL,
                    read_rgba8: () => -abi.ERRNO.EINVAL,
                    texture_sub_image_bytes: () => -abi.ERRNO.EINVAL,
                    texture_param: () => -abi.ERRNO.EINVAL,
                    generate_mipmap: () => -abi.ERRNO.EINVAL,
                    // Nor buffers.
                    create_buffer: () => -abi.ERRNO.EINVAL,
                    destroy_buffer: () => {},
                    buffer_data: () => -abi.ERRNO.EINVAL,
                    buffer_sub_data: () => -abi.ERRNO.EINVAL,
                    seed_buffer: () => -abi.ERRNO.EINVAL,
                    read_buffer: () => -abi.ERRNO.EINVAL,
                    read_guest: () => -abi.ERRNO.EINVAL,
                    // Nor programs.
                    create_program: () => -abi.ERRNO.EINVAL,
                    destroy_program: () => {},
                    use_program: () => {},
                    uniform: () => 0,
                    // Nor vertex arrays.
                    attrib_pointer: () => -abi.ERRNO.EINVAL,
                    attrib_enable: () => {},
                    attrib_current: () => {},
                    // Nor draws.
                    draw_state: () => {},
                    texture_bind: () => {},
                    draw: () => -abi.ERRNO.EINVAL,
                    draw_indexed: () => -abi.ERRNO.EINVAL,
                    // Nor renderbuffers or framebuffer objects.
                    create_renderbuffer: () => -abi.ERRNO.EINVAL,
                    destroy_renderbuffer: () => {},
                    renderbuffer_storage: () => -abi.ERRNO.EINVAL,
                    create_framebuffer: () => -abi.ERRNO.EINVAL,
                    destroy_framebuffer: () => {},
                    framebuffer_attach: () => -abi.ERRNO.EINVAL,
                    bind_framebuffer: () => {},
                    is_lost: () => (backend.isLost() ? 1 : 0),
                    fence_insert: () => backend.fenceInsert(),
                    fence_status: (fence: number) => backend.fenceStatus(fence >>> 0),
                    fence_delete: (fence: number) => backend.fenceDelete(fence >>> 0),
                    get_error: () => backend.getError(),
                    release_bindings: () => backend.releaseBindings(),
                    run_checked: () => {},
                    // Nor GPU buffer objects.
                    bo_create: () => -abi.ERRNO.EINVAL,
                    bo_destroy: () => {},
                    surface_bo: () => -abi.ERRNO.EINVAL,
                    surface_color: () => -abi.ERRNO.EINVAL,
                    zero_bo: () => 0,
                    texture_from_bo: () => -abi.ERRNO.EINVAL,
                    renderbuffer_from_bo: () => -abi.ERRNO.EINVAL,
                    // Nor EGLImages of GL objects (stream version 19).
                    image_create: () => -abi.ERRNO.EINVAL,
                    image_destroy: () => {},
                    texture_from_image: () => -abi.ERRNO.EINVAL,
                    renderbuffer_from_image: () => -abi.ERRNO.EINVAL,
                    texture_orphan: () => -abi.ERRNO.EINVAL,
                    texture_keep: () => -abi.ERRNO.EINVAL,
                    // Nor a display (slice 5 Task 8b).
                    scanout_upload: () => -abi.ERRNO.EINVAL,
                    cursor_upload: () => -abi.ERRNO.EINVAL,
                    gamma_upload: () => -abi.ERRNO.EINVAL,
                    present: () => -abi.ERRNO.EINVAL,
                    // The executor's own diagnostics name a refused call.
                    diag: (ptr: number, len: number) => {
                        diags.push(new TextDecoder().decode(new Uint8Array(memory.buffer, ptr >>> 0, len >>> 0).slice()));
                    },
                },
            });
            const e = instance.exports as unknown as {
                ge_interface?(): number;
                ge_alloc(len: number): number;
                ge_handle(record: number, recordLen: number, stream: number, streamLen: number, out: number,
                    cap: number): number;
                ge_flush(): number;
                ge_poll(out: number, cap: number): number;
            };
            // No shell attaches this executor, so it checks the interface
            // itself: a stale build of the same protocol fails here.
            const shellInterface = e.ge_interface?.() ?? 'none';
            if (shellInterface !== SHELL_INTERFACE_VERSION) {
                throw new Error(`executor has shell interface ${shellInterface}, expected ${SHELL_INTERFACE_VERSION}: a stale executor`);
            }
            const place = (data: Uint8Array) => {
                const ptr = e.ge_alloc(data.byteLength);
                new Uint8Array(memory.buffer, ptr, data.byteLength).set(data);
                return ptr;
            };
            const createPtr = place(create), submitPtr = place(submit), streamPtr = place(stream);
            const setupSubmitPtr = place(setupSubmit), setupPtr = place(setup);
            // ge_handle writes up to two completions.
            const outPtr = e.ge_alloc(2 * abi.KGPU_COMPLETION_SIZE);
            const check = (expected: number) => {
                const done = new DataView(memory.buffer, outPtr, abi.KGPU_COMPLETION_SIZE);
                const kind = done.getUint32(F.completion.kind, true), status = done.getInt32(F.completion.status, true);
                if (kind !== expected || status !== 0) {
                    throw new Error(`completion kind ${kind} (expected ${expected}) status ${status}: ${diags.join('; ')}`);
                }
            };
            // A control record answers at once; a submit that ran answers
            // nothing until its fence signals.
            const handle = (ptr: number, len: number, streamLen: number, expected: number, from = streamPtr) => {
                const written = e.ge_handle(ptr, len, from, streamLen, outPtr, 2 * abi.KGPU_COMPLETION_SIZE);
                if (expected === abi.KGPU_COMPLETION_RETIRED && written === 0) return;
                if (written !== abi.KGPU_COMPLETION_SIZE) throw new Error(`ge_handle answered ${written}`);
                check(expected);
            };
            const retired = async () => {
                e.ge_flush();
                while (e.ge_poll(outPtr, abi.KGPU_COMPLETION_SIZE) === 0) await new Promise(resolve => setTimeout(resolve, 1));
                check(abi.KGPU_COMPLETION_RETIRED);
            };
            handle(createPtr, create.byteLength, 0, abi.KGPU_COMPLETION_CONTEXT_READY);
            handle(setupSubmitPtr, setupSubmit.byteLength, setup.byteLength, abi.KGPU_COMPLETION_RETIRED, setupPtr);
            await retired();
            const pixels = new Uint8Array(4 * 4 * 4);
            return async () => {
                const start = performance.now();
                handle(submitPtr, submit.byteLength, stream.byteLength, abi.KGPU_COMPLETION_RETIRED);
                const elapsed = performance.now() - start;
                pixels.fill(0);
                if (backend.readPixels(CONTEXT, 0, 0, 4, 4, pixels) !== 0) throw new Error('readback failed');
                if (pixels.join() !== expectedPixels) throw new Error(`surface not cleared: ${pixels.slice(0, 4).join()}`);
                await retired();
                return elapsed;
            };
        };
        const run = await instantiate('executor.wasm');
        const samples: number[] = [];
        for (let i = 0; i < WARMUP + REPEATS; i++) {
            const elapsed = await run();
            if (i >= WARMUP) samples.push(elapsed);
        }
        const ns = (ms: number) => Math.round(ms * 1e6 / calls);
        const sorted = [...samples].sort((a, b) => a - b);
        const median = (sorted[(sorted.length - 1) >> 1]! + sorted[sorted.length >> 1]!) / 2;
        return {
            userAgent: navigator.userAgent,
            crossOriginIsolated,
            calls,
            medianNsPerCall: ns(median),
            minNsPerCall: ns(sorted[0]!),
            maxNsPerCall: ns(sorted[sorted.length - 1]!),
            samplesMs: samples.map(v => Number(v.toFixed(3))),
        };
    }, { root, out, PAIRS, WARMUP, REPEATS, STREAM_VERSION });
    const report = { engine: info.project.name, ...result };
    writeFileSync(info.outputPath('crossing.json'), JSON.stringify(report, null, 2) + '\n');
    console.log(`kgpu-crossing ${JSON.stringify(report)}`);
    expect(result.samplesMs).toHaveLength(REPEATS);
    expect(pageErrors).toEqual([]);
});

// The draw-heavy variant (slice 4b Task 7): many small draws, each after a
// uniform change, the shape a sprite or tile renderer submits. Each
// repetition hands the executor one stream of DRAWS pairs of UniformData
// (a vec4 color) and Draw (one triangle over the 4x4 surface), so each pair
// is two backend calls. It runs through the GPU worker's own import table
// (`GpuShell` in host/src/kgpu/gpu-worker.ts), with the copies its uniform
// and draw-state imports make, over a group memory that holds the vertex
// data, the GLSL ES 3.00 sources and the interface table.
//
// Six variants run in one page, each with its own executor instance and
// WebGL context, interleaved repetition by repetition so drift affects all
// alike: uniform+draw pairs and draws alone, each with the renderer's
// `getError` as WebGL answers it and replaced by one that answers NO_ERROR
// without asking the GPU, and the pairs split into SWITCH_RUNS submits
// alternating between two contexts (`switching`), with and without the
// release of every binding at each run's end (review C1). Since slice 5
// Task 3 the executor drains `getError` once per context run (ruling G4),
// so the stubbed variants show what the remaining checks cost, and the
// switching ones what a context switch costs
// (docs/measurements/2026-11-30-kgpu-run-check.md). The fixed-function key
// each draw builds and compares (`fixedWords`, `fixedChanged` in
// webgl2-backend.ts) is timed alone: the same 14 words, the 31-word
// `encodeDrawState` and a 45-word comparison, a million times.
//
// Each variant reports the submits and the `ge_flush` that ends their
// runs with the check, and that plus the 4x4 readback that follows
// (`…Drained`). A renderer that runs WebGL in another process (Chromium's
// GPU process) does the draws' work there: a synchronous `getError` waits
// for it, while without one it is left queued until the readback. Only the
// drained figure compares the two fairly.
const DRAWS = 5_000;
/** The switching variant's submits per repetition (DRAWS / SWITCH_RUNS
 * pairs each). */
const SWITCH_RUNS = 50;

test('kgpu executor cost per draw with uniform changes @slow', async ({ page }, info) => {
    test.setTimeout(300000);
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await page.goto(`/@fs${out}/index.html`);
    const result = await page.evaluate(async ({ root, out, DRAWS, WARMUP, REPEATS, SWITCH_RUNS, STREAM_VERSION }) => {
        const abi = await import(`/@fs${root}/host/src/generated/abi.ts`);
        const { createOffscreenWebgl2, createWebgl2Backend } = await import(`/@fs${root}/host/src/kgpu/webgl2-backend.ts`);
        const { GpuShell } = await import(`/@fs${root}/host/src/kgpu/gpu-worker.ts`);
        const { ByteRing } = await import(`/@fs${root}/host/src/device-worker/ring.ts`);
        const { encodeDrawState, INITIAL_DRAW_STATE } = await import(`/@fs${root}/host/src/kgpu/backend.ts`);
        const { GPU_EXECUTOR_INITIAL_PAGES, GPU_EXECUTOR_MAX_PAGES } = await import(`/@fs${root}/host/src/kgpu/protocol.ts`);
        const F = abi.KGPU_RECORD_FIELDS;
        const CONTEXT = 1;
        const FLOAT_VEC4 = 0x8b52, INLINE = 0xffff_ffff, MAX_INLINE = 16;
        const TRIANGLES = 4, FLOAT = 0x1406, ARRAY_BUFFER = 0x8892, STATIC_DRAW = 0x88e4;

        // Stream records in the crates/kgpu-stream wire format, every
        // payload a list of words. The executor validates every byte.
        const streamOf = (records: [number, number[]][], context = CONTEXT) => {
            const size = 16 + records.reduce((n, [, w]) => n + 8 + 4 * w.length, 0);
            const bytes = new Uint8Array(size);
            const v = new DataView(bytes.buffer);
            let at = 16;
            for (const [op, words] of records) {
                v.setUint16(at, op, true); v.setUint16(at + 2, 0, true); v.setUint32(at + 4, 4 * words.length, true);
                at += 8;
                for (const word of words) { v.setUint32(at, word >>> 0, true); at += 4; }
            }
            v.setUint32(0, 0x5547_4b4b, true);
            v.setUint16(4, STREAM_VERSION, true);
            v.setUint32(8, context, true);
            v.setUint32(12, size - 16, true);
            return bytes;
        };
        const bits = (x: number) => new Uint32Array(new Float32Array([x]).buffer)[0]!;
        const color = (rgba: number[]) => {
            const data = new Array(MAX_INLINE).fill(0);
            rgba.forEach((x, i) => { data[i] = bits(x); });
            return [1, 0, 1, FLOAT_VEC4, INLINE, ...data, 0]; // src_offset 0 (stream version 20)
        };

        // The group memory: what the guest's buffer table entries name.
        const vertices = new Float32Array([-1, -1, 3, -1, -1, 3]);
        const vertex = '#version 300 es\nin vec2 a_pos;\nvoid main() { gl_Position = vec4(a_pos, 0.0, 1.0); }\n';
        const fragment = '#version 300 es\nprecision mediump float;\nuniform vec4 u_color;\nout vec4 o;\n'
            + 'void main() { o = u_color; }\n';
        // Interface: attribute 0 "a_pos"; uniform location 0 "u_color" vec4.
        const iface = new Uint8Array(8 + 12 + 6 + 8);
        const iv = new DataView(iface.buffer);
        iv.setUint32(0, 0, true); iv.setUint32(4, 20, true);
        iv.setUint32(8, 0, true); iv.setUint32(12, 26, true); iv.setUint32(16, FLOAT_VEC4, true);
        iface.set(new TextEncoder().encode('a_pos\0u_color\0'), 20);
        const entries = [new Uint8Array(vertices.buffer), new TextEncoder().encode(vertex),
            new TextEncoder().encode(fragment), iface];

        const setupRecords: [number, number[]][] = [
            [5, [1, 4, 4, 0]], // SurfaceCreate(1, 4x4, no depth or stencil)
            [7, [1]], // SurfaceBind
            [1, [0, 0, 4, 4]], // Viewport
            [17, [1]], // BufferCreate
            [19, [1, vertices.byteLength, STATIC_DRAW, 0, ARRAY_BUFFER, 0]], // BufferData from entry 0 at offset 0
            [32, [1, 1, 2, 3, 1, 1]], // ProgramCreate(1; entries 1, 2, 3; 1 attribute, 1 uniform)
            [28, [0, 1, 2, FLOAT, 0, 0, 0]], // AttribPointer(0 <- buffer 1, vec2 float)
            [29, [0, 1]], // AttribEnable
            [34, [1]], // ProgramUse
        ];
        const A = [1, 0, 0, 1], B = [0.2, 0.4, 0.6, 1];
        const pairs: [number, number[]][] = [];
        const alone: [number, number[]][] = [];
        for (let i = 0; i < DRAWS; i++) {
            pairs.push([35, color(i % 2 ? B : A)], [38, [TRIANGLES, 0, 3]]);
            alone.push([38, [TRIANGLES, 0, 3]]);
        }
        // Draws alone keep the last color the setup gives them.
        const aloneSetup = streamOf([[35, color(B)]]);
        const streams = { pairs: streamOf(pairs), alone: streamOf(alone) };
        // The switching variant: the same pairs as SWITCH_RUNS submits,
        // alternating between two contexts, so every submit is a context
        // run that ends with a check and a release of every binding.
        const perRun = (DRAWS / SWITCH_RUNS) * 2;
        const switching = [1, 2].map(c => streamOf(pairs.slice(0, perRun), c));
        const expectedPixels = Array.from({ length: 16 }, () => '51,102,153,255').join();

        /** A submit of `buffers` (READ memory entries), then one BO entry
         * per `bos` item, an access and a BO (stream version 17). */
        const submission = (seqno: bigint, streamLen: number, buffers: Uint8Array[], groupAt: number[], context = CONTEXT,
            bos: [number, number][] = []) => {
            const size = abi.KGPU_SUBMISSION_HEADER_SIZE + abi.KGPU_EXTENT_SIZE
                + buffers.length * (abi.KGPU_BUFFER_HEADER_SIZE + abi.KGPU_EXTENT_SIZE)
                + bos.length * abi.KGPU_BUFFER_HEADER_SIZE;
            const r = new Uint8Array(size);
            const v = new DataView(r.buffer);
            v.setUint32(F.submission.kind, abi.KGPU_SUBMISSION_SUBMIT, true);
            v.setUint32(F.submission.context, context, true);
            v.setBigUint64(F.submission.seqno, seqno, true);
            v.setUint32(F.submission.streamExtentCount, 1, true);
            v.setUint32(F.submission.bufferCount, buffers.length + bos.length, true);
            v.setUint32(abi.KGPU_SUBMISSION_HEADER_SIZE + F.extent.len, streamLen, true);
            let at = abi.KGPU_SUBMISSION_HEADER_SIZE + abi.KGPU_EXTENT_SIZE;
            buffers.forEach((b, i) => {
                v.setUint32(at + F.buffer.access, abi.KGPU_ACCESS_READ, true);
                v.setUint32(at + F.buffer.extentCount, 1, true);
                at += abi.KGPU_BUFFER_HEADER_SIZE;
                v.setBigUint64(at + F.extent.offset, BigInt(groupAt[i]!), true);
                v.setUint32(at + F.extent.len, b.byteLength, true);
                at += abi.KGPU_EXTENT_SIZE;
            });
            for (const [access, bo] of bos) {
                v.setUint32(at + F.buffer.access, access | abi.KGPU_ACCESS_BO, true);
                v.setUint32(at + F.buffer.bo, bo, true);
                at += abi.KGPU_BUFFER_HEADER_SIZE;
            }
            return r;
        };
        /** The device's BoCreate of a 4x4 ARGB8888 BO. */
        const boCreateOf = (bo: number) => {
            const r = new Uint8Array(abi.KGPU_SUBMISSION_HEADER_SIZE + 16);
            const v = new DataView(r.buffer);
            v.setUint32(F.submission.kind, abi.KGPU_SUBMISSION_BO_CREATE, true);
            v.setUint32(F.submission.payloadLen, 16, true);
            [bo, 4, 4, 0x3432_5241].forEach((x, i) => v.setUint32(abi.KGPU_SUBMISSION_HEADER_SIZE + 4 * i, x, true));
            return r;
        };
        // The listed-BO variant (slice 5 Task 7): the pairs drawn into a
        // window surface whose color is BO 2 (anchor BO 1), every submit
        // listing both, as a GBM or Wayland client's frames are. Zero on
        // fault records the frame once per stream, at planning, so its
        // draws should cost what the pairs' do.
        const BO_LISTING: [number, number][] = [[abi.KGPU_ACCESS_READ, 1], [abi.KGPU_ACCESS_WRITE, 2]];
        const boSetupRecords: [number, number[]][] = [
            [40, [1, 4, 0]], // SurfaceBo(1, anchor = entry 4, no depth or stencil)
            [41, [1, 5]], // SurfaceColor(1, entry 5)
            ...setupRecords.slice(1),
        ];
        const createOf = (context: number) => {
            const create = new Uint8Array(abi.KGPU_SUBMISSION_HEADER_SIZE);
            const cv = new DataView(create.buffer);
            cv.setUint32(F.submission.kind, abi.KGPU_SUBMISSION_CONTEXT_CREATE, true);
            cv.setUint32(F.submission.context, context, true);
            cv.setBigUint64(F.submission.seqno, 1n, true);
            return create;
        };

        const bytes = await fetch(`/@fs${out}/executor.wasm`).then(response => response.arrayBuffer());
        // One executor and renderer per variant, with one context (two for
        // `switching`). `stubGetError` replaces the renderer's getError for
        // this variant only; `noRelease` makes its executor's release of
        // every binding at a run's end do nothing (review C1's null-bind).
        const instantiate = async (kind: 'pairs' | 'alone' | 'switching' | 'pairsListedBo', stubGetError: boolean,
            noRelease = false) => {
            const rendered = createOffscreenWebgl2();
            if (!rendered) throw new Error('no WebGL 2 on OffscreenCanvas');
            const backend = createWebgl2Backend(rendered);
            if (stubGetError) (rendered.gl as unknown as { getError: () => number }).getError = () => 0;
            const groupMemory = new WebAssembly.Memory({ initial: 1, maximum: 1 });
            const group = new Uint8Array(groupMemory.buffer);
            const groupAt: number[] = [];
            let free = 0;
            for (const e of entries) { groupAt.push(free); group.set(e, free); free += (e.byteLength + 15) & ~15; }
            const memory = new WebAssembly.Memory({ initial: GPU_EXECUTOR_INITIAL_PAGES, maximum: GPU_EXECUTOR_MAX_PAGES });
            const init = {
                type: 'kandelo.kgpu.worker-init.v1', groupMemory, renderer: 'webgl2',
                submissions: ByteRing.create().buffer, completions: ByteRing.create().buffer,
                port: new MessageChannel().port1,
            };
            const shell = new GpuShell(init as never, backend, memory, (error: unknown) => { throw error; });
            const imports = shell.imports();
            if (noRelease) imports.release_bindings = () => {};
            const { instance } = await WebAssembly.instantiate(bytes, { env: { memory }, kgpu_backend: imports });
            shell.attach(instance.exports as never);
            const e = instance.exports as unknown as {
                ge_alloc(len: number): number;
                ge_handle(record: number, recordLen: number, stream: number, streamLen: number, out: number,
                    cap: number): number;
                ge_flush(): number;
                ge_poll(out: number, cap: number): number;
            };
            const place = (data: Uint8Array) => {
                const ptr = e.ge_alloc(data.byteLength);
                new Uint8Array(memory.buffer, ptr, data.byteLength).set(data);
                return [ptr, data.byteLength] as const;
            };
            // ge_handle writes up to two completions.
            const outPtr = e.ge_alloc(2 * abi.KGPU_COMPLETION_SIZE);
            const check = (expected: number) => {
                const done = new DataView(memory.buffer, outPtr, abi.KGPU_COMPLETION_SIZE);
                const k = done.getUint32(F.completion.kind, true), status = done.getInt32(F.completion.status, true);
                if (k !== expected || status !== 0) throw new Error(`${kind}: completion kind ${k} status ${status}`);
            };
            // A submit that ran answers nothing until its fence signals.
            const handle = ([rp, rl]: readonly [number, number], [sp, sl]: readonly [number, number], expected: number) => {
                const written = e.ge_handle(rp, rl, sp, sl, outPtr, 2 * abi.KGPU_COMPLETION_SIZE);
                if (expected === abi.KGPU_COMPLETION_RETIRED && written === 0) return;
                if (written !== abi.KGPU_COMPLETION_SIZE) throw new Error(`${kind}: ge_handle answered ${written}`);
                check(expected);
            };
            const retired = async () => {
                e.ge_flush();
                while (e.ge_poll(outPtr, abi.KGPU_COMPLETION_SIZE) === 0) await new Promise(resolve => setTimeout(resolve, 1));
                check(abi.KGPU_COMPLETION_RETIRED);
            };
            const none = [0, 0] as const;
            const contexts = kind === 'switching' ? [1, 2] : [CONTEXT];
            const listing = kind === 'pairsListedBo' ? BO_LISTING : [];
            if (kind === 'pairsListedBo') {
                for (const bo of [1, 2]) handle(place(boCreateOf(bo)), none, abi.KGPU_COMPLETION_RETIRED);
            }
            for (const context of contexts) {
                handle(place(createOf(context)), none, abi.KGPU_COMPLETION_CONTEXT_READY);
                const own = streamOf(kind === 'pairsListedBo' ? boSetupRecords : setupRecords, context);
                handle(place(submission(2n, own.byteLength, entries, groupAt, context, listing)), place(own),
                    abi.KGPU_COMPLETION_RETIRED);
                await retired();
            }
            if (kind === 'alone') {
                handle(place(submission(3n, aloneSetup.byteLength, [], [])), place(aloneSetup), abi.KGPU_COMPLETION_RETIRED);
                await retired();
            }
            // Each timed submit: [record, stream].
            const timed = kind === 'switching'
                ? Array.from({ length: SWITCH_RUNS }, (_, k) => {
                    const c = k % 2;
                    return [place(submission(4n, switching[c]!.byteLength, [], [], c + 1)), place(switching[c]!)] as const;
                })
                : kind === 'pairsListedBo'
                    ? [[place(submission(4n, streams.pairs.byteLength, [], [], CONTEXT, listing)), place(streams.pairs)] as const]
                    : [[place(submission(4n, streams[kind].byteLength, [], [])), place(streams[kind])] as const];
            const pixels = new Uint8Array(4 * 4 * 4);
            // [the submits and the flush that ends their runs with the
            // error check, then that and the readback that drains them]
            return async (): Promise<[number, number]> => {
                pixels.fill(0);
                const start = performance.now();
                for (const [record, stream] of timed) handle(record, stream, abi.KGPU_COMPLETION_RETIRED);
                if (e.ge_flush() !== 0) throw new Error(`${kind}: device fault`);
                const handled = performance.now();
                const read = backend.readPixels(CONTEXT, 0, 0, 4, 4, pixels);
                const drained = performance.now();
                if (read !== 0) throw new Error('readback failed');
                if (pixels.join() !== expectedPixels) throw new Error(`${kind}: surface not drawn: ${pixels.slice(0, 4).join()}`);
                await retired();
                return [handled - start, drained - start];
            };
        };
        const variants = {
            pairs: await instantiate('pairs', false),
            pairsNoGetError: await instantiate('pairs', true),
            alone: await instantiate('alone', false),
            aloneNoGetError: await instantiate('alone', true),
            switching: await instantiate('switching', false),
            switchingNoRelease: await instantiate('switching', false, true),
            pairsListedBo: await instantiate('pairsListedBo', false),
        };
        const samples: Record<string, number[]> = {};
        for (const name of Object.keys(variants)) samples[name] = [], samples[`${name}Drained`] = [];
        for (let i = 0; i < WARMUP + REPEATS; i++) {
            for (const [name, run] of Object.entries(variants)) {
                const [handled, drained] = await run();
                if (i >= WARMUP) samples[name]!.push(handled), samples[`${name}Drained`]!.push(drained);
            }
        }
        const stats = (ms: number[], per: number) => {
            const sorted = [...ms].sort((a, b) => a - b);
            const median = (sorted[(sorted.length - 1) >> 1]! + sorted[sorted.length >> 1]!) / 2;
            const ns = (x: number) => Math.round(x * 1e6 / per);
            return { median: ns(median), min: ns(sorted[0]!), max: ns(sorted[sorted.length - 1]!),
                samplesMs: ms.map(v => Number(v.toFixed(3))) };
        };
        const perDraw = Object.fromEntries(Object.entries(samples).map(([k, ms]) => [k, stats(ms, DRAWS)]));

        // The fixed-function key alone, as prepareDraw builds and compares
        // it per draw (an equal key: the state did not change).
        const KEY_ITERATIONS = 1_000_000;
        const key = new Uint32Array(14 + 31), keyFloats = new Float32Array(key.buffer);
        const held = new Uint32Array(14 + 31);
        const viewport = [0, 0, 4, 4], scissor = [0, 0, 4, 4], colorMask = [true, true, true, true];
        let changed = 0;
        const keyStart = performance.now();
        for (let n = 0; n < KEY_ITERATIONS; n++) {
            viewport.forEach((v, i) => { key[i] = v; });
            scissor.forEach((v, i) => { key[4 + i] = v; });
            key[8] = 0; key[9] = 1;
            colorMask.forEach((v, i) => { key[10 + i] = +v; });
            key[13] = 1;
            encodeDrawState(INITIAL_DRAW_STATE, key, 14, keyFloats);
            for (let i = 0; i < key.length; i++) if (held[i] !== key[i]) { changed++; held.set(key); break; }
        }
        const keyNs = (performance.now() - keyStart) * 1e6 / KEY_ITERATIONS;
        return {
            userAgent: navigator.userAgent,
            crossOriginIsolated,
            draws: DRAWS,
            perDraw,
            fixedKeyNs: Number(keyNs.toFixed(1)),
            fixedKeyChanged: changed,
        };
    }, { root, out, DRAWS, WARMUP, REPEATS, SWITCH_RUNS, STREAM_VERSION });
    const report = { engine: info.project.name, ...result };
    writeFileSync(info.outputPath('draws.json'), JSON.stringify(report, null, 2) + '\n');
    const brief = Object.fromEntries(Object.entries(result.perDraw).map(([k, v]) => [k, `${v.median} (${v.min}-${v.max})`]));
    console.log(`kgpu-crossing-draws ${JSON.stringify({ engine: info.project.name, ...brief, fixedKeyNs: result.fixedKeyNs })}`);
    for (const v of Object.values(result.perDraw)) expect(v.samplesMs).toHaveLength(REPEATS);
    expect(result.fixedKeyChanged).toBe(1);
    expect(pageErrors).toEqual([]);
});

// Fence-signal latency (slice 5 Task 1, review I2): how long a GPU worker
// takes to see its batch's fence signal, the cost `glFinish` and every
// retirement now carry. The real GPU worker (host/src/kgpu/gpu-worker.ts)
// runs as a module Worker whose `requestAnimationFrame` is removed before
// it loads, so no frame callback can be what advances WebGL's sync status;
// it polls on its own `setTimeout(…, 1)` chain. The page plays KgpuHost:
// it pushes records into the submission ring and rings doorbells. Each
// case submits SAMPLES one-submit batches for one context, waiting for each
// `Retired` before the next.
//
// The worker wraps its shell's executor exports to time, for each
// submit, the `ge_flush` that ends its pump to the moment the shell pushes
// its `Retired` (ByteRing.push). `clear` is a 4x4 clear, retired by its
// fence; `clear+read` adds a ReadPixels, so its batch retires at the flush
// with no fence and no task hop.
const SAMPLES = 200;

test('kgpu fence latency @slow', async ({ page }, info) => {
    test.setTimeout(180000);
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    writeFileSync(join(out, 'fence-worker.js'), `
// requestAnimationFrame lives on the worker global's prototype chain.
for (let o = self; o; o = Object.getPrototypeOf(o)) {
    delete o.requestAnimationFrame;
    delete o.cancelAnimationFrame;
}
const { ByteRing } = await import('/@fs${root}/host/src/device-worker/ring.ts');
const { GpuShell } = await import('/@fs${root}/host/src/kgpu/gpu-worker.ts');
const RETIRED = 1, SIZE = 32;
let armed = false, flushedAt = 0;
const latencies = [];
const push = ByteRing.prototype.push;
ByteRing.prototype.push = function (record) {
    const ok = push.call(this, record);
    if (ok && record.byteLength === SIZE && new DataView(record.buffer, record.byteOffset).getUint32(0, true) === RETIRED && flushedAt) {
        latencies.push(performance.now() - flushedAt);
        flushedAt = 0;
    }
    return ok;
};
const attach = GpuShell.prototype.attach;
GpuShell.prototype.attach = function (exports) {
    const wrapped = { ...exports };
    wrapped.ge_handle = (...args) => { armed = true; return exports.ge_handle(...args); };
    wrapped.ge_flush = () => {
        if (armed) { armed = false; flushedAt = performance.now(); }
        return exports.ge_flush();
    };
    return attach.call(this, wrapped);
};
self.addEventListener('message', event => {
    if (event.data === 'latencies') self.postMessage({ latencies: latencies.splice(0), raf: typeof self.requestAnimationFrame });
});
self.postMessage('loaded');
`);
    await page.goto(`/@fs${out}/index.html`);
    const result = await page.evaluate(async ({ root, out, SAMPLES, STREAM_VERSION }) => {
        const abi = await import(`/@fs${root}/host/src/generated/abi.ts`);
        const { ByteRing } = await import(`/@fs${root}/host/src/device-worker/ring.ts`);
        const F = abi.KGPU_RECORD_FIELDS;
        const CONTEXT = 1, STREAM_AT = 0x100, READ_AT = 0x200, DEST_AT = 0x400;
        const groupMemory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
        // Streams in the crates/kgpu-stream wire format (STREAM_VERSION).
        const writeStream = (at: number, records: [number, number[]][]) => {
            const size = 16 + records.reduce((n, [, w]) => n + 8 + 4 * w.length, 0);
            const v = new DataView(groupMemory.buffer, at, size);
            let p = 16;
            for (const [op, words] of records) {
                v.setUint16(p, op, true); v.setUint32(p + 4, 4 * words.length, true);
                words.forEach((w, i) => v.setUint32(p + 8 + 4 * i, w >>> 0, true));
                p += 8 + 4 * words.length;
            }
            v.setUint32(0, 0x5547_4b4b, true); v.setUint16(4, STREAM_VERSION, true);
            v.setUint32(8, CONTEXT, true); v.setUint32(12, size - 16, true);
            return size;
        };
        const bits = (x: number) => new Uint32Array(new Float32Array([x]).buffer)[0]!;
        // SurfaceCreate(1, 4x4), SurfaceBind, Viewport, ClearColor.
        const setupLen = writeStream(0, [[5, [1, 4, 4, 0]], [7, [1]], [1, [0, 0, 4, 4]],
            [2, [bits(0.2), bits(0.4), bits(0.6), bits(1)]]]);
        // A sentinel the clear cannot produce: the GPU worker must leave it
        // (ruling G5), and the posted readback must not be it.
        new Uint8Array(groupMemory.buffer, DEST_AT, 64).fill(0xee);
        const clearLen = writeStream(STREAM_AT, [[3, [0x4000]]]);
        // ReadPixels: x, y, w, h, the read's type (UNSIGNED_BYTE, stream
        // version 21), then the buffer.
        const readLen = writeStream(READ_AT, [[3, [0x4000]], [4, [0, 0, 4, 4, 0x1401, 0]]]);
        const record = (kind: number, seqno: number, stream?: [number, number], write?: [number, number]) => {
            const size = abi.KGPU_SUBMISSION_HEADER_SIZE + (stream ? abi.KGPU_EXTENT_SIZE : 0)
                + (write ? abi.KGPU_BUFFER_HEADER_SIZE + abi.KGPU_EXTENT_SIZE : 0);
            const r = new Uint8Array(size), v = new DataView(r.buffer);
            v.setUint32(F.submission.kind, kind, true);
            v.setUint32(F.submission.context, CONTEXT, true);
            v.setBigUint64(F.submission.seqno, BigInt(seqno), true);
            let at = abi.KGPU_SUBMISSION_HEADER_SIZE;
            if (stream) {
                v.setUint32(F.submission.streamExtentCount, 1, true);
                v.setBigUint64(at + F.extent.offset, BigInt(stream[0]), true); v.setUint32(at + F.extent.len, stream[1], true);
                at += abi.KGPU_EXTENT_SIZE;
            }
            if (write) {
                v.setUint32(F.submission.bufferCount, 1, true);
                v.setUint32(at + F.buffer.access, abi.KGPU_ACCESS_WRITE, true);
                v.setUint32(at + F.buffer.extentCount, 1, true);
                at += abi.KGPU_BUFFER_HEADER_SIZE;
                v.setBigUint64(at + F.extent.offset, BigInt(write[0]), true); v.setUint32(at + F.extent.len, write[1], true);
            }
            return r;
        };

        const submissions = ByteRing.create(), completions = ByteRing.create();
        const channel = new MessageChannel();
        const worker = new Worker(`/@fs${out}/fence-worker.js`, { type: 'module' });
        const messages: unknown[] = [];
        let notify: (() => void) | null = null;
        worker.onmessage = event => { messages.push(event.data); notify?.(); };
        const next = async () => {
            while (messages.length === 0) await new Promise<void>(resolve => { notify = resolve; });
            notify = null;
            return messages.shift();
        };
        if (await next() !== 'loaded') throw new Error('fence worker did not load');
        worker.postMessage({
            type: 'kandelo.kgpu.worker-init.v1', executorUrl: `/@fs${out}/executor.wasm`, groupMemory,
            submissions: submissions.buffer, completions: completions.buffer, port: channel.port2, renderer: 'webgl2',
        }, [channel.port2]);
        const report = await next() as { type: string; message?: string };
        if (report.type !== 'kandelo.kgpu.worker-ready.v1') throw new Error(`GPU worker: ${report.message}`);

        let doorbell: (() => void) | null = null;
        // Ruling G5: the GPU worker posts each readback on the session port
        // and never writes the group backing; this page stands in for the
        // kernel worker, so it keeps the last one.
        let lastReadback: { bytes: Uint8Array } | null = null;
        channel.port1.onmessage = event => {
            if (event.data !== null) lastReadback = event.data;
            doorbell?.();
        };
        const out32 = new Uint8Array(abi.KGPU_COMPLETION_SIZE);
        /** Push one record and wait for one completion: [kind, seqno, status]. */
        const roundTrip = async (r: Uint8Array) => {
            if (!submissions.push(r)) throw new Error('submission ring full');
            if (submissions.wakeConsumer()) channel.port1.postMessage(null);
            for (;;) {
                if (completions.pop(out32) > 0) break;
                if (!completions.idle()) continue;
                await new Promise<void>(resolve => { doorbell = resolve; });
                doorbell = null;
            }
            if (completions.wakeProducer()) channel.port1.postMessage(null);
            const v = new DataView(out32.buffer);
            return [v.getUint32(F.completion.kind, true), Number(v.getBigUint64(F.completion.seqno, true)),
                v.getInt32(F.completion.status, true)];
        };
        const expectAnswer = (got: number[], kind: number, seqno: number) => {
            if (got[0] !== kind || got[1] !== seqno || got[2] !== 0) throw new Error(`answer ${got.join()} for seqno ${seqno}`);
        };
        let seqno = 0;
        expectAnswer(await roundTrip(record(abi.KGPU_SUBMISSION_CONTEXT_CREATE, 0)), abi.KGPU_COMPLETION_CONTEXT_READY, 0);
        expectAnswer(await roundTrip(record(abi.KGPU_SUBMISSION_SUBMIT, ++seqno, [0, setupLen])), abi.KGPU_COMPLETION_RETIRED, seqno);
        worker.postMessage('latencies');
        await next();
        const cases: Record<string, number[]> = {};
        let raf = '';
        for (const [name, stream, write] of [
            ['clear', [STREAM_AT, clearLen], undefined],
            ['clear+read', [READ_AT, readLen], [DEST_AT, 64]],
        ] as [string, [number, number], [number, number] | undefined][]) {
            const roundTrips: number[] = [];
            for (let i = 0; i < SAMPLES; i++) {
                const start = performance.now();
                expectAnswer(await roundTrip(record(abi.KGPU_SUBMISSION_SUBMIT, ++seqno, stream, write)), abi.KGPU_COMPLETION_RETIRED, seqno);
                roundTrips.push(performance.now() - start);
            }
            worker.postMessage('latencies');
            const answer = await next() as { latencies: number[]; raf: string };
            cases[name] = answer.latencies;
            cases[`${name} round trip`] = roundTrips;
            raf = answer.raf;
        }
        const pixels = [...(lastReadback?.bytes ?? new Uint8Array(0)).subarray(0, 4)];
        const untouched = new Uint8Array(groupMemory.buffer, DEST_AT, 64).every(b => b === 0xee);
        worker.terminate();
        const stats = (ms: number[]) => {
            const sorted = [...ms].sort((a, b) => a - b);
            const at = (q: number) => sorted[Math.min(sorted.length - 1, Math.ceil(q * sorted.length) - 1)]!;
            const round = (x: number) => Number(x.toFixed(3));
            return { samples: ms.length, median: round((sorted[(sorted.length - 1) >> 1]! + sorted[sorted.length >> 1]!) / 2),
                p95: round(at(0.95)), min: round(sorted[0]!), max: round(sorted[sorted.length - 1]!) };
        };
        return {
            userAgent: navigator.userAgent,
            crossOriginIsolated,
            workerRequestAnimationFrame: raf,
            readbackPixel: pixels,
            groupUntouched: untouched,
            ms: Object.fromEntries(Object.entries(cases).map(([k, v]) => [k, stats(v)])),
        };
    }, { root, out, SAMPLES, STREAM_VERSION });
    const report = { engine: info.project.name, ...result };
    writeFileSync(info.outputPath('fence-latency.json'), JSON.stringify(report, null, 2) + '\n');
    console.log(`kgpu-fence-latency ${JSON.stringify(report)}`);
    expect(result.workerRequestAnimationFrame).toBe('undefined');
    expect(result.ms['clear']!.samples).toBe(SAMPLES);
    expect(result.ms['clear+read']!.samples).toBe(SAMPLES);
    // R2: the clear color (0.2, 0.4, 0.6, 1.0) reads back as 51 102 153 255.
    expect(result.readbackPixel).toEqual([51, 102, 153, 255]);
    expect(result.groupUntouched).toBe(true);
    expect(pageErrors).toEqual([]);
});
