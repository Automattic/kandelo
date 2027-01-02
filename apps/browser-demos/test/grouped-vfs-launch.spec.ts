import { test, expect } from '../playwright-test';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { createHash } from 'node:crypto';
import { KandeloImageFs } from '../../../images/vfs/lib/kandelo-image-fs';
import { compileSdkFixture } from '../../../host/test/support/compile-sdk-fixture';
import { resolveBinary } from '../../../host/src/shared/binary-resolver';
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from './support/browser-memory-boundary';
const root = resolve(import.meta.dirname, '../../..');
let out: string;
const inputs: Record<string, string> = {};
const fixtures: ReturnType<typeof compileSdkFixture>[] = [];
test.afterEach(async ({ page }, info) => {
    if (!info.title.startsWith('admits live process and pthread cohorts')) return;
    let progress: unknown;
    try { progress = await page.evaluate(() => (globalThis as typeof globalThis & { __kandeloAdmissionProgress?: unknown }).__kandeloAdmissionProgress); }
    catch (error) { progress = { readFailure: String(error) }; }
    writeFileSync(info.outputPath('progress.json'), JSON.stringify({ engine: info.project.name, inputs, progress }, null, 2) + '\n');
});
test.beforeAll(async () => {
    test.setTimeout(180000);
    out = mkdtempSync(join(root, '.scratch/grouped-vfs-launch-'));
    const imageModule = readFileSync(resolveBinary('kandelo_image_module32.wasm'));
    inputs.imageModule = createHash('sha256').update(imageModule).digest('hex');
    const image = KandeloImageFs.create(imageModule);
    try {
        image.mkdir('/tmp', 0o1777);
        image.mkdir('/bin', 0o755);
        for (const name of ['fork', 'pthread', 'executable-identity', 'dri-mapping-fork', 'dri-direct', 'admission', 'inspection']) {
            const fixture = compileSdkFixture(new URL(`../../../host/test/fixtures/${name === 'dri-mapping-fork' ? 'dri-mapping-fork.c' : `grouped-sdk-${name}.c`}`, import.meta.url), [], { forkInstrument: true });
            fixtures.push(fixture);
            const grouped = fixture.programPath + '.grouped.wasm';
            execFileSync(join(root, 'sdk/bin/wasm32-kandelo-shared-memory'), [fixture.programPath, '-o', grouped], { stdio: 'pipe' });
            for (const [arm, path] of [['ordinary', fixture.programPath], ['grouped', grouped]]) {
                const bytes = readFileSync(path);
                image.writeFile(`/bin/${name}-${arm}`, bytes, 0o755);
                inputs[`${name}-${arm}`] = createHash('sha256').update(bytes).digest('hex');
            }
        }
        image.writeFile('/bin/denied', readFileSync(fixtures[0].programPath + '.grouped.wasm'), 0o644);
        const imageBytes = await image.saveImage();
        const kernel = readFileSync(resolveBinary('kernel.wasm'));
        inputs.image = createHash('sha256').update(imageBytes).digest('hex');
        inputs.kernel = createHash('sha256').update(kernel).digest('hex');
        writeFileSync(join(out, 'rootfs.vfs'), imageBytes);
        writeFileSync(join(out, 'kernel.wasm'), kernel);
        writeFileSync(join(out, 'index.html'), '<!doctype html><title>Normal VFS group launch</title>');
    }
    finally {
        image.reset();
    }
});

