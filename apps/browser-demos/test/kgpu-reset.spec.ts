// A real WebGL context loss in each browser engine, and the device's
// recovery (Rust GPU slice 5 Task 4, ruling G6).
//
// programs/kgpu-egl-robust.c asks for GL_LOSE_CONTEXT_ON_RESET_EXT and
// clears and finishes frame after frame. The GPU worker's spec-only hook
// (`BrowserKernelOptions.gpuTestHooks.loseContextAfter`) calls
// `WEBGL_lose_context.loseContext()` on the worker's own WebGL 2 context
// after a few records, as a browser may lose it at any time. The worker
// fails, the kernel worker terminates it and resets the device, and the
// kernel decides the restart (100 ms later). The program learns of the loss
// at its next glFinish, asks the kernel why, and reports
// GL_UNKNOWN_CONTEXT_RESET_EXT. The next run, on the restarted worker,
// renders and reads back.
//
// WHY a browser spec: only a browser loses a real WebGL context.
// host/test/kgpu-host.test.ts (`worker_crash_restarts_device`) proves the
// same recovery on Node, where the GPU worker is killed instead.
import { test, expect } from '../playwright-test';
import type { Page } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { KandeloImageFs } from '../../../images/vfs/lib/kandelo-image-fs';
import { resolveBinary } from '../../../host/src/binary-resolver';
import { assertFreshGpuExecutor } from '../../../host/test/support/kgpu-executor-fresh';
import { buildProgramsFixture, requireBuiltFixtures } from './support/program-fixtures';
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from './support/browser-memory-boundary';

const root = resolve(import.meta.dirname, '../../..');
const program = buildProgramsFixture('programs/wasm32/kgpu-egl-robust.wasm');
/** Records the first GPU worker handles before it loses its context: the
 * eglInitialize probe's create, submit and destroy, the program's context
 * create, then a few frames. */
const LOSE_AFTER = 10;
let out: string;

test.beforeAll(async () => {
    test.setTimeout(180000);
    // The executor this spec serves must be the one this tree builds.
    assertFreshGpuExecutor(root);
    requireBuiltFixtures([program]);
    mkdirSync(join(root, '.scratch'), { recursive: true });
    out = mkdtempSync(join(root, '.scratch/kgpu-reset-'));
    const grouped = join(out, 'kgpu-egl-robust.grouped.wasm');
    execFileSync(join(root, 'sdk/bin/wasm32posix-shared-memory'), [program, '-o', grouped], { stdio: 'pipe' });
    const image = KandeloImageFs.create(readFileSync(resolveBinary('kandelo_image_module32.wasm')));
    try {
        image.mkdir('/tmp', 0o1777);
        image.mkdir('/bin', 0o755);
        image.writeFile('/bin/kgpu-egl-robust', readFileSync(grouped), 0o755);
        writeFileSync(join(out, 'rootfs.vfs'), await image.saveImage());
    } finally {
        image.reset();
    }
    writeFileSync(join(out, 'kernel.wasm'), readFileSync(resolveBinary('kernel.wasm')));
    writeFileSync(join(out, 'kandelo_gpu_executor32.wasm'), readFileSync(resolveBinary('kandelo_gpu_executor32.wasm')));
    writeFileSync(join(out, 'index.html'), '<!doctype html><title>kgpu reset</title>');
});
test.afterAll(() => { if (out) rmSync(out, { recursive: true, force: true }); });

type Run = { code: number; stdout: string; stderr: string; pinned: number };

type GroupsEnded = { groupsEnded(host: { getMemoryGroupUsage(): Promise<readonly unknown[]> }): Promise<void> };

/** Give the page `groupsEnded(host)`. A program's exit is reported a moment
 * before its memory group ends. This waits for the end itself, so the
 * test's next step finds no group with the GPU. */
const installGroupsEnded = (page: Page) => page.addInitScript(() => {
    (window as unknown as GroupsEnded).groupsEnded = async host => {
        for (const deadline = Date.now() + 30_000; ;) {
            // EAGAIN: the kernel is busy, so ask again.
            const groups = await host.getMemoryGroupUsage().catch((error: unknown) => {
                if (!/EAGAIN/.test(String(error))) throw error;
                return null;
            });
            if (groups?.length === 0) return;
            if (Date.now() > deadline) throw new Error(`memory groups: ${JSON.stringify(groups)}`);
            await new Promise(resolve => setTimeout(resolve, 10));
        }
    };
});

