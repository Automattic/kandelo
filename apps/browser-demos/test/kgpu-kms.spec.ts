// KMS scanout presented by the GPU worker, in each browser engine (Rust
// GPU slice 5 Task 8b, rulings G2 and G13, review I7): on a kgpu display
// machine (ruling G1), programs/kgpu-kms-dumb.c sets a mode on dumb (CPU)
// buffers, a gamma ramp that halves every channel and a white cursor at
// (10, 20), and page-flips. The executor's presenter composes each frame
// in the GPU worker; `KgpuHost` relays it to the page's display port, and
// `attachKgpuDisplaySink` shows it on a canvas the spec reads back.
//
// WHY a browser spec: on Node the presenter runs over the null backend,
// which draws nothing (host/test/kgpu-display.test.ts covers the frame
// path there). Only a real engine shows the present shader's conversion,
// gamma and cursor, `transferToImageBitmap` and the bitmaprenderer sink.
//
// It also records, per engine, the frame pacing at the sink and the
// relay's per-frame cost (capture in the GPU worker to the sink's
// `transferFromImageBitmap`), for Open decision 3
// (docs/measurements/2026-11-30-kgpu-present.md).
import { test, expect } from '../playwright-test';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { KandeloImageFs } from '../../../images/vfs/lib/kandelo-image-fs';
import { resolveBinary } from '../../../host/src/binary-resolver';
import { assertFreshGpuExecutor } from '../../../host/test/support/kgpu-executor-fresh';
import { buildProgramsFixture, requireBuiltFixtures } from './support/program-fixtures';
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from './support/browser-memory-boundary';

const root = resolve(import.meta.dirname, '../../..');
const program = buildProgramsFixture('programs/wasm32/kgpu-kms-dumb.wasm');
let out: string;

test.beforeAll(async () => {
    test.setTimeout(180000);
    assertFreshGpuExecutor(root);
    requireBuiltFixtures([program]);
    mkdirSync(join(root, '.scratch'), { recursive: true });
    out = mkdtempSync(join(root, '.scratch/kgpu-kms-'));
    const grouped = join(out, 'kgpu-kms-dumb.grouped.wasm');
    execFileSync(join(root, 'sdk/bin/wasm32posix-shared-memory'), [program, '-o', grouped], { stdio: 'pipe' });
    const image = KandeloImageFs.create(readFileSync(resolveBinary('kandelo_image_module32.wasm')));
    try {
        image.mkdir('/tmp', 0o1777);
        image.mkdir('/bin', 0o755);
        image.writeFile('/bin/kgpu-kms-dumb', readFileSync(grouped), 0o755);
        writeFileSync(join(out, 'rootfs.vfs'), await image.saveImage());
    } finally {
        image.reset();
    }
    writeFileSync(join(out, 'kernel.wasm'), readFileSync(resolveBinary('kernel.wasm')));
    writeFileSync(join(out, 'kandelo_gpu_executor32.wasm'), readFileSync(resolveBinary('kandelo_gpu_executor32.wasm')));
    writeFileSync(join(out, 'index.html'), '<!doctype html><title>kgpu KMS</title><link rel="icon" href="data:,"><canvas id="sink"></canvas>');
});
test.afterAll(() => { if (out) rmSync(out, { recursive: true, force: true }); });

/** Run kgpu-kms-dumb with `args` on a display machine whose sink is the
 * page's canvas; on each stdout line matching `sampleOn`, read the sink's
 * pixels at `points` 150 ms later (several vblanks). */