test('copies live group accounting and unique shared storage through the public browser host', async ({ page }, info) => {
    test.setTimeout(120000);
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    await page.goto(`/@fs${out}/index.html`);
    const result = await page.evaluate(async ({ root, out }) => {
        const { BrowserComputer, internals } = await import(`/@fs${root}/host/src/owner/browser/computer.ts`);
        const { reaped } = await import(`/@fs${root}/host/test/support/grouped-programs.ts`);
        const [kernel, image] = await Promise.all(['kernel.wasm', 'rootfs.vfs']
            .map(path => fetch(`/@fs${out}/${path}`).then(response => response.arrayBuffer())));
        let stdout = '', stderr = ''; const diagnostics: unknown[] = [];
        const host = new BrowserComputer({
            maxProgramMemoryBytes: 128 * 1024 * 1024,
            onStdout: (_pid: number, bytes: Uint8Array) => { stdout += new TextDecoder().decode(bytes); },
            onStderr: (_pid: number, bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); },
            onHostDiagnostic: (event: unknown) => diagnostics.push(event),
        }, {
            kernelMaxPages: 1024,
        });
        try {
            await internals(host).start({ from: image, kernel, transferImage: true });
            const initial = await internals(host).getMemoryGroupUsage();
            const child = await internals(host).spawn('/bin/inspection-grouped', ['inspection'],
                { memoryGroup: { create: { memoryBytes: 2048 * 65536, maximumProcesses: 4, maximumTasks: 8 } }, stdin: 'open' });
            const deadline = performance.now() + 30000;
            while (!stdout.includes('inspection-ready')) {
                if (performance.now() >= deadline) throw Error('Inspection fixture readiness: ' + stderr);
                await new Promise(resolve => setTimeout(resolve, 10));
            }
            const groups = await internals(host).getMemoryGroupUsage();
            const live = groups[0];
            const liveSnapshot = JSON.parse(JSON.stringify(live));
            const reread = (await internals(host).getMemoryGroupUsage())[0];
            const frozen = groups.length === 1 && Object.isFrozen(groups) && Object.isFrozen(live)
                && Object.isFrozen(live!.admission) && Object.isFrozen(live!.backing);
            host.appendStdinData(child.pid, new TextEncoder().encode('x'));
            const code = await child.exit;
            // The group ends with its last member. Its retirement follows
            // the exit, so wait for the computer to list no group.
            let retired = await internals(host).getMemoryGroupUsage();
            for (const until = performance.now() + 10000; retired.length > 0 && performance.now() < until;) {
                await new Promise(resolve => setTimeout(resolve, 20));
                retired = await internals(host).getMemoryGroupUsage();
            }
            const rootRecord = await reaped(internals(host), child.pid) ? null : 'zombie';
            return { initial, live, liveSnapshot, reread, frozen, code, retired, rootRecord, stdout, stderr, diagnostics };
        } finally { await host.destroy(); }
    }, { root, out });
    writeFileSync(info.outputPath('result.json'), JSON.stringify({ engine: info.project.name, inputs, result, pageErrors }, null, 2) + '\n');
    expect(result.initial).toEqual([]);
    expect(result.live?.admission).toMatchObject({ maximumBytes: 2048 * 65536, maximumProcesses: 4, maximumTasks: 8,
        processes: 1, tasks: 1, images: 1, quarantinedTasks: 0 });
    expect(result.live?.backing).toMatchObject({ images: 1, replicas: 1, sharedObjects: 1, sharedBytes: 2 * 65536, sharedImageReferences: 1 });
    // Each read is a new point-in-time snapshot: the blocked read can acquire a
    // pending completion between replies. Earlier copied state must stay intact,
    // while both snapshots describe the same live group and shared storage.
    expect(result.live).toEqual(result.liveSnapshot);
    expect(result.reread?.admission).toEqual(result.live?.admission);
    expect(result.reread?.backing).toMatchObject({ images: 1, replicas: 1, sharedObjects: 1, sharedBytes: 2 * 65536, sharedImageReferences: 1 });
    expect(result.frozen).toBe(true);
    expect(result.code).toBe(0);
    // Every image, replica and shared object retired: the kernel dropped the
    // backing and returned the group's reservation.
    expect(result.retired).toEqual([]);
    expect(result.rootRecord).toBeNull();
    expect(result.stdout).toContain('grouped-sdk-inspection PASS');
    expect(result.stderr).toBe('');
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
});