test('webgl_context_loss_reports_reset_and_restarts', async ({ page }, info) => {
    test.setTimeout(120000);
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    await page.goto(`/@fs${out}/index.html`);
    const result = await page.evaluate(async ({ root, out, loseAfter }) => {
        const { BrowserKernel } = await import(`/@fs${root}/host/src/browser-kernel-host.ts`);
        const [kernel, image] = await Promise.all(['kernel.wasm', 'rootfs.vfs']
            .map(path => fetch(`/@fs${out}/${path}`).then(response => response.arrayBuffer())));
        let stdout = '', stderr = '';
        const diagnostics: unknown[] = [];
        const host = new BrowserKernel({
            gpuExecutorUrl: `/@fs${out}/kandelo_gpu_executor32.wasm`,
            gpuTestHooks: { loseContextAfter: loseAfter },
            onStdout: (bytes: Uint8Array) => { stdout += new TextDecoder().decode(bytes); },
            onStderr: (bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); },
            onHostDiagnostic: (event: unknown) => diagnostics.push(event),
        });
        const pinned = async (): Promise<number> => {
            for (let attempt = 0; ; attempt++) {
                try { return (await host.getMemoryGroupUsage())[0]?.backing?.devicePinnedBytes ?? 0; }
                catch (error) {
                    if (attempt >= 100 || !/EAGAIN/.test(String(error))) throw error;
                    await new Promise(resolve => setTimeout(resolve, 10));
                }
            }
        };
        const run = async (frames: string): Promise<Run> => {
            stdout = ''; stderr = '';
            const child = await host.spawnFromVfs('/bin/kgpu-egl-robust', ['/bin/kgpu-egl-robust', frames],
                { memoryGroup: { create: { name: 'display', memoryBytes: 512 * 65536, gpu: true, mode: 0o777 }, joinExisting: true }, stdin: new Uint8Array() });
            const code = await child.exit;
            return { code, stdout, stderr, pinned: await pinned() };
        };
        try {
            await host.initFromOwnedImage({ kernelWasm: kernel, vfsImage: image });
            const lost = await run('1000');
            // The kernel restarts the device 100 ms after the reset, or, the
            // lost run's group having ended with it, when the next run's
            // group has the GPU. A context create waits for the new worker.
            // No embedder call starts it.
            const attempts: Run[] = [];
            for (const deadline = Date.now() + 20_000; Date.now() < deadline;) {
                const again = await run('5');
                attempts.push(again);
                if (again.code === 0) break;
                await new Promise(resolve => setTimeout(resolve, 50));
            }
            // An exit is reported a moment before the program's group ends
            // and its worker stops. The kernel says when both are done.
            const parked = async () => {
                for (const deadline = Date.now() + 30_000; (await host.getGpuStatus())?.state !== 'parked';) {
                    if (Date.now() > deadline) throw new Error(`the GPU did not park: ${JSON.stringify(await host.getGpuStatus())}`);
                    await new Promise(resolve => setTimeout(resolve, 10));
                }
            };
            await parked();
            // The manual restart answers at once while the device is not
            // faulted: the last run's group has ended, so no worker runs,
            // and there is nothing to restart.
            await host.restartGpu();
            return { lost, attempts, diagnostics, gpu: await host.getGpuStatus() };
        } finally {
            await host.destroy();
        }
    }, { root, out, loseAfter: LOSE_AFTER });
    writeFileSync(info.outputPath('result.json'), JSON.stringify({ engine: info.project.name, result, pageErrors }, null, 2) + '\n');
    const { lost, attempts, diagnostics, gpu } = result;
    expect(lost.code, lost.stdout).toBe(0);
    expect(lost.stdout).toContain('extensions 1 1\n');
    expect(lost.stdout).toContain('strategy 0x8252 robust 0\n');
    // GL_UNKNOWN_CONTEXT_RESET_EXT: a lost renderer is no context's fault.
    expect(lost.stdout).toContain('reset 0x8255\n');
    expect(lost.stdout).not.toContain('reset reported twice');
    expect(lost.stderr).toMatch(/GPU context lost: EIO \(renderer lost or device reset\)/);
    expect(lost.pinned).toBe(0);
    const recovered = attempts.at(-1)!;
    expect(recovered.code, JSON.stringify(attempts)).toBe(0);
    expect(recovered.stdout).toContain('pixel 51 102 153 255\nreset none\n');
    expect(recovered.stderr).toBe('');
    expect(recovered.pinned).toBe(0);
    expect(JSON.stringify(diagnostics)).toMatch(/WebGL context lost/);
    // One loss, one reset, and the worker the kernel's restart started
    // (Task 4 review M7); the manual restart starts none. No group has the
    // GPU now, so the device waits for one with no worker.
    expect(gpu).toMatchObject({ state: 'parked', resets: 1, workersStarted: 2 });
    expect(pageErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
});

