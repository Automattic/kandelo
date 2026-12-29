// A half-float color buffer keeps fragment colors outside [0, 1] on each
// engine's own WebGL 2 (half-float review C1): programs/kgpu-egl-float.c
// links the Rust GL driver (crates/kandelo-gl) and draws (2, -1, 0.5, 3)
// into an RGBA16F renderbuffer, then into an RGBA8 one, and reads each
// back.
//
// WHY a browser spec: the driver's fragment wrapper clamps to the draw
// target's bounds (ruling F12), and the WebGL 2 test double does not
// rasterize floating-point targets, so only a real engine shows that the
// float draw is unclamped and the fixed one clamped.
import { test, expect } from '../playwright-test';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { KandeloImageFs } from '../../../images/vfs/lib/kandelo-image-fs';
import { resolveBinary } from '../../../host/node/src/binary-resolver';
import { assertFreshGpuExecutor } from '../../../host/test/support/kgpu-executor-fresh';
import { buildProgramsFixture, requireBuiltFixtures } from './support/program-fixtures';
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from './support/browser-memory-boundary';

const root = resolve(import.meta.dirname, '../../..');
const program = buildProgramsFixture('programs/wasm32/kgpu-egl-float.wasm');
let out: string;

test.beforeAll(async () => {
    test.setTimeout(180000);
    // The executor this spec serves must be the one this tree builds
    // (Task 3 review M8), not a stale copy of the same interface.
    assertFreshGpuExecutor(root);
    requireBuiltFixtures([program]);
    mkdirSync(join(root, '.scratch'), { recursive: true });
    out = mkdtempSync(join(root, '.scratch/kgpu-egl-float-'));
    const grouped = join(out, 'kgpu-egl-float.grouped.wasm');
    execFileSync(join(root, 'sdk/bin/wasm32posix-shared-memory'), [program, '-o', grouped], { stdio: 'pipe' });
    const image = KandeloImageFs.create(readFileSync(resolveBinary('kandelo_image_module32.wasm')));
    try {
        image.mkdir('/tmp', 0o1777);
        image.mkdir('/bin', 0o755);
        image.writeFile('/bin/kgpu-egl-float', readFileSync(grouped), 0o755);
        writeFileSync(join(out, 'rootfs.vfs'), await image.saveImage());
    } finally {
        image.reset();
    }
    writeFileSync(join(out, 'kernel.wasm'), readFileSync(resolveBinary('kernel.wasm')));
    writeFileSync(join(out, 'kandelo_gpu_executor32.wasm'), readFileSync(resolveBinary('kandelo_gpu_executor32.wasm')));
    // An empty icon: otherwise Chromium asks for /favicon.ico, whose 404
    // is a console error unrelated to the stack.
    writeFileSync(join(out, 'index.html'), '<!doctype html><title>kgpu EGL float</title><link rel="icon" href="data:,">');
});
test.afterAll(() => { if (out) rmSync(out, { recursive: true, force: true }); });

type Run = { code: number; stdout: string; stderr: string; pinned: number };
type Machine = { runs: Run[]; diagnostics: unknown[] };

/** Boot one grouped BrowserKernel in the page and run the program `count`
 * times, in order, returning each run's output and the group's pinned
 * device frames after its exit. */
async function machine(page: import('@playwright/test').Page, count: number, path = '/bin/kgpu-egl-float'): Promise<Machine> {
    return await page.evaluate(async ({ root, out, count, path }) => {
        const { BrowserKernel } = await import(`/@fs${root}/host/web/src/browser-kernel-host.ts`);
        const [kernel, image] = await Promise.all(['kernel.wasm', 'rootfs.vfs']
            .map(path => fetch(`/@fs${out}/${path}`).then(response => response.arrayBuffer())));
        let stdout = '', stderr = '';
        const diagnostics: unknown[] = [];
        const host = new BrowserKernel({
            gpuExecutorUrl: `/@fs${out}/kandelo_gpu_executor32.wasm`,
            onStdout: (bytes: Uint8Array) => { stdout += new TextDecoder().decode(bytes); },
            onStderr: (bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); },
            onHostDiagnostic: (event: unknown) => diagnostics.push(event),
        });
        // The usage read answers EAGAIN while the guest allocator is busy.
        const pinned = async (): Promise<number> => {
            for (let attempt = 0; ; attempt++) {
                try { return (await host.getMemoryGroupUsage())[0]?.backing?.devicePinnedBytes ?? 0; }
                catch (error) {
                    if (attempt >= 100 || !/EAGAIN/.test(String(error))) throw error;
                    await new Promise(resolve => setTimeout(resolve, 10));
                }
            }
        };
        const runs: Run[] = [];
        try {
            await host.initFromOwnedImage({ kernelWasm: kernel, vfsImage: image });
            for (let i = 0; i < count; i++) {
                stdout = ''; stderr = '';
                const child = await host.spawnFromVfs(path, [path], { memoryGroup: { create: { name: 'display', memoryBytes: 512 * 65536, gpu: true, mode: 0o777 }, joinExisting: true }, stdin: new Uint8Array() });
                const code = await child.exit;
                runs.push({ code, stdout, stderr, pinned: await pinned() });
            }
        } finally {
            await host.destroy();
        }
        return { runs, diagnostics };
    }, { root, out, count, path });
}

async function open(page: import('@playwright/test').Page): Promise<string[]> {
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    await page.goto(`/@fs${out}/index.html`);
    return pageErrors;
}


/** The values printed on the line starting with `name`. */
function values(stdout: string, name: string): number[] {
    const line = stdout.split('\n').find(l => l.startsWith(`${name} `));
    expect(line, stdout).toBeDefined();
    return line!.split(' ').slice(1).map(Number);
}

test('egl_float_draws_unclamped_on_the_engine_webgl2', async ({ page }, info) => {
    test.setTimeout(120000);
    const consoleErrors: string[] = [];
    page.on('console', message => { if (message.type() === 'error') consoleErrors.push(`${message.text()} (${message.location().url})`); });
    const pageErrors = await open(page);
    const result = await machine(page, 1);
    const version = page.context().browser()?.version() ?? 'unknown';
    writeFileSync(info.outputPath('result.json'),
        JSON.stringify({ engine: info.project.name, version, result, pageErrors, consoleErrors }, null, 2) + '\n');
    const [run] = result.runs;
    expect(run.stderr, consoleErrors.join('\n')).toBe('');
    expect(run.code, run.stdout).toBe(0);
    // Unclamped into RGBA16F: 2, -1, 0.5 and 3 are exact halves.
    expect(values(run.stdout, 'float')).toEqual([2, -1, 0.5, 3]);
    // Clamped into RGBA8: 0.5 may round either way.
    const [r, g, b, a] = values(run.stdout, 'fixed');
    expect([r, g, a]).toEqual([255, 0, 255]);
    expect(Math.abs(b! - 127.5)).toBeLessThanOrEqual(0.5);
    expect(run.stdout.endsWith('float ok\n')).toBe(true);
    expect(run.pinned).toBe(0);
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
});
