// EGL on GBM with kandelo-gl, presented through KMS by the GPU worker, in
// each browser engine (Rust GPU slice 5 Task 9, rulings G9, G11 and G12,
// and Task 8b review M6). programs/kgpu-egl-gbm.c renders 60 frames
// straight into its GBM window's kgpu BOs and page-flips each, then a
// scene that exercises every y-flip obligation, then sets a GL-rendered
// kgpu BO as the cursor. The executor's presenter scans the kgpu BOs out;
// `KgpuHost` relays each frame to the page's sink, which the spec reads.
//
// WHY a browser spec: on Node the presenter runs over the null backend,
// which draws nothing (host/test/kgpu-display.test.ts runs the same
// program there). Only a real engine shows that a window frame reaches
// the screen the right way up: DRM buffers are stored top row first, so
// the driver renders y-flipped, and a mistake in any obligation (clip
// space, viewport, front face, gl_FragCoord) moves or loses a shape here.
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
const program = buildProgramsFixture('programs/wasm32/kgpu-egl-gbm.wasm');
let out: string;

test.beforeAll(async () => {
    test.setTimeout(180000);
    assertFreshGpuExecutor(root);
    requireBuiltFixtures([program]);
    mkdirSync(join(root, '.scratch'), { recursive: true });
    out = mkdtempSync(join(root, '.scratch/kgpu-egl-gbm-'));
    const grouped = join(out, 'kgpu-egl-gbm.grouped.wasm');
    execFileSync(join(root, 'sdk/bin/wasm32-kandelo-shared-memory'), [program, '-o', grouped], { stdio: 'pipe' });
    const image = KandeloImageFs.create(readFileSync(resolveBinary('kandelo_image_module32.wasm')));
    try {
        image.mkdir('/tmp', 0o1777);
        image.mkdir('/bin', 0o755);
        image.writeFile('/bin/kgpu-egl-gbm', readFileSync(grouped), 0o755);
        writeFileSync(join(out, 'rootfs.vfs'), await image.saveImage());
    } finally {
        image.reset();
    }
    writeFileSync(join(out, 'kernel.wasm'), readFileSync(resolveBinary('kernel.wasm')));
    writeFileSync(join(out, 'kandelo_gpu_executor32.wasm'), readFileSync(resolveBinary('kandelo_gpu_executor32.wasm')));
    writeFileSync(join(out, 'index.html'), '<!doctype html><title>kgpu EGL GBM</title><link rel="icon" href="data:,"><canvas id="sink"></canvas>');
});
test.afterAll(() => { if (out) rmSync(out, { recursive: true, force: true }); });

/** The sink's pixels at `points` 150 ms after the program prints
 * `gbm hold`: the last frame and the cursor, on screen. */
async function run(page: import('@playwright/test').Page, points: (w: number, h: number) => [number, number][]) {
    await page.goto(`/@fs${out}/index.html`);
    return page.evaluate(async ({ root, out, pointsSource }) => {
        const { BrowserComputer, internals } = await import(`/@fs${root}/host/src/owner/browser/computer.ts`);
        const { attachKgpuDisplaySink } = await import(`/@fs${root}/host/src/kgpu/display-sink.ts`);
        const pointsOf = new Function(`return ${pointsSource}`)() as (w: number, h: number) => [number, number][];
        const [kernel, image] = await Promise.all(['kernel.wasm', 'rootfs.vfs']
            .map(path => fetch(`/@fs${out}/${path}`).then(response => response.arrayBuffer())));
        const canvas = document.getElementById('sink') as HTMLCanvasElement;
        const display = new MessageChannel();
        const detach = attachKgpuDisplaySink(canvas, display.port2);
        const samples: { width: number; height: number; pixels: [number, number, number[]][] }[] = [];
        const pending: Promise<void>[] = [];
        const sample = () => pending.push(new Promise(done => setTimeout(() => {
            const copy = document.createElement('canvas');
            copy.width = canvas.width;
            copy.height = canvas.height;
            const context = copy.getContext('2d', { willReadFrequently: true })!;
            context.drawImage(canvas, 0, 0);
            const pixels = pointsOf(canvas.width, canvas.height).map(([x, y]) =>
                [x, y, [...context.getImageData(x, y, 1, 1).data]] as [number, number, number[]]);
            samples.push({ width: canvas.width, height: canvas.height, pixels });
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
                for (const line of lines) if (line === 'gbm hold') sample();
            },
            onStderr: (_pid: number, bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); },
            onHostDiagnostic: (event: unknown) => diagnostics.push(event),
        }, {
            gpuExecutorUrl: `/@fs${out}/kandelo_gpu_executor32.wasm`,
            displayPort: display.port1,
        });
        try {
            await internals(host).start({ from: image, kernel, transferImage: true });
            const child = await internals(host).spawn('/bin/kgpu-egl-gbm', ['/bin/kgpu-egl-gbm', '--hold', '1500'],
                { memoryGroup: { create: { name: 'display', memoryBytes: 512 * 65536, gpu: true, mode: 0o777 }, joinExisting: true }, stdin: new Uint8Array() });
            const code = await child.exit;
            await Promise.all(pending);
            return { code, stdout, stderr, diagnostics, samples };
        } finally {
            detach();
            await host.destroy();
            display.port1.close();
            display.port2.close();
        }
    }, { root, out, pointsSource: points.toString() });
}