async function run(page: import('@playwright/test').Page, args: string[], sampleOn: string,
    points: (w: number, h: number) => [number, number][], baseline = false) {
    await page.goto(`/@fs${out}/index.html`);
    return page.evaluate(async ({ root, out, args, sampleOn, pointsSource, baseline }) => {
        const { BrowserKernel } = await import(`/@fs${root}/host/src/browser-kernel-host.ts`);
        const { attachKgpuDisplaySink } = await import(`/@fs${root}/host/src/kgpu/display-sink.ts`);
        const pointsOf = new Function(`return ${pointsSource}`)() as (w: number, h: number) => [number, number][];
        const [kernel, image] = await Promise.all(['kernel.wasm', 'rootfs.vfs']
            .map(path => fetch(`/@fs${out}/${path}`).then(response => response.arrayBuffer())));
        const canvas = document.getElementById('sink') as HTMLCanvasElement;
        const frames: { at: number; relayMs: number; drawUs: number }[] = [];
        const display = new MessageChannel();
        // `baseline`: an ordinary memory-group machine, presented by the
        // kernel worker's presenter (kmsAttachCanvas, a bitmap relay on a
        // grouped machine), for Open decision 3's comparison.
        const detach = baseline ? () => {} : attachKgpuDisplaySink(canvas, display.port2, {
            onFrame: frame => frames.push({ at: performance.now(), relayMs: frame.relayMs, drawUs: frame.drawUs }),
        });
        const samples: { line: string; width: number; height: number; pixels: [number, number, number[]][] }[] = [];
        const pending: Promise<void>[] = [];
        const sample = (line: string) => pending.push(new Promise(done => setTimeout(() => {
            const copy = document.createElement('canvas');
            copy.width = canvas.width;
            copy.height = canvas.height;
            const context = copy.getContext('2d', { willReadFrequently: true })!;
            context.drawImage(canvas, 0, 0);
            const pixels = pointsOf(canvas.width, canvas.height).map(([x, y]) =>
                [x, y, [...context.getImageData(x, y, 1, 1).data]] as [number, number, number[]]);
            samples.push({ line, width: canvas.width, height: canvas.height, pixels });
            done();
        }, 150)));
        let stdout = '', stderr = '', partial = '';
        const diagnostics: unknown[] = [];
        const host = new BrowserKernel({
            experimentalMemoryGroup: { maximumPages: 512 },
            gpuExecutorUrl: `/@fs${out}/kandelo_gpu_executor32.wasm`,
            ...(baseline ? {} : { gpuDisplay: { port: display.port1 } }),
            onStdout: (bytes: Uint8Array) => {
                const text = new TextDecoder().decode(bytes);
                stdout += text;
                partial += text;
                const lines = partial.split('\n');
                partial = lines.pop()!;
                for (const line of lines) if (line.startsWith(sampleOn)) sample(line);
            },
            onStderr: (bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); },
            onHostDiagnostic: (event: unknown) => diagnostics.push(event),
        });
        try {
            await host.initFromOwnedImage({ kernelWasm: kernel, vfsImage: image });
            if (baseline) {
                const scene = document.createElement('canvas');
                host.kmsAttachCanvas(1, scene.transferControlToOffscreen(), new SharedArrayBuffer(40), { mode: 'webgl2-scanout' });
            }
            const child = await host.spawnFromVfs('/bin/kgpu-kms-dumb', ['/bin/kgpu-kms-dumb', ...args],
                { executionBackend: 'memory-group', stdin: new Uint8Array() });
            const code = await child.exit;
            await Promise.all(pending);
            return { code, stdout, stderr, diagnostics, samples, frames };
        } finally {
            detach();
            await host.destroy();
            display.port1.close();
            display.port2.close();
        }
    }, { root, out, args, sampleOn, pointsSource: points.toString(), baseline });
}

/** Per-engine pacing and relay cost, for the measurement note. */
function pacing(frames: { at: number; relayMs: number; drawUs: number }[]) {
    const intervals = frames.slice(1).map((f, i) => f.at - frames[i]!.at);
    const sorted = (values: number[]) => [...values].sort((a, b) => a - b);
    const pct = (values: number[], p: number) => sorted(values)[Math.min(values.length - 1, Math.floor(values.length * p))] ?? NaN;
    const relay = frames.map(f => f.relayMs), draw = frames.map(f => f.drawUs / 1000);
    return {
        frames: frames.length,
        intervalMs: {
            mean: intervals.reduce((a, b) => a + b, 0) / intervals.length,
            median: pct(intervals, 0.5), p95: pct(intervals, 0.95), max: Math.max(...intervals),
        },
        relayMs: { median: pct(relay, 0.5), p95: pct(relay, 0.95), max: Math.max(...relay) },
        vblankCallMs: { median: pct(draw, 0.5), p95: pct(draw, 0.95) },
    };
}