test('admits live process and pthread cohorts without default count quotas', async ({ page }, info) => {
    test.setTimeout(120000);
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await page.goto(`/@fs${out}/index.html`);
    const result = await page.evaluate(async ({ root, out, trace }) => {
        const { BrowserComputer, internals } = await import(`/@fs${root}/host/src/owner/browser/computer.ts`);
        const { reaped } = await import(`/@fs${root}/host/test/support/grouped-programs.ts`);
        let stdout = '', stderr = '';
        const diagnostics: unknown[] = [];
        const rows: Array<{ arm: string; code: number; stdout: string }> = [];
        const progress = { phase: 'initializing', arm: '', pid: 0, stdout: '', stderr: '', trace: [] as string[],
            rows: [] as Array<{ arm: string; code: number }>, diagnostics: [] as unknown[], state: undefined as unknown };
        // Copied progress only: no inspection RPC or polling that could wake
        // a stalled guest or change the allocator/notification state.
        (globalThis as typeof globalThis & { __kandeloAdmissionProgress?: unknown }).__kandeloAdmissionProgress = progress;
        const host = new BrowserComputer({
            maxProgramMemoryBytes: 128 * 1024 * 1024,
            onStdout: (_pid: number, bytes: Uint8Array) => { stdout += new TextDecoder().decode(bytes); progress.stdout = stdout.slice(-8192); },
            onStderr: (_pid: number, bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); progress.stderr = stderr.slice(-4096); },
            onHostDiagnostic: (event: unknown) => { diagnostics.push(event); progress.diagnostics = diagnostics.slice(-32); },
        }, {
            kernelMaxPages: 1024,
        });
        let unsubscribeTrace: (() => void) | undefined;
        try {
            const [kernel, image] = await Promise.all(['kernel.wasm', 'rootfs.vfs']
                .map(path => fetch(`/@fs${out}/${path}`).then(response => response.arrayBuffer())));
            await internals(host).start({ from: image, kernel, transferImage: true });
            if (trace) unsubscribeTrace = internals(host).subscribeSyscalls(event => {
                progress.trace.push(`${event.t.toFixed(3)} ${event.decoded ?? `[${event.pid}] syscall ${event.nr}`}`);
                if (progress.trace.length > 1024) progress.trace.shift();
            });
            for (const arm of ['ordinary', 'grouped']) {
                progress.arm = arm; progress.phase = 'spawning';
                const start = stdout.length;
                const path = `/bin/admission-${arm}`;
                // The held child cohort exceeds 128 MiB: 512 MiB, as a
                // desktop's group has.
                const child = await internals(host).spawn(path, [path], { stdin: new Uint8Array(),
                    ...(arm === 'grouped' ? { memoryGroup: { create: { memoryBytes: 8192 * 65536 } } } : {}) });
                progress.pid = child.pid; progress.phase = 'awaiting exit';
                const timer = trace ? setTimeout(() => {
                    // Diagnostic-only, one snapshot after a prolonged arm.
                    // Inspection acquires a real pool fence and can perturb
                    // scheduling; a traced pass is not an untraced acceptance.
                    const state: unknown[] = ['usage', 'processes', 'maps'].map(name => ({ name, status: 'pending' }));
                    progress.state = state;
                    [internals(host).getMemoryGroupUsage(), internals(host).enumProcs(), internals(host).readProcMaps(child.pid)].forEach((request, index) => {
                        void request.then(value => { state[index] = { status: 'fulfilled', value }; },
                            error => { state[index] = { status: 'rejected', error: String(error) }; });
                    });
                }, 60000) : undefined;
                let code: number;
                try { code = await child.exit; } finally { if (timer !== undefined) clearTimeout(timer); }
                rows.push({ arm, code, stdout: stdout.slice(start) });
                progress.rows = rows.map(row => ({ arm: row.arm, code: row.code }));
                if (arm === 'grouped' && !await reaped(internals(host), child.pid))
                    throw Error('Completed grouped admission root retained');
            }
            progress.phase = 'completed';
            return { rows, stderr, diagnostics };
        } finally { unsubscribeTrace?.(); progress.phase = 'destroying'; await host.destroy(); progress.phase = 'destroyed'; }
    }, { root, out, trace: process.env.KANDELO_ADMISSION_TRACE === '1' });
    writeFileSync(info.outputPath('result.json'), JSON.stringify({ engine: info.project.name, inputs, result, pageErrors }, null, 2) + '\n');
    expect(result.rows.map(row => [row.arm, row.code])).toEqual([['ordinary', 0], ['grouped', 0]]);
    for (const row of result.rows) expect(row.stdout).toContain('grouped-sdk-admission PASS 26-live-children 66-live-pthreads');
    expect(result.stderr).toBe('');
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
});
test.afterAll(() => {
    for (const fixture of fixtures)
        fixture.cleanup();
    if (out)
        rmSync(out, { recursive: true, force: true });
});
for (const enabled of [false, true])
    test(`normal VFS root and executable identity opt-in=${enabled}`, async ({ page }, info) => {
        test.setTimeout(120000);
        const pageErrors: string[] = [];
        page.on('pageerror', e => pageErrors.push(e.message));
        await page.goto(`/@fs${out}/index.html`);
        const result = await page.evaluate(async ({ enabled, root, out }) => {
            const { BrowserComputer, internals } = await import(`/@fs${root}/host/src/owner/browser/computer.ts`);
            const { reaped } = await import(`/@fs${root}/host/test/support/grouped-programs.ts`);
            let stdout = '', stderr = '';
            const diagnostics: unknown[] = [];
            const exits: unknown[] = [];
            const rejected: unknown[] = [];
            const host = new BrowserComputer({
                maxWorkers: 16,
                maxProgramMemoryBytes: 128 * 1024 * 1024,
                onStdout: (_pid: number, b: Uint8Array) => stdout += new TextDecoder().decode(b),
                onStderr: (_pid: number, b: Uint8Array) => stderr += new TextDecoder().decode(b),
                onHostDiagnostic: (e: unknown) => diagnostics.push(e),
            }, {
                kernelMaxPages: 1024,
            });
            try {
                const base = `/@fs${out}/`;
                const [kernel, image] = await Promise.all([fetch(base + 'kernel.wasm').then(r => r.arrayBuffer()), fetch(base + 'rootfs.vfs').then(r => r.arrayBuffer())]);
                await internals(host).start({ from: image, kernel, transferImage: true });
                for (let round = 0; round < 3; round++) {
                    try {
                        await host.spawn('/bin/denied', ['/bin/denied', 'grouped'], { stdin: new Uint8Array() });
                        throw Error('non-executable program ran');
                    }
                    catch (e) {
                        const text = String(e);
                        if (!text.includes('errno 13'))
                            throw e;
                        rejected.push({ kind: 'permission', round });
                    }
                    for (const name of ['fork', 'pthread', 'executable-identity'])
                        for (const arm of ['ordinary', 'grouped']) {
                            const path = `/bin/${name}-${arm}`, args = name === 'executable-identity' ? [path, path] : [path, arm];
                            if (!enabled && arm === 'grouped') {
                                try {
                                    await host.spawn(path, args, { stdin: new Uint8Array() });
                                    throw Error('grouped binary ran outside a memory group');
                                }
                                catch (e) {
                                    if (!String(e).includes('errno 8'))
                                        throw e;
                                    rejected.push({ kind: 'no-group', name, round });
                                }
                                continue;
                            }
                            const child = await internals(host).spawn(path, args, { stdin: new Uint8Array(), env: ['PATH=/bin'],
                                ...(arm === 'grouped' ? { memoryGroup: { create: { memoryBytes: 2048 * 65536, maximumProcesses: 8, maximumTasks: 16 } } } : {}) });
                            const code = await child.exit;
                            if (code !== 0)
                                throw Error(JSON.stringify({ path, code, stdout, stderr, diagnostics }));
                            if (arm === 'grouped' && !await reaped(internals(host), child.pid))
                                throw Error('completed grouped root record retained');
                            exits.push({ path, code, pid: child.pid });
                        }
                }
                return { stdout, stderr, diagnostics, exits, rejected };
            }
            finally {
                await host.destroy();
            }
        }, { enabled, root, out });
        writeFileSync(info.outputPath('result.json'), JSON.stringify({ engine: info.project.name, enabled, inputs, result, pageErrors }, null, 2) + '\n');
        expect(result.exits).toHaveLength(enabled ? 18 : 9);
        expect(result.rejected).toHaveLength(enabled ? 3 : 12);
        expect(result.stdout).toContain('grouped-sdk-fork PASS');
        expect(result.stdout).toContain('grouped-sdk-pthread PASS');
        expect(result.stdout).toContain('grouped-sdk-executable-identity PASS');
        expect(result.stderr).toBe('');
        expect(result.diagnostics).toEqual([]);
        expect(pageErrors).toEqual([]);
    });

