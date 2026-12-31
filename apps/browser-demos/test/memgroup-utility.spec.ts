// kandelo-memgroup on the browser host, in each engine: the package's own
// program creates or joins a memory group and execs its target into it, and
// a member's program with no build for memory groups leaves the group again.
// Every launch is an ordinary `spawn` of the utility by path, as a
// terminal command is; nothing tells the host which group to use.
//
// WHY a browser spec: host/test/memgroup-utility.test.ts proves the same on
// Node. An exec into a group retires the ordinary image and starts a grouped
// root for the same process, and an exec out of one does the reverse; each
// host's kernel worker entry carries that out with its own Workers.
import { test, expect } from '../playwright-test';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { KandeloImageFs } from '../../../images/vfs/lib/kandelo-image-fs';
import { ensureDirRecursive } from '../../../images/vfs/scripts/vfs-image-helpers';
import { resolveBinary } from '../../../host/src/shared/binary-resolver';
import { sharedMemoryProgramPath } from '../../../host/src/program/shared-memory-program';
import { extractZipEntry, parseZipCentralDirectory } from '../../../images/vfs/lib/zip';
import { compileSdkFixture } from '../../../host/test/support/compile-sdk-fixture';
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from './support/browser-memory-boundary';

const root = resolve(import.meta.dirname, '../../..');
const MiB = 1024 * 1024;
const UTILITY = '/usr/bin/kandelo-memgroup';
const digest = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');
let out: string;
const cleanups: Array<() => void> = [];

test.beforeAll(async () => {
    test.setTimeout(240000);
    mkdirSync(join(root, '.scratch'), { recursive: true });
    out = mkdtempSync(join(root, '.scratch/memgroup-utility-'));
    const source = new URL('../../../host/test/fixtures/memgroup-member.c', import.meta.url);
    const member = compileSdkFixture(source, [], { forkInstrument: true });
    // The same program with different bytes: it has no grouped build installed.
    const plain = compileSdkFixture(source, ['-DNO_GROUPED_BUILD=1'], { forkInstrument: true });
    cleanups.push(member.cleanup, plain.cleanup);
    const groupedMember = `${member.programPath}.grouped.wasm`;
    execFileSync(join(root, 'sdk/bin/wasm32posix-shared-memory'), [member.programPath, '-o', groupedMember], { stdio: 'pipe' });
    const archive = new Uint8Array(readFileSync(resolveBinary('programs/kandelo-memgroup/kandelo-memgroup-shared.zip')));
    const entries = parseZipCentralDirectory(archive);
    expect(entries.map(entry => entry.fileName)).toEqual(['program.wasm']);
    const image = KandeloImageFs.create(readFileSync(resolveBinary('kandelo_image_module32.wasm')));
    const install = (path: string, ordinary: Uint8Array, grouped: Uint8Array) => {
        image.writeFile(path, ordinary, 0o755);
        const variant = sharedMemoryProgramPath(digest(ordinary));
        ensureDirRecursive(image, variant.slice(0, variant.lastIndexOf('/')));
        image.writeFile(variant, grouped, 0o755);
    };
    try {
        for (const path of ['/tmp', '/bin', '/usr', '/usr/bin']) image.mkdir(path, path === '/tmp' ? 0o1777 : 0o755);
        // The package's two outputs, where an image installs them.
        install(UTILITY, new Uint8Array(readFileSync(resolveBinary('programs/kandelo-memgroup/kandelo-memgroup.wasm'))),
            extractZipEntry(archive, entries[0]!));
        install('/bin/member', new Uint8Array(readFileSync(member.programPath)), new Uint8Array(readFileSync(groupedMember)));
        image.writeFile('/bin/plain', new Uint8Array(readFileSync(plain.programPath)), 0o755);
        writeFileSync(join(out, 'rootfs.vfs'), await image.saveImage());
    } finally {
        image.reset();
    }
    writeFileSync(join(out, 'kernel.wasm'), readFileSync(resolveBinary('kernel.wasm')));
    writeFileSync(join(out, 'index.html'), '<!doctype html><title>kandelo-memgroup</title>');
});
test.afterAll(() => {
    for (const cleanup of cleanups) cleanup();
    if (out) rmSync(out, { recursive: true, force: true });
});

type Run = { argv: string[]; code: number; stdout: string; stderr: string; groupsAfter: number };

/** Boot one BrowserComputer in the page and run the utility once per argument
 * list, in order. After each run the machine's groups are read once it lists
 * none or ten seconds have passed: a group ends with its last member, and
 * its retirement follows the exit. */
async function machine(page: import('@playwright/test').Page, commands: string[][]): Promise<{ runs: Run[]; diagnostics: unknown[] }> {
    return await page.evaluate(async ({ root, out, commands, utility, total }) => {
        const { BrowserComputer, internals } = await import(`/@fs${root}/host/src/owner/browser/computer.ts`);
        const [kernel, image] = await Promise.all(['kernel.wasm', 'rootfs.vfs']
            .map(path => fetch(`/@fs${out}/${path}`).then(response => response.arrayBuffer())));
        let stdout = '', stderr = '';
        const diagnostics: unknown[] = [];
        const host = new BrowserComputer({
            maxProgramMemoryBytes: 128 * 1024 * 1024,
            onStdout: (_pid: number, bytes: Uint8Array) => { stdout += new TextDecoder().decode(bytes); },
            onStderr: (_pid: number, bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); },
            onHostDiagnostic: (event: unknown) => diagnostics.push(event),
        }, {
            kernelMaxPages: 1024,
            memoryGroups: { totalBytes: total, maximumGroups: 3 },
        });
        const runs: Run[] = [];
        try {
            await internals(host).start({ from: image, kernel, transferImage: true });
            for (const argv of commands) {
                stdout = ''; stderr = '';
                const child = await host.spawn(utility, ['kandelo-memgroup', ...argv],
                    { stdin: new Uint8Array(), env: ['PATH=/usr/bin:/bin'] });
                const code = await child.exit;
                let groups = await internals(host).getMemoryGroupUsage();
                for (const until = performance.now() + 10000; groups.length > 0 && performance.now() < until;) {
                    await new Promise(resolve => setTimeout(resolve, 20));
                    groups = await internals(host).getMemoryGroupUsage();
                }
                runs.push({ argv, code, stdout, stderr, groupsAfter: groups.length });
            }
        } finally {
            await host.destroy();
        }
        return { runs, diagnostics };
    }, { root, out, commands, utility: UTILITY, total: 128 * MiB });
}