test('kms_dumb_presents_through_the_sink', async ({ page }, info) => {
    test.setTimeout(120000);
    const consoleErrors: string[] = [];
    page.on('console', message => { if (message.type() === 'error') consoleErrors.push(`${message.text()} (${message.location().url})`); });
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    // Corners of the mode, and the cursor's hotspot (its image origin, at
    // (10, 20)) and its far corner.
    const result = await run(page, ['60', '--hold', '1500'], 'kms hold',
        (w, h) => [[0, 0], [w - 1, 0], [0, h - 1], [w - 1, h - 1], [10, 20], [73, 83]]);
    const version = page.context().browser()?.version() ?? 'unknown';
    const measured = pacing(result.frames);
    writeFileSync(info.outputPath('result.json'),
        JSON.stringify({ engine: info.project.name, version, measured, result, pageErrors, consoleErrors }, null, 2) + '\n');
    console.log(`kgpu-kms pacing ${info.project.name} ${version}: ${JSON.stringify(measured)}`);
    expect(result.stderr, consoleErrors.join('\n')).toBe('');
    expect(result.code, result.stdout).toBe(0);
    expect(result.stdout).toContain('kms ok\n');
    // Flip events at about 60 Hz: at least 25 in some 0.5 s. (The first
    // frames pay one-time costs, the present program's compile among
    // them, so the window is not pinned to the first flip.)
    const flips = result.stdout.split('\n').filter(line => line.startsWith('flip ')).map(line => Number(line.split(' ')[2]));
    expect(flips).toHaveLength(60);
    const window = Math.max(...flips.map(start => flips.filter(us => us >= start && us - start <= 500_000).length));
    expect(window, result.stdout).toBeGreaterThanOrEqual(25);
    // The last flip shows the red buffer; the gamma ramp halves every
    // channel (255 -> 128), after the white cursor is blended over it.
    expect(result.samples).toHaveLength(1);
    const [sample] = result.samples;
    const pixel = (x: number, y: number) => sample!.pixels.find(([px, py]) => px === x && py === y)![2];
    const { width: w, height: h } = sample!;
    for (const [x, y] of [[0, 0], [w - 1, 0], [0, h - 1], [w - 1, h - 1]]) {
        expect(pixel(x, y), `(${x}, ${y})`).toEqual([128, 0, 0, 255]);
    }
    expect(pixel(10, 20), 'cursor hotspot').toEqual([128, 128, 128, 255]);
    expect(pixel(73, 83), 'cursor far corner').toEqual([128, 128, 128, 255]);
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
});

test('format_matrix_matches_scanout_format', async ({ page }, info) => {
    test.setTimeout(120000);
    const consoleErrors: string[] = [];
    page.on('console', message => { if (message.type() === 'error') consoleErrors.push(`${message.text()} (${message.location().url})`); });
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    const result = await run(page, ['--formats'], 'format ',
        (w, h) => [[0, 0], [1, 0], [7, 3], [w - 1, 0], [w >> 1, h >> 1], [0, h - 1], [w - 1, h - 1], [333 % w, 211 % h],
            ...Array.from({ length: 8 }, (_, i) => [16 + i, 3] as [number, number])]);
    writeFileSync(info.outputPath('result.json'),
        JSON.stringify({ engine: info.project.name, result, pageErrors, consoleErrors }, null, 2) + '\n');
    expect(result.code, result.stdout + result.stderr).toBe(0);
    expect(result.stdout).toContain('formats ok\n');
    expect(result.samples).toHaveLength(13);
    // The reference conversion: host/src/dri/scanout-format.ts, the
    // kernel worker's presenters' own, of the bytes the program wrote.
    const { scanoutFormat, scanoutRgba } = await import('../../../host/src/dri/scanout-format');
    // programs/kgpu-kms-dumb.c pattern_byte, with its patch of special
    // half floats at (16, 0) (Task 8b review M5): NaN, infinities, zeros,
    // negatives, subnormals and values past 1, sampled at (16..23, 3).
    const specialHalfs = [
        [0x7e00, 0x7c00, 0xfc00], [0x8000, 0xbc00, 0x0001], [0x7bff, 0x3c00, 0x3800], [0xfe00, 0x7fff, 0x03ff],
        [0x3bff, 0x0400, 0x7c01], [0x0000, 0xffff, 0x3c01], [0x1800, 0x2c00, 0x3400], [0x3a00, 0x3b00, 0x3bfe],
    ];
    const patternByte = (x: number, y: number, k: number) => x >= 16 && x < 24 && y < 8
        ? (specialHalfs[x - 16]![(k >> 1) % 3]! >> (8 * (k & 1))) & 0xff
        : (x * 7 + y * 13 + k * 29 + (x >> 3) * (y >> 3)) & 0xff;
    for (const sample of result.samples) {
        const fourcc = Number(sample.line.split(' ')[1]);
        const { bytesPerPixel } = scanoutFormat(fourcc);
        for (const [x, y, got] of sample.pixels) {
            const bytes = Uint8Array.from({ length: bytesPerPixel }, (_, k) => patternByte(x, y, k));
            expect(got, `${sample.line} (${x}, ${y})`).toEqual([...scanoutRgba(fourcc, bytes)]);
        }
    }
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
});

