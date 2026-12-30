// EGL on Wayland with kandelo-gl, through a compositor that presents with
// KMS, in each browser engine (Rust GPU slice 5 Task 10, rulings G9, G11
// and G12). programs/kgpu-egl-wayland.c forks: the child is a Wayland
// client that renders a vertical gradient, dark at the top, straight into
// its wl_egl_window's fronts (blue at 256x256, then green after a resize
// to 128x128); the parent is a minimal compositor that samples each
// committed buffer through an EGLImage and draws it full-screen into its
// GBM window, which the executor's presenter scans out and `KgpuHost`
// relays to the page's sink.
//
// WHY a browser spec: on Node the presenter runs over the null backend,
// which draws nothing (host/test/kgpu-display.test.ts runs the same
// program there). Only a real engine shows that the client's frames reach
// the screen the right way up through both flips: the client renders
// y-flipped into a top-row-first buffer, the compositor samples it
// unflipped (an EGLImage sibling, Open decision 8) and renders y-flipped
// into its own window.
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
const program = buildProgramsFixture('programs/wasm32/kgpu-egl-wayland.wasm');
let out: string;

test.beforeAll(async () => {
    test.setTimeout(180000);
    assertFreshGpuExecutor(root);
    requireBuiltFixtures([program]);
    mkdirSync(join(root, '.scratch'), { recursive: true });
    out = mkdtempSync(join(root, '.scratch/kgpu-egl-wayland-'));
    const grouped = join(out, 'kgpu-egl-wayland.grouped.wasm');
    execFileSync(join(root, 'sdk/bin/wasm32-kandelo-shared-memory'), [program, '-o', grouped], { stdio: 'pipe' });
    const image = KandeloImageFs.create(readFileSync(resolveBinary('kandelo_image_module32.wasm')));
    try {
        image.mkdir('/tmp', 0o1777);
        image.mkdir('/bin', 0o755);
        image.writeFile('/bin/kgpu-egl-wayland', readFileSync(grouped), 0o755);
        writeFileSync(join(out, 'rootfs.vfs'), await image.saveImage());
    } finally {
        image.reset();
    }
    writeFileSync(join(out, 'kernel.wasm'), readFileSync(resolveBinary('kernel.wasm')));
    writeFileSync(join(out, 'kandelo_gpu_executor32.wasm'), readFileSync(resolveBinary('kandelo_gpu_executor32.wasm')));
    writeFileSync(join(out, 'index.html'), '<!doctype html><title>kgpu EGL Wayland</title><link rel="icon" href="data:,"><canvas id="sink"></canvas>');
});
test.afterAll(() => { if (out) rmSync(out, { recursive: true, force: true }); });

/** The sink's pixels at `points` 150 ms after each `client hold` line:
 * the client's 256x256 frame, then its 128x128 one, on screen. */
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
                for (const line of lines) if (line.startsWith('client hold ')) sample();
            },
            onStderr: (_pid: number, bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); },
            onHostDiagnostic: (event: unknown) => diagnostics.push(event),
        }, {
            gpuExecutorUrl: `/@fs${out}/kandelo_gpu_executor32.wasm`,
            displayPort: display.port1,
        });
        try {
            await internals(host).start({ from: image, kernel, transferImage: true });
            const child = await internals(host).spawn('/bin/kgpu-egl-wayland', ['/bin/kgpu-egl-wayland', '--hold', '800'],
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

test('egl_wayland_client_presents_top_down_through_the_compositor', async ({ page }, info) => {
    test.setTimeout(120000);
    const consoleErrors: string[] = [];
    page.on('console', message => { if (message.type() === 'error') consoleErrors.push(`${message.text()} (${message.location().url})`); });
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    // Screen points (y down) on the middle column: the top row, the
    // middle row and the bottom row.
    const result = await run(page, (w, h) => [[w >> 1, 1], [w >> 1, h >> 1], [w >> 1, h - 2]]);
    const version = page.context().browser()?.version() ?? 'unknown';
    writeFileSync(info.outputPath('result.json'),
        JSON.stringify({ engine: info.project.name, version, result, pageErrors, consoleErrors }, null, 2) + '\n');
    expect(result.stderr, consoleErrors.join('\n')).toBe('');
    expect(result.code, result.stdout).toBe(0);
    expect(result.stdout).toContain('client ok\n');
    expect(result.stdout).toContain('compositor ok\n');
    expect(result.stdout).toContain('client size 128 128\n');
    expect(result.samples).toHaveLength(2);
    // The gradient top-down, as the client drew it: dark at the top, bright
    // at the bottom, about half in the middle; blue at 256x256, then green
    // at 128x128 (each stretched full-screen by the compositor).
    for (const [i, channel] of [[0, 2], [1, 1]] as const) {
        const sample = result.samples[i]!;
        const [top, middle, bottom] = sample.pixels.map(([, , rgba]) => rgba);
        const label = `${i === 0 ? '256x256' : '128x128'} frame, ${sample.width}x${sample.height}`;
        for (const other of [0, 1, 2].filter(c => c !== channel)) {
            expect([top![other], middle![other], bottom![other]], `${label}: channel ${other}`).toEqual([0, 0, 0]);
        }
        expect(top![channel], `${label}: top`).toBeLessThanOrEqual(4);
        expect(Math.abs(middle![channel]! - 128), `${label}: middle ${middle![channel]}`).toBeLessThanOrEqual(4);
        expect(bottom![channel], `${label}: bottom`).toBeGreaterThanOrEqual(248);
    }
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
});
