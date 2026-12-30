// EGLImages of GL objects across two contexts of one process, in each
// browser engine (Rust GPU slice 5 Task 12): programs/kgpu-gl-image.c makes
// an image of a 2D texture in one context and samples it through a texture
// sibling in another, unshared one; writes through a renderbuffer sibling
// there and reads the write through a third sibling back in the first; then
// samples an RGBA4 renderbuffer's image as a texture. Each read is exact.
//
// WHY a browser spec: the executor and driver tests show the commands and
// the handshake; only a real engine shows that the siblings share one
// WebGL object, so a write through one is seen through the others.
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
const program = buildProgramsFixture('programs/wasm32/kgpu-gl-image.wasm');
let out: string;

test.beforeAll(async () => {
    test.setTimeout(180000);
    assertFreshGpuExecutor(root);
    requireBuiltFixtures([program]);
    mkdirSync(join(root, '.scratch'), { recursive: true });
    out = mkdtempSync(join(root, '.scratch/kgpu-gl-image-'));
    const grouped = join(out, 'kgpu-gl-image.grouped.wasm');
    execFileSync(join(root, 'sdk/bin/wasm32-kandelo-shared-memory'), [program, '-o', grouped], { stdio: 'pipe' });
    const image = KandeloImageFs.create(readFileSync(resolveBinary('kandelo_image_module32.wasm')));
    try {
        image.mkdir('/tmp', 0o1777);
        image.mkdir('/bin', 0o755);
        image.writeFile('/bin/kgpu-gl-image', readFileSync(grouped), 0o755);
        writeFileSync(join(out, 'rootfs.vfs'), await image.saveImage());
    } finally {
        image.reset();
    }
    writeFileSync(join(out, 'kernel.wasm'), readFileSync(resolveBinary('kernel.wasm')));
    writeFileSync(join(out, 'kandelo_gpu_executor32.wasm'), readFileSync(resolveBinary('kandelo_gpu_executor32.wasm')));
    writeFileSync(join(out, 'index.html'), '<!doctype html><title>kgpu GL image</title><link rel="icon" href="data:,">');
});
test.afterAll(() => { if (out) rmSync(out, { recursive: true, force: true }); });

test('gl_object_images_alias_across_contexts', async ({ page }, info) => {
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
            const child = await internals(host).spawn('/bin/kgpu-gl-image', ['/bin/kgpu-gl-image'],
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
    expect(result.stdout).toContain('kgpu-gl-image texture: 0 255 0 255\n');
    expect(result.stdout).toContain('kgpu-gl-image written: 0 0 255 255\n');
    expect(result.stdout).toContain('kgpu-gl-image renderbuffer: 255 0 255 255\n');
    // Stream version 23 (slice 6 Task 8): a RED texture's image and an
    // RGBA16F renderbuffer's image, sampled through siblings in the other
    // context; the program allows the half-float read one step per byte.
    expect(result.stdout).toContain('kgpu-gl-image red: 128 0 0 255\n');
    expect(result.stdout).toMatch(/kgpu-gl-image half float: \d+ \d+ \d+ 255\n/);
    expect(result.stdout).toContain('kgpu-gl-image: gl image ok\n');
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
});
