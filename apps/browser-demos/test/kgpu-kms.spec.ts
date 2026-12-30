// KMS scanout presented by the GPU worker, in each browser engine (Rust
// GPU slice 5 Task 8b, rulings G2 and G13, review I7): on a kgpu display
// computer (ruling G1), programs/kgpu-kms-dumb.c sets a mode on dumb (CPU)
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
// `transferFromImageBitmap`), for the design's Open decision 3.
import { test, expect } from '../playwright-test';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { KandeloImageFs } from '../../../images/vfs/lib/kandelo-image-fs';
import { resolveBinary } from '../../../host/src/shared/binary-resolver';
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
    execFileSync(join(root, 'sdk/bin/wasm32-kandelo-shared-memory'), [program, '-o', grouped], { stdio: 'pipe' });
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

/** Run kgpu-kms-dumb with `args` on a display computer whose sink is the
 * page's canvas; on each stdout line matching `sampleOn`, read the sink's
 * pixels at `points` 150 ms later (several vblanks). */
async function run(page: import('@playwright/test').Page, args: string[], sampleOn: string,
    points: (w: number, h: number) => [number, number][]) {
    await page.goto(`/@fs${out}/index.html`);
    return page.evaluate(async ({ root, out, args, sampleOn, pointsSource }) => {
        const { BrowserComputer, internals } = await import(`/@fs${root}/host/src/owner/browser/computer.ts`);
        const { attachKgpuDisplaySink } = await import(`/@fs${root}/host/src/kgpu/display-sink.ts`);
        const pointsOf = new Function(`return ${pointsSource}`)() as (w: number, h: number) => [number, number][];
        const [kernel, image] = await Promise.all(['kernel.wasm', 'rootfs.vfs']
            .map(path => fetch(`/@fs${out}/${path}`).then(response => response.arrayBuffer())));
        const canvas = document.getElementById('sink') as HTMLCanvasElement;
        const frames: { at: number; relayMs: number; drawUs: number }[] = [];
        const display = new MessageChannel();
        const detach = attachKgpuDisplaySink(canvas, display.port2, {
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
        const host = new BrowserComputer({
            onStdout: (_pid: number, bytes: Uint8Array) => {
                const text = new TextDecoder().decode(bytes);
                stdout += text;
                partial += text;
                const lines = partial.split('\n');
                partial = lines.pop()!;
                for (const line of lines) if (line.startsWith(sampleOn)) sample(line);
            },
            onStderr: (_pid: number, bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); },
            onHostDiagnostic: (event: unknown) => diagnostics.push(event),
        }, {
            gpuExecutorUrl: `/@fs${out}/kandelo_gpu_executor32.wasm`,
            displayPort: display.port1,
        });
        try {
            await internals(host).start({ from: image, kernel, transferImage: true });
            const child = await internals(host).spawn('/bin/kgpu-kms-dumb', ['/bin/kgpu-kms-dumb', ...args],
                { memoryGroup: { create: { name: 'display', memoryBytes: 512 * 65536, gpu: true, mode: 0o777 }, joinExisting: true }, stdin: new Uint8Array() });
            const code = await child.exit;
            await Promise.all(pending);
            return { code, stdout, stderr, diagnostics, samples, frames };
        } finally {
            detach();
            await host.destroy();
            display.port1.close();
            display.port2.close();
        }
    }, { root, out, args, sampleOn, pointsSource: points.toString() });
}

/** Each primary-plane format the program's `--formats` matrix sets, by its
 * layout in little-endian memory (include/uapi/drm/drm_fourcc.h): where
 * each of red, green and blue sits, and how a channel is encoded. */
type ChannelEncoding = 'unorm8' | 'rgb565' | 'unorm10' | 'half';
const SCANOUT_LAYOUTS: Record<number, { bytesPerPixel: number; encoding: ChannelEncoding; rgb: [number, number, number] | null }> = {
    // XRGB8888, ARGB8888: bytes B, G, R, X/A. XBGR8888, ABGR8888: R, G, B, X/A.
    0x34325258: { bytesPerPixel: 4, encoding: 'unorm8', rgb: [2, 1, 0] },
    0x34325241: { bytesPerPixel: 4, encoding: 'unorm8', rgb: [2, 1, 0] },
    0x34324258: { bytesPerPixel: 4, encoding: 'unorm8', rgb: [0, 1, 2] },
    0x34324241: { bytesPerPixel: 4, encoding: 'unorm8', rgb: [0, 1, 2] },
    // RGB565: one 16-bit word, red in bits 11-15, green 5-10, blue 0-4.
    0x36314752: { bytesPerPixel: 2, encoding: 'rgb565', rgb: null },
    // R8: red only. GR88: bytes R, G.
    0x20203852: { bytesPerPixel: 1, encoding: 'unorm8', rgb: [0, -1, -1] },
    0x38385247: { bytesPerPixel: 2, encoding: 'unorm8', rgb: [0, 1, -1] },
    // X/ARGB2101010: one 32-bit word, blue in bits 0-9, green 10-19, red
    // 20-29. X/ABGR2101010: red in bits 0-9, blue 20-29. Channel indexes
    // here are the 10-bit fields, low first.
    0x30335258: { bytesPerPixel: 4, encoding: 'unorm10', rgb: [2, 1, 0] },
    0x30335241: { bytesPerPixel: 4, encoding: 'unorm10', rgb: [2, 1, 0] },
    0x30334258: { bytesPerPixel: 4, encoding: 'unorm10', rgb: [0, 1, 2] },
    0x30334241: { bytesPerPixel: 4, encoding: 'unorm10', rgb: [0, 1, 2] },
    // X/ABGR16161616F: half floats R, G, B, X/A.
    0x48344258: { bytesPerPixel: 8, encoding: 'half', rgb: [0, 1, 2] },
    0x48344241: { bytesPerPixel: 8, encoding: 'half', rgb: [0, 1, 2] },
};

/** The colour a pixel of `fourcc` shows on the sink. The display is an
 * 8-bpc output with no gamma applied (`--formats` sets none): a 10-bit
 * channel rounds to nearest 8-bit value; a half float is clamped to
 * [0, 1], with NaN as 0, and rounds to nearest with ties up; RGB565
 * expands each channel by bit replication so its endpoints stay exact.
 * The primary plane is opaque (alpha belongs to the cursor plane), and a
 * channel the format lacks shows 0. */
function scanoutReference(fourcc: number, bytes: Uint8Array): number[] {
    const layout = SCANOUT_LAYOUTS[fourcc];
    if (!layout || bytes.length !== layout.bytesPerPixel) throw new RangeError(`no reference for ${fourcc.toString(16)}`);
    if (layout.encoding === 'rgb565') {
        const word = bytes[0]! | bytes[1]! << 8;
        const r = word >>> 11, g = (word >>> 5) & 63, b = word & 31;
        return [(r << 3) | (r >>> 2), (g << 2) | (g >>> 4), (b << 3) | (b >>> 2), 255];
    }
    const channel = (index: number) => {
        if (index < 0) return 0;
        if (layout.encoding === 'unorm8') return bytes[index]!;
        if (layout.encoding === 'unorm10') {
            const word = (bytes[0]! | bytes[1]! << 8 | bytes[2]! << 16 | bytes[3]! << 24) >>> 0;
            // round(v * 255 / 1023) in integers; v * 510 + 1023 is odd, so
            // there is no tie.
            return Math.floor((((word >>> (10 * index)) & 1023) * 510 + 1023) / 2046);
        }
        const bits = bytes[2 * index]! | bytes[2 * index + 1]! << 8;
        const exponent = (bits >>> 10) & 31, mantissa = bits & 1023, sign = bits & 0x8000 ? -1 : 1;
        const value = exponent === 31 ? (mantissa ? NaN : sign * Infinity)
            : sign * (exponent === 0 ? mantissa * 2 ** -24 : (1 + mantissa / 1024) * 2 ** (exponent - 15));
        return Number.isNaN(value) ? 0 : Math.floor(Math.min(Math.max(value, 0), 1) * 255 + 0.5);
    };
    const [r, g, b] = layout.rgb!;
    return [channel(r), channel(g), channel(b), 255];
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
    // The reference conversion (scanoutReference, below) of the bytes the
    // program wrote.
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
        const { bytesPerPixel } = SCANOUT_LAYOUTS[fourcc]!;
        for (const [x, y, got] of sample.pixels) {
            const bytes = Uint8Array.from({ length: bytesPerPixel }, (_, k) => patternByte(x, y, k));
            expect(got, `${sample.line} (${x}, ${y})`).toEqual(scanoutReference(fourcc, bytes));
        }
    }
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
});

test('present_pacing_at_the_sink', async ({ page }, info) => {
    // Open decision 3: 120 flips through the GPU worker's presenter, with
    // frames relayed to the sink. The guest sees pacing as its flip
    // events; the sink also records frame intervals and the relay's cost.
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
    // vblank, by VblankClock's design, so a busy host system lowers `hz`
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
    expect(kgpu.code, kgpu.stdout + kgpu.stderr).toBe(0);
    // The first flips pay one-time costs (worker start, the present
    // program's compile); pacing is judged after the first ten.
    const measured = {
        engine: info.project.name,
        version: page.context().browser()?.version() ?? 'unknown',
        kgpuVblank: vblankClock(kgpu.stdout),
        kgpuFlipMs: stats(flipIntervals(kgpu.stdout).slice(10)),
        kgpuFirstFlipMs: flipIntervals(kgpu.stdout)[0],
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