// Rust GPU slice 6 Task 5 (ruling H9): the device state reaches the
// embedder. Every GPU worker loses its context (`everyWorker`), so each run
// costs one reset; the kernel restarts the device after three resets in
// 60 s and keeps it down after the fourth (ruling G6, Rust). The page
// hears exactly that through `onGpuDeviceState`, as Node does
// (host/test/kgpu-host.test.ts `device_state_follows_rust_policy`), and
// `restartGpu()` brings the device up. Each run starts in a GPU group of
// its own that ends with it, so a restart that has not served by then is
// held for the next run's group, and the fault is reported over.
test('device_state_reaches_the_embedder', async ({ page }, info) => {
    test.setTimeout(180000);
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    await installGroupsEnded(page);
    await page.goto(`/@fs${out}/index.html`);
    const result = await page.evaluate(async ({ root, out, loseAfter }) => {
        const { BrowserKernel } = await import(`/@fs${root}/host/src/browser-kernel-host.ts`);
        const [kernel, image] = await Promise.all(['kernel.wasm', 'rootfs.vfs']
            .map(path => fetch(`/@fs${out}/${path}`).then(response => response.arrayBuffer())));
        const states: { state: string; resets: number; delayMs?: number }[] = [];
        const host = new BrowserKernel({
            gpuExecutorUrl: `/@fs${out}/kandelo_gpu_executor32.wasm`,
            gpuTestHooks: { loseContextAfter: loseAfter, everyWorker: true },
            onGpuDeviceState: (state: { state: string; resets: number; delayMs?: number }) => states.push(state),
        });
        const settled = async (count: number) => {
            for (const deadline = Date.now() + 30_000; states.length < count;) {
                if (Date.now() > deadline) throw new Error(`device states: ${JSON.stringify(states)}`);
                await new Promise(resolve => setTimeout(resolve, 10));
            }
        };
        try {
            await host.initFromOwnedImage({ kernelWasm: kernel, vfsImage: image });
            for (let loss = 1; loss <= 4; loss++) {
                const child = await host.spawnFromVfs('/bin/kgpu-egl-robust', ['/bin/kgpu-egl-robust', '1000'],
                    { memoryGroup: { create: { name: 'display', memoryBytes: 512 * 65536, gpu: true, mode: 0o777 }, joinExisting: true }, stdin: new Uint8Array() });
                await child.exit;
                await settled(loss < 4 ? 2 * loss : 2 * loss - 1);
                await (window as unknown as GroupsEnded).groupsEnded(host);
            }
            const down = states.slice(), gpuDown = await host.getGpuStatus();
            await host.restartGpu();
            await settled(down.length + 1);
            return { down, gpuDown, states, gpu: await host.getGpuStatus() };
        } finally {
            await host.destroy();
        }
    }, { root, out, loseAfter: LOSE_AFTER });
    writeFileSync(info.outputPath('device-state.json'), JSON.stringify({ engine: info.project.name, result, pageErrors }, null, 2) + '\n');
    const restarting = { state: 'restarting', delayMs: 100 };
    expect(result.down).toEqual([
        { ...restarting, resets: 1 }, { state: 'up', resets: 1 },
        { ...restarting, resets: 2 }, { state: 'up', resets: 2 },
        { ...restarting, resets: 3 }, { state: 'up', resets: 3 },
        { state: 'down', resets: 4 },
    ]);
    expect(result.states.at(-1)).toEqual({ state: 'up', resets: 4 });
    expect(result.gpuDown).toMatchObject({ state: 'down', resets: 4, workersStarted: 4 });
    // The embedder's restart took the device out of the kernel's limit.
    // Each run's group ended with it, so no group has the GPU: the device
    // waits for the next one, and no fifth worker runs yet.
    expect(result.gpu).toMatchObject({ state: 'parked', resets: 4, workersStarted: 4 });
    expect(pageErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
});

// Slice 6 Task 8 carry-over: the Modeset pane's Restart button, clicked. The
// device goes down as above; the pane's notice (GpuDeviceToast, mounted on
// its own) shows each state the kernel reports, and a real click on Restart
// calls the embedder's `restartGpu()`, after which the kernel reports the
// device up and the notice goes away.
test('restart_button_restarts_the_device', async ({ page }, info) => {
    test.setTimeout(180000);
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await installGroupsEnded(page);
    await page.goto(`/@fs${out}/index.html`);
    await page.evaluate(async ({ root, out, loseAfter }) => {
        const { BrowserKernel } = await import(`/@fs${root}/host/src/browser-kernel-host.ts`);
        const { mountGpuDeviceToast } = await import(`/@fs${root}/apps/browser-demos/test/support/gpu-device-toast-harness.tsx`);
        const [kernel, image] = await Promise.all(['kernel.wasm', 'rootfs.vfs']
            .map(path => fetch(`/@fs${out}/${path}`).then(response => response.arrayBuffer())));
        const container = document.createElement('div');
        document.body.append(container);
        const states: { state: string; resets: number }[] = [];
        let toast: ReturnType<typeof mountGpuDeviceToast> | undefined;
        const host = new BrowserKernel({
            gpuExecutorUrl: `/@fs${out}/kandelo_gpu_executor32.wasm`,
            gpuTestHooks: { loseContextAfter: loseAfter, everyWorker: true },
            onGpuDeviceState: (state: { state: string; resets: number }) => { states.push(state); toast?.show(state as never); },
        });
        toast = mountGpuDeviceToast(container, () => host.restartGpu());
        (window as unknown as { kgpuRestart: unknown }).kgpuRestart = { host, states, toast };
        await host.initFromOwnedImage({ kernelWasm: kernel, vfsImage: image });
        // As device_state_reaches_the_embedder: each run costs one reset,
        // and the next starts once the kernel has restarted the device.
        for (let loss = 1; loss <= 4; loss++) {
            const child = await host.spawnFromVfs('/bin/kgpu-egl-robust', ['/bin/kgpu-egl-robust', '1000'],
                { memoryGroup: { create: { name: 'display', memoryBytes: 512 * 65536, gpu: true, mode: 0o777 }, joinExisting: true }, stdin: new Uint8Array() });
            await child.exit;
            for (const deadline = Date.now() + 30_000; states.length < (loss < 4 ? 2 * loss : 2 * loss - 1);) {
                if (Date.now() > deadline) throw new Error(`device states: ${JSON.stringify(states)}`);
                await new Promise(resolve => setTimeout(resolve, 10));
            }
            await (window as unknown as GroupsEnded).groupsEnded(host);
        }
        if (states.at(-1)?.state !== 'down') throw new Error(`device states: ${JSON.stringify(states)}`);
    }, { root, out, loseAfter: LOSE_AFTER });
    const notice = page.getByTestId('kms-gpu-state');
    await expect(notice).toContainText('GPU stopped after repeated resets');
    await page.getByTestId('kms-gpu-restart').click();
    await expect.poll(() => page.evaluate(() =>
        (window as unknown as { kgpuRestart: { states: { state: string }[] } }).kgpuRestart.states.at(-1)?.state),
    { timeout: 30_000 }).toBe('up');
    await expect(notice).toHaveCount(0);
    const gpu = await page.evaluate(async () => {
        const { host, toast } = (window as unknown as { kgpuRestart: { host: any; toast: { unmount(): void } } }).kgpuRestart;
        try { return await host.getGpuStatus(); } finally { toast.unmount(); await host.destroy(); }
    });
    writeFileSync(info.outputPath('restart-click.json'), JSON.stringify({ engine: info.project.name, gpu, pageErrors }, null, 2) + '\n');
    // As above: up again, and waiting for a group that has the GPU.
    expect(gpu).toMatchObject({ state: 'parked', resets: 4, workersStarted: 4 });
    expect(pageErrors).toEqual([]);
});
