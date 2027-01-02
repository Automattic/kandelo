// A kgpu BO shared between two processes as an EGLImage, in each browser
// engine (Rust GPU slice 5 Task 7, ruling G9): programs/kgpu-egl-image.c
// makes a GBM BO on a kgpu display computer (ruling G1), clears it red
// through an EGLImage renderbuffer sibling, and passes its dma-buf to a
// forked child over SCM_RIGHTS; the child samples it as an EGLImage
// texture and reads 255 0 0 255. Both print "image ok".
//
// WHY a browser spec: host/test/kgpu-host.test.ts runs the same program
// over the WebGL 2 test double. Only a real engine shows that a BO's
// texture attached to two contexts' framebuffers and sampled through a
// sampler object gives the bytes the other process wrote.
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
const program = buildProgramsFixture('programs/wasm32/kgpu-egl-image.wasm');
let out: string;

test.beforeAll(async () => {
    test.setTimeout(180000);
    assertFreshGpuExecutor(root);
    requireBuiltFixtures([program]);
    mkdirSync(join(root, '.scratch'), { recursive: true });
    out = mkdtempSync(join(root, '.scratch/kgpu-egl-image-'));
    const grouped = join(out, 'kgpu-egl-image.grouped.wasm');
    execFileSync(join(root, 'sdk/bin/wasm32-kandelo-shared-memory'), [program, '-o', grouped], { stdio: 'pipe' });
    const image = KandeloImageFs.create(readFileSync(resolveBinary('kandelo_image_module32.wasm')));
    try {
        image.mkdir('/tmp', 0o1777);
        image.mkdir('/bin', 0o755);
        image.writeFile('/bin/kgpu-egl-image', readFileSync(grouped), 0o755);
        writeFileSync(join(out, 'rootfs.vfs'), await image.saveImage());
    } finally {
        image.reset();
    }
    writeFileSync(join(out, 'kernel.wasm'), readFileSync(resolveBinary('kernel.wasm')));
    writeFileSync(join(out, 'kandelo_gpu_executor32.wasm'), readFileSync(resolveBinary('kandelo_gpu_executor32.wasm')));
    writeFileSync(join(out, 'index.html'), '<!doctype html><title>kgpu EGL image</title><link rel="icon" href="data:,">');
});
test.afterAll(() => { if (out) rmSync(out, { recursive: true, force: true }); });

test('egl_image_shares_a_kgpu_bo_between_processes', async ({ page }, info) => {
    test.setTimeout(120000);
    const consoleErrors: string[] = [];
    page.on('console', message => { if (message.type() === 'error') consoleErrors.push(`${message.text()} (${message.location().url})`); });
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    await page.goto(`/@fs${out}/index.html`);
    const result = await page.evaluate(async ({ root, out }) => {
        const { BrowserComputer, internals } = await import(`/@fs${root}/host/src/owner/browser/computer.ts`);
        const [kernel, image] = await Promise.all(['kernel.wasm', 'rootfs.vfs']
            .map(path => fetch(`/@fs${out}/${path}`).then(response => response.arrayBuffer())));
        let stdout = '', stderr = '';
        const diagnostics: unknown[] = [];
        // A kgpu display computer (ruling G1): GPU BOs are kgpu BOs. Nothing
        // is presented yet (slice 5 Task 8b), so the sink end stays idle.
        const display = new MessageChannel();
        const host = new BrowserComputer({
            onStdout: (_pid: number, bytes: Uint8Array) => { stdout += new TextDecoder().decode(bytes); },
            onStderr: (_pid: number, bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); },
            onHostDiagnostic: (event: unknown) => diagnostics.push(event),
        }, {
            gpuExecutorUrl: `/@fs${out}/kandelo_gpu_executor32.wasm`,
            displayPort: display.port1,
        });
        try {
            await internals(host).start({ from: image, kernel, transferImage: true });
            const child = await internals(host).spawn('/bin/kgpu-egl-image', ['/bin/kgpu-egl-image'],
                { memoryGroup: { create: { name: 'display', memoryBytes: 512 * 65536, gpu: true, mode: 0o777 }, joinExisting: true }, stdin: new Uint8Array() });
            const code = await child.exit;
            return { code, stdout, stderr, diagnostics };
        } finally {
            await host.destroy();
            display.port1.close();
            display.port2.close();
        }
    }, { root, out });
    const version = page.context().browser()?.version() ?? 'unknown';
    writeFileSync(info.outputPath('result.json'),
        JSON.stringify({ engine: info.project.name, version, result, pageErrors, consoleErrors }, null, 2) + '\n');
    expect(result.stderr, consoleErrors.join('\n')).toBe('');
    expect(result.code, result.stdout).toBe(0);
    expect(result.stdout).toContain('kgpu-egl-image child: 255 0 0 255\n');
    expect(result.stdout).toContain('kgpu-egl-image child: image ok\n');
    expect(result.stdout).toContain('kgpu-egl-image parent: image ok\n');
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
});