test('rolls back initial grouped allocation refusals and preserves ordinary execution', async ({ page }, info) => {
    test.setTimeout(120000);
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await page.goto(`/@fs${out}/index.html`);
    const result = await page.evaluate(async ({ root, out }) => {
        const { BrowserComputer, internals } = await import(`/@fs${root}/host/src/owner/browser/computer.ts`);
        let stdout = '', stderr = '';
        const diagnostics: unknown[] = [];
        let refused = 0;
        const host = new BrowserComputer({
            maxWorkers: 16,
            maxProgramMemoryBytes: 128 * 1024 * 1024,
            onStdout: (_pid: number, bytes: Uint8Array) => { stdout += new TextDecoder().decode(bytes); },
            onStderr: (_pid: number, bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); },
            onHostDiagnostic: (event: unknown) => diagnostics.push(event),
        }, {
            kernelMaxPages: 1024,
        });
        try {
            const base = `/@fs${out}/`;
            const [kernel, image] = await Promise.all(['kernel.wasm', 'rootfs.vfs']
                .map(path => fetch(base + path).then(response => response.arrayBuffer())));
            await internals(host).start({ from: image, kernel, transferImage: true });
            for (let attempt = 0; attempt < 16; attempt++) {
                try {
                    // A group too small for the image: its creation succeeds
                    // and the image's allocation is refused.
                    await internals(host).spawn('/bin/fork-grouped', ['grouped', 'grouped'], { stdin: new Uint8Array(),
                        memoryGroup: { create: { memoryBytes: 2 * 65536, maximumProcesses: 1, maximumTasks: 1 } } });
                    throw Error('grouped image unexpectedly fit');
                } catch (error) {
                    if (!String(error).includes('no place for the program (errno 12)')) throw error;
                    refused++;
                }
                const live = (await internals(host).enumProcs()).filter((process: { pid: number }) => process.pid !== 1);
                if (live.length) throw Error('failed grouped root retained: ' + JSON.stringify(live));
            }
            const child = await host.spawn('/bin/fork-ordinary', ['ordinary', 'ordinary'], { stdin: new Uint8Array() });
            const code = await child.exit;
            return { refused, code, stdout, stderr, diagnostics };
        } finally { await host.destroy(); }
    }, { root, out });
    writeFileSync(info.outputPath('result.json'), JSON.stringify({ engine: info.project.name, inputs, result, pageErrors }, null, 2) + '\n');
    expect(result.refused).toBe(16);
    expect(result.code).toBe(0);
    expect(result.stdout).toContain('grouped-sdk-fork PASS');
    expect(result.stderr).toBe('');
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
});


