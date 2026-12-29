// The kgpu path end to end in each browser engine: programs/kgpu-clear.c,
// built by scripts/build-programs.sh and converted for the memory-group
// backend by the SDK, runs under the public BrowserKernel. Its
// kandelo.kgpu.v2 calls go through the process worker to the kernel's kgpu
// device, the kernel worker's KgpuHost, a real GPU worker running the Rust
// executor, and the engine's own WebGL 2 on an OffscreenCanvas; the pixels
// it prints are what that renderer read back.
//
// WHY a browser spec: host/node/test/kgpu-host.test.ts proves the same path on
// Node against a WebGL 2 test double. Only a browser has a real renderer,
// so only here do the printed pixels come from an actual GPU clear.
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
const program = buildProgramsFixture('programs/wasm32/kgpu-clear.wasm');
// R2: the clear color (0.2, 0.4, 0.6, 1.0) reads back as 51 102 153 255.
const clearedPixels = Array.from({ length: 16 }, (_, i) => `pixel ${i} 51 102 153 255`);
let out: string;

test.beforeAll(async () => {
    test.setTimeout(180000);
    // The executor this spec serves must be the one this tree builds
    // (Task 3 review M8), not a stale copy of the same interface.
    assertFreshGpuExecutor(root);
    requireBuiltFixtures([program]);
    // .scratch/ is gitignored, so a fresh checkout may not have it yet.
    mkdirSync(join(root, '.scratch'), { recursive: true });
    out = mkdtempSync(join(root, '.scratch/kgpu-clear-'));
    const grouped = join(out, 'kgpu-clear.grouped.wasm');
    execFileSync(join(root, 'sdk/bin/wasm32posix-shared-memory'), [program, '-o', grouped], { stdio: 'pipe' });
    const image = KandeloImageFs.create(readFileSync(resolveBinary('kandelo_image_module32.wasm')));
    try {
        image.mkdir('/tmp', 0o1777);
        image.mkdir('/bin', 0o755);
        image.writeFile('/bin/kgpu-clear', readFileSync(grouped), 0o755);
        // The same program as build-programs.sh linked it, for the ordinary
        // (ungrouped) backend.
        image.writeFile('/bin/kgpu-clear-ordinary', readFileSync(program), 0o755);
        writeFileSync(join(out, 'rootfs.vfs'), await image.saveImage());
    } finally {
        image.reset();
    }
    writeFileSync(join(out, 'kernel.wasm'), readFileSync(resolveBinary('kernel.wasm')));
    writeFileSync(join(out, 'kandelo_gpu_executor32.wasm'), readFileSync(resolveBinary('kandelo_gpu_executor32.wasm')));
    writeFileSync(join(out, 'index.html'), '<!doctype html><title>kgpu clear</title>');
});
test.afterAll(() => { if (out) rmSync(out, { recursive: true, force: true }); });

type Run = { arm: string; code: number; stdout: string; stderr: string; pinned: number };
type Machine = { runs: Run[]; diagnostics: unknown[] };
/** Where an arm's program starts: in the group the GPU serves, in a group
 * without the GPU, or in no group. */
type Group = 'gpu' | 'plain' | 'none';

/** Boot one BrowserKernel in the page and run each arm's program once, in
 * order, returning each run's output and the frames still pinned for the
 * device after its exit. */
async function machine(page: import('@playwright/test').Page, arms: Array<{ path: string; group: Group }>): Promise<Machine> {
    return await page.evaluate(async ({ root, out, arms }) => {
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
                // The kernel counts pins over every group. A group that ended
                // with its last member has none: its backing is dropped
                // only once nothing pins it.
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
            for (const { path, group } of arms) {
                stdout = ''; stderr = '';
                // An arm that starts in a group creates it, and it ends with
                // the arm's program.
                const memoryGroup = group === 'none' ? undefined
                    : { create: { name: group, memoryBytes: 512 * 65536, gpu: group === 'gpu' } };
                const child = await host.spawnFromVfs(path, [path], { ...(memoryGroup ? { memoryGroup } : {}), stdin: new Uint8Array() });
                const code = await child.exit;
                runs.push({ arm: `${path} ${group}`, code, stdout, stderr, pinned: await pinned() });
            }
        } finally {
            await host.destroy();
        }
        return { runs, diagnostics };
    }, { root, out, arms });
}

const pixelLines = (stdout: string) => stdout.split('\n').filter(line => line.startsWith('pixel '));

async function open(page: import('@playwright/test').Page): Promise<string[]> {
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    await page.goto(`/@fs${out}/index.html`);
    return pageErrors;
}

test('clears and reads back through the GPU worker', async ({ page }, info) => {
    test.setTimeout(120000);
    const pageErrors = await open(page);
    const result = await machine(page, [{ path: '/bin/kgpu-clear', group: 'gpu' }]);
    writeFileSync(info.outputPath('result.json'), JSON.stringify({ engine: info.project.name, result, pageErrors }, null, 2) + '\n');
    const [run] = result.runs;
    expect(run.code, run.stdout).toBe(0);
    expect(pixelLines(run.stdout)).toEqual(clearedPixels);
    expect(run.stderr).toBe('');
    expect(run.pinned).toBe(0);
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
});

// The ordinary backend admits a program that imports kandelo.kgpu.v2 (the
// import is an implemented extension), and the kernel refuses each kgpu op
// from a task outside the group the GPU serves with EOPNOTSUPP: a process
// in no group, and a member of a group created without the GPU attribute.
test('refuses kgpu outside the GPU\'s memory group with EOPNOTSUPP', async ({ page }, info) => {
    test.setTimeout(120000);
    const pageErrors = await open(page);
    const result = await machine(page, [
        { path: '/bin/kgpu-clear-ordinary', group: 'none' },
        { path: '/bin/kgpu-clear', group: 'plain' },
    ]);
    writeFileSync(info.outputPath('result.json'), JSON.stringify({ engine: info.project.name, result, pageErrors }, null, 2) + '\n');
    expect(result.runs).toHaveLength(2);
    for (const run of result.runs) {
        expect(run.stdout, run.arm).toBe('kgpu-clear: context create failed: -95 EOPNOTSUPP\n');
        expect(run.code, run.arm).toBe(1);
        expect(run.stderr, run.arm).toBe('');
        // Nothing reached the device, so nothing is pinned for it.
        expect(run.pinned, run.arm).toBe(0);
    }
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
});

// The post-exit invariant only: after each of 20 runs exits, no device-pinned
// frame remains, so pins do not leak across exits. The page cannot observe
// pins mid-flight (there is deliberately no test-only hold hook, Ruling
// R19); that pins are held while work is in flight and released only once
// it retires is proven on Node by `exit_while_pinned_publishes_after_retired`
// in host/node/test/kgpu-host.test.ts.
test('leaves no device-pinned frames after each of 20 runs exits', async ({ page }, info) => {
    test.setTimeout(240000);
    const pageErrors = await open(page);
    const result = await machine(page, Array.from({ length: 20 }, () => ({ path: '/bin/kgpu-clear', group: 'gpu' as const })));
    writeFileSync(info.outputPath('result.json'), JSON.stringify({ engine: info.project.name, result, pageErrors }, null, 2) + '\n');
    expect(result.runs).toHaveLength(20);
    for (const [i, run] of result.runs.entries()) {
        expect(run.code, `run ${i}: ${run.stdout}`).toBe(0);
        expect(pixelLines(run.stdout), `run ${i}`).toEqual(clearedPixels);
        expect(run.stderr, `run ${i}`).toBe('');
        expect(run.pinned, `run ${i}`).toBe(0);
    }
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
});