test('present_pacing_against_the_kernel_worker_presenter', async ({ page }, info) => {
    // Open decision 3: the same program, 120 flips, on a display machine
    // (the GPU worker's presenter, frames relayed to the sink) and on an
    // ordinary memory-group machine (the kernel worker's presenter). The
    // guest sees pacing as its flip events; the sink also records frame
    // intervals and the relay's cost.
    test.setTimeout(120000);
    const consoleErrors: string[] = [];
    page.on('console', message => { if (message.type() === 'error') consoleErrors.push(`${message.text()} (${message.location().url})`); });
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    const flips = (stdout: string) => stdout.split('\n').filter(line => line.startsWith('flip '))
        .map(line => line.split(' ').slice(1, 3).map(Number) as [number, number]);
    const flipIntervals = (stdout: string) => {
        const us = flips(stdout).map(([, t]) => t);
        return us.slice(1).map((t, i) => (t - us[i]!) / 1000);
    };
    // The vblank clock, from the flips' vblank sequence numbers and times
    // after the first ten. `hz` counts every vblank the kernel saw, so a
    // flip the program issued too late does not read as a slow clock.
    // `periodHz` is the clock's own period: the mean time per vblank over
    // the flip intervals shorter than 1.5 periods. Where the clock follows
    // display frames (Firefox), a frame the worker never received is no
    // vblank, by VblankClock's design, so a busy machine lowers `hz`
    // without the clock running slow; `framesLost` counts those intervals.
    // The rate is judged by `periodHz`, not by the median interval: where
    // the clock runs on its timer (Chromium and WebKit; see the
    // measurement note), whole-millisecond timer delays realize the 60 Hz
    // schedule as 17, 17, 16 ms, whose median is 17 ms (58.8 Hz) while
    // the rate is 60 Hz. Defect D2 was that misreading.
    const vblankClock = (stdout: string) => {
        const measured = flips(stdout).slice(10);
        const [first, last] = [measured[0]!, measured.at(-1)!];
        const perVblank = measured.slice(1).map(([seq, us], i) =>
            (us - measured[i]![1]) / 1000 / (seq - measured[i]![0]));
        const steady = perVblank.filter(ms => ms < 1.5 * 1000 / 60);
        return {
            hz: (last[0] - first[0]) / ((last[1] - first[1]) / 1e6),
            periodHz: 1000 / (steady.reduce((a, b) => a + b, 0) / steady.length),
            framesLost: perVblank.length - steady.length,
        };
    };
    const stats = (values: number[]) => {
        const sorted = [...values].sort((a, b) => a - b);
        const at = (p: number) => sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * p))]!;
        return {
            n: values.length, mean: values.reduce((a, b) => a + b, 0) / values.length,
            median: at(0.5), p95: at(0.95), max: sorted.at(-1)!, over20: values.filter(v => v > 20).length,
        };
    };
    const kgpu = await run(page, ['120'], 'never', () => []);
    const baseline = await run(page, ['120'], 'never', () => [], true);
    expect(kgpu.code, kgpu.stdout + kgpu.stderr).toBe(0);
    expect(baseline.code, baseline.stdout + baseline.stderr).toBe(0);
    // The first flips pay one-time costs (worker start, the present
    // program's compile); pacing is judged after the first ten.
    const measured = {
        engine: info.project.name,
        version: page.context().browser()?.version() ?? 'unknown',
        kgpuVblank: vblankClock(kgpu.stdout),
        kernelWorkerVblank: vblankClock(baseline.stdout),
        kgpuFlipMs: stats(flipIntervals(kgpu.stdout).slice(10)),
        kernelWorkerFlipMs: stats(flipIntervals(baseline.stdout).slice(10)),
        kgpuFirstFlipMs: flipIntervals(kgpu.stdout)[0],
        kernelWorkerFirstFlipMs: flipIntervals(baseline.stdout)[0],
        sink: pacing(kgpu.frames.slice(10)),
    };
    writeFileSync(info.outputPath('pacing.json'), JSON.stringify(measured, null, 2) + '\n');
    console.log(`kgpu-kms compare ${JSON.stringify(measured)}`);
    expect(measured.kgpuFlipMs.n).toBe(109);
    // The GPU worker's vblank clock keeps the mode's 60 Hz on every engine.
    expect(Math.abs(measured.kgpuVblank.periodHz - 60), JSON.stringify(measured)).toBeLessThanOrEqual(0.5);
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
});