test('egl_gbm_window_presents_right_way_up', async ({ page }, info) => {
    test.setTimeout(120000);
    const consoleErrors: string[] = [];
    page.on('console', message => { if (message.type() === 'error') consoleErrors.push(`${message.text()} (${message.location().url})`); });
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    // Screen points (y down) of the last frame (programs/kgpu-egl-gbm.c):
    // the top-right corner (background), the red quad's center (GL's
    // lower-left quadrant is the screen's), each triangle column near its
    // base (NDC y 0.3), the gradient's bottom row and the row just below
    // the middle, and inside the 64x64 cursor at (8, 8).
    const result = await run(page, (w, h) => [
        [w - 2, 1], [w >> 2, (3 * h) >> 2],
        ...[0, 1, 2, 3].map(column => [Math.round(((-0.75 + column * 0.5 + 1) / 2) * w), Math.round(0.35 * h)] as [number, number]),
        [(3 * w) >> 2, h - 1], [(3 * w) >> 2, (h >> 1) + 1], [40, 40],
    ]);
    const version = page.context().browser()?.version() ?? 'unknown';
    writeFileSync(info.outputPath('result.json'),
        JSON.stringify({ engine: info.project.name, version, result, pageErrors, consoleErrors }, null, 2) + '\n');
    expect(result.stderr, consoleErrors.join('\n')).toBe('');
    expect(result.code, result.stdout).toBe(0);
    expect(result.stdout).toContain('gbm ok\n');
    expect(result.stdout).toContain('cursor ok\n');
    // The 1x1 readback at GL (0, 0), the window's bottom-left, is the red
    // quad: the flipped read reversed its rows.
    expect(result.stdout).toContain('pixel 255 0 0 255\n');
    // 60 flips, each at its own vblank: 59 periods from the first event
    // to the last.
    const [count, ms] = result.stdout.split('\n').find(line => line.startsWith('flips '))!.split(' ').slice(1).map(Number);
    expect(count).toBe(60);
    expect(ms, result.stdout).toBeGreaterThanOrEqual(900);
    expect(ms, result.stdout).toBeLessThanOrEqual(1500);
    expect(result.samples).toHaveLength(1);
    const [sample] = result.samples;
    const { width: w, height: h } = sample!;
    const at = (i: number) => sample!.pixels[i]![2];
    const grey = [60, 60, 60, 255], red = [255, 0, 0, 255], green = [0, 255, 0, 255];
    expect(at(0), 'background').toEqual(grey);
    expect(at(1), 'red quad, screen lower left').toEqual(red);
    // Columns 1 and 4 drawn (CCW with BACK culled, CW with FRONT culled),
    // 2 and 3 culled: front-facing follows GL's winding on screen.
    expect([2, 3, 4, 5].map(at), 'triangles').toEqual([green, grey, grey, green]);
    // gl_FragCoord.y counts from the bottom: dark at the screen's bottom,
    // about half at the middle.
    const [bottom, middle] = [at(6), at(7)];
    expect(bottom.slice(0, 2), 'gradient bottom').toEqual([0, 0]);
    expect(bottom[2], 'gradient bottom').toBeLessThanOrEqual(2);
    expect(Math.abs(middle[2]! - 127), `gradient middle, ${w}x${h}`).toBeLessThanOrEqual(3);
    // The kgpu cursor GL cleared yellow (review M6).
    expect(at(8), 'kgpu cursor').toEqual([255, 255, 0, 255]);
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
});