test('runs public browser DRM fork and direct-alias controls through normal VFS launch', async ({page}, info) => {
    test.setTimeout(120000);
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await page.goto(`/@fs${out}/index.html`);
    const result = await page.evaluate(async ({root, out}) => {
        const {BrowserComputer, internals} = await import(`/@fs${root}/host/src/owner/browser/computer.ts`);
        const { reaped } = await import(`/@fs${root}/host/test/support/grouped-programs.ts`);
        let stdout = '', stderr = ''; const diagnostics: unknown[] = [], rows: any[] = [];
        const host = new BrowserComputer({
            maxWorkers: 16,
            maxProgramMemoryBytes: 128 * 1024 * 1024,
            onStdout: (_pid: number, bytes: Uint8Array) => { stdout += new TextDecoder().decode(bytes); },
            onStderr: (_pid: number, bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); },
            onHostDiagnostic: (event: unknown) => diagnostics.push(event),
        }, {
            kernelMaxPages: 1024,
        });
        try {
            const base = `/@fs${out}/`;
            const [kernel, image] = await Promise.all(['kernel.wasm', 'rootfs.vfs']
                .map(path => fetch(base + path).then(response => response.arrayBuffer())));
            await internals(host).start({ from: image, kernel, transferImage: true });
            // Ordinary processes are refused at allocation. Direct aliases
            // and forked mappings exercise the supported memory-group path.
            for (const [probe, arm] of [
                ['dri-mapping-fork', 'ordinary'], ['dri-mapping-fork', 'grouped'], ['dri-direct', 'grouped'],
            ]) {
                const path = `/bin/${probe}-${arm}`, beforeOut = stdout.length, beforeErr = stderr.length;
                const argv = arm === 'ordinary' ? [path, '--require-dumb-refusal'] : [path];
                // A dumb buffer belongs to a member of the group the GPU serves.
                const child = await internals(host).spawn(path, argv, {stdin: new Uint8Array(), env: ['PATH=/bin'],
                    ...(arm === 'grouped' ? {memoryGroup: {create: {memoryBytes: 2048 * 65536, maximumProcesses: 8, maximumTasks: 16, gpu: true}}} : {})});
                const code = await child.exit;
                const row = {probe, arm, code, stdout: stdout.slice(beforeOut), stderr: stderr.slice(beforeErr)};
                rows.push(row);
                if (code !== 0) throw Error(JSON.stringify({rows, diagnostics}));
                if (arm === 'grouped' && !await reaped(internals(host), child.pid))
                    throw Error('Grouped DRM root retained after exit');
            }
            return {rows, diagnostics};
        } finally {await host.destroy();}
    }, {root, out});
    writeFileSync(info.outputPath('result.json'), JSON.stringify({engine: info.project.name, inputs, result, pageErrors}, null, 2) + '\n');
    expect(result.rows.map(row => [row.probe, row.arm, row.code])).toEqual([
        ['dri-mapping-fork', 'ordinary', 0], ['dri-mapping-fork', 'grouped', 0], ['dri-direct', 'grouped', 0],
    ]);
    for (const row of result.rows) {
        expect(row.stderr).toBe('');
        if (row.arm === 'ordinary') expect(row.stdout).toContain('OK dumb buffer creation requires a memory group');
        else if (row.probe === 'dri-mapping-fork') expect(row.stdout).toContain('OK fixed PRIME replacement preserves alias storage across fork');
        else expect(row.stdout).toContain('grouped-sdk-dri-direct PASS');
    }
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
});