async function open(page: import('@playwright/test').Page): Promise<string[]> {
    const pageErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    await page.goto(`/@fs${out}/index.html`);
    return pageErrors;
}

test('creates and joins memory groups and starts programs in them', async ({ page }, info) => {
    test.setTimeout(240000);
    const pageErrors = await open(page);
    const result = await machine(page, [
        // A new group for one program: the exec into the group.
        ['--new', '--name', 'desktop', '--memory', '32M', '--', '/bin/member'],
        // Create, then join from a member: the second program is a second member.
        ['-n', 'desktop', '--create', '--memory', '32M', '--', '/bin/member', 'spawn',
            UTILITY, '-n', 'desktop', '--create', '--memory', '16M', '--', '/bin/member'],
        // A member's fork child stays in the group.
        ['--new', '--name', 'desktop', '--memory', '32M', '--', '/bin/member', 'fork'],
        // The listing, from a member.
        ['--new', '--name', 'build', '--memory', '32M', '--', '/bin/member', 'spawn', UTILITY, '--list'],
    ]);
    writeFileSync(info.outputPath('result.json'), JSON.stringify({ engine: info.project.name, result, pageErrors }, null, 2) + '\n');
    const [created, joined, forked, listed] = result.runs;
    for (const run of result.runs) {
        expect(run.code, JSON.stringify(run)).toBe(0);
        expect(run.stderr, JSON.stringify(run)).toBe('');
        // Each run's group ended with its last member.
        expect(run.groupsAfter, JSON.stringify(run)).toBe(0);
    }
    const first = `parent group name=desktop bytes=${32 * MiB} processes=1 gpu=0 cow=0 allocated=1\n`;
    expect(created.stdout).toContain('proc image=desktop\n');
    expect(created.stdout).toContain(first);
    expect(joined.stdout).toContain(first);
    // The joined group kept the attributes it was created with.
    expect(joined.stdout).toContain(`parent group name=desktop bytes=${32 * MiB} processes=2 gpu=0 cow=0 allocated=1\n`);
    expect(joined.stdout).toContain('spawned exit 0\n');
    expect(forked.stdout).toContain(`child group name=desktop bytes=${32 * MiB} processes=2 gpu=0 cow=0 allocated=1\n`);
    expect(forked.stdout).toContain('child exit 0\n');
    expect(listed.stdout).toContain('machine: 32M of 128M reserved, 1 of 3 groups\n');
    expect(listed.stdout).toMatch(/^ +\d+  build +open +32M /m);
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
});

test('runs a member\'s program that has no grouped build outside the group, and refuses to start one in a group', async ({ page }, info) => {
    test.setTimeout(240000);
    const pageErrors = await open(page);
    const result = await machine(page, [
        // posix_spawn of an ungrouped program: an ordinary child.
        ['--new', '--name', 'desktop', '--memory', '32M', '--', '/bin/member', 'spawn', '/bin/plain'],
        // exec of an ungrouped program: the process leaves the group.
        ['--new', '--name', 'desktop', '--memory', '32M', '--', '/bin/member', 'exec', '/bin/plain'],
        // Asking to start one in a group is an error, and nothing starts.
        ['--new', '--', '/bin/plain'],
        ['-n', 'absent', '--', '/bin/member'],
    ]);
    writeFileSync(info.outputPath('result.json'), JSON.stringify({ engine: info.project.name, result, pageErrors }, null, 2) + '\n');
    const [spawned, execed, refused, absent] = result.runs;
    for (const run of [spawned, execed]) {
        expect(run.code, JSON.stringify(run)).toBe(0);
        expect(run.stderr, JSON.stringify(run)).toBe('');
        expect(run.stdout).toContain(`parent group name=desktop bytes=${32 * MiB} processes=1 gpu=0 cow=0 allocated=1\n`);
        // The program with no grouped build reports that it is in no group.
        expect(run.stdout).toContain('proc image=none\n');
        expect(run.stdout).toMatch(/parent group none \(-\d+\)\n/);
        expect(run.groupsAfter, JSON.stringify(run)).toBe(0);
    }
    expect(spawned.stdout).toContain('spawned exit 0\n');
    // The exec replaced the member in the same process.
    const pids = [...execed.stdout.matchAll(/member pid=(\d+)/g)].map(match => match[1]);
    expect(pids).toHaveLength(2);
    expect(pids[1]).toBe(pids[0]);
    expect(refused.code).toBe(126);
    expect(refused.stderr).toContain('/bin/plain: this program has no build for memory groups, so it cannot run in one.');
    expect(refused.stdout).toBe('');
    expect(absent.code).toBe(125);
    expect(absent.stderr).toBe('kandelo-memgroup: cannot join group absent: no such group\n');
    for (const run of [refused, absent]) expect(run.groupsAfter, JSON.stringify(run)).toBe(0);
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
});
