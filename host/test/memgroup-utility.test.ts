// The kandelo-memgroup package's own program, run in a guest: it creates or
// joins a group, makes it the exec memory group and execs its target. Every
// launch here is an ordinary `spawn` of the utility, as a terminal
// command is; nothing tells the host which group to use.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { KandeloImageFs } from '../../images/vfs/lib/kandelo-image-fs';
import { ensureDirRecursive } from '../../images/vfs/scripts/vfs-image-helpers';
import { resolveBinary, tryResolveBinary } from '../src/shared/binary-resolver';
import { NodeComputer, internals } from '../src/owner/node/computer';
import { sharedMemoryProgramPath } from '../src/program/shared-memory-program';
import { extractZipEntry, parseZipCentralDirectory } from '../../images/vfs/lib/zip';
import { compileSdkFixture } from './support/compile-sdk-fixture';

const MiB = 1024 * 1024;
const UTILITY = '/usr/bin/kandelo-memgroup';
/** The utility's own failure status; 126 and 127 are its program's, as for `env`. */
const FAILED = 125;
const digest = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');
const utilityPath = tryResolveBinary('programs/kandelo-memgroup/kandelo-memgroup.wasm');
const utilitySharedPath = tryResolveBinary('programs/kandelo-memgroup/kandelo-memgroup-shared.zip');
const built = utilityPath !== null && utilitySharedPath !== null;
let rootfsImage: Uint8Array;
const cleanups: Array<() => void> = [];

function installWithGroupedBuild(fs: KandeloImageFs, path: string, ordinary: Uint8Array, grouped: Uint8Array) {
  fs.writeFile(path, ordinary, 0o755);
  const variant = sharedMemoryProgramPath(digest(ordinary));
  ensureDirRecursive(fs, variant.slice(0, variant.lastIndexOf('/')));
  fs.writeFile(variant, grouped, 0o755);
}

beforeAll(async () => {
  if (!built) return;
  const source = new URL('./fixtures/memgroup-member.c', import.meta.url);
  const member = compileSdkFixture(source, [], { forkInstrument: true });
  // The same program with different bytes: it has no grouped build installed.
  const plain = compileSdkFixture(source, ['-DNO_GROUPED_BUILD=1'], { forkInstrument: true });
  cleanups.push(member.cleanup, plain.cleanup);
  const groupedMember = `${member.programPath}.grouped.wasm`;
  execFileSync(fileURLToPath(new URL('../../sdk/bin/wasm32posix-shared-memory', import.meta.url)),
    [member.programPath, '-o', groupedMember], { stdio: 'pipe' });
  const archive = new Uint8Array(readFileSync(utilitySharedPath!));
  const entries = parseZipCentralDirectory(archive);
  expect(entries.map(entry => entry.fileName)).toEqual(['program.wasm']);
  const fs = KandeloImageFs.create();
  try {
    for (const path of ['/tmp', '/bin', '/usr', '/usr/bin']) fs.mkdir(path, path === '/tmp' ? 0o1777 : 0o755);
    // The package's two outputs, where an image installs them.
    installWithGroupedBuild(fs, UTILITY, new Uint8Array(readFileSync(utilityPath!)), extractZipEntry(archive, entries[0]!));
    installWithGroupedBuild(fs, '/bin/member', new Uint8Array(readFileSync(member.programPath)),
      new Uint8Array(readFileSync(groupedMember)));
    fs.writeFile('/bin/plain', new Uint8Array(readFileSync(plain.programPath)), 0o755);
    rootfsImage = await fs.saveImage();
  } finally { fs.reset(); }
}, 240_000);
afterAll(() => { for (const cleanup of cleanups) cleanup(); });

interface Output { stdout: string; stderr: string; diagnostics: unknown[] }

async function machine(run: (host: NodeComputer, output: Output) => Promise<void>) {
  const output: Output = { stdout: '', stderr: '', diagnostics: [] };
  const host = new NodeComputer({
    maxProgramMemoryBytes: 128 * 1024 * 1024,
    onStdout: (_pid, bytes) => { output.stdout += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { output.stderr += new TextDecoder().decode(bytes); },
    onHostDiagnostic: event => output.diagnostics.push(event),
  }, {
    kernelMaxPages: 1024,
    memoryGroups: { totalBytes: 128 * MiB, maximumGroups: 3 },
  });
  try {
    await host.start({
      from: rootfsImage,
      kernel: Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer,
    });
    await run(host, output);
  } finally { await host.destroy(); }
}

/** Run the utility as a terminal would: an ordinary process, by path. */
const memgroup = async (host: NodeComputer, ...argv: string[]) =>
  (await host.spawn(UTILITY, ['kandelo-memgroup', ...argv], { stdin: new Uint8Array(), env: ['PATH=/usr/bin:/bin'] })).exit;

describe.skipIf(!built)('kandelo-memgroup in a guest', () => {
  it('creates a group and starts a program in it', async () => {
    await machine(async (host, output) => {
      expect(await memgroup(host, '--new', '--name', 'desktop', '--memory', '32M', '--', '/bin/member'), output.stderr).toBe(0);
      expect(output.stdout).toContain('proc image=desktop\n');
      expect(output.stdout).toContain(`parent group name=desktop bytes=${32 * MiB} processes=1 gpu=0 cow=0 allocated=1\n`);
      expect({ stderr: output.stderr, diagnostics: output.diagnostics }).toEqual({ stderr: '', diagnostics: [] });
      // The group ended with its only member.
      await expect.poll(() => internals(host).getMemoryGroupUsage(), { timeout: 30_000 }).toEqual([]);
    });
  }, 120_000);

  it('finds the program on PATH and uses the default budget', async () => {
    await machine(async (host, output) => {
      expect(await memgroup(host, '--new', '--', 'member'), output.stderr).toBe(0);
      expect(output.stdout).toContain(`parent group name= bytes=${64 * MiB} processes=1 gpu=0 cow=0 allocated=1\n`);
      expect(output.diagnostics).toEqual([]);
    });
  }, 120_000);

  it('joins the named group, or creates it when it does not exist', async () => {
    await machine(async (host, output) => {
      // The first --create creates "desktop". Its program starts the utility
      // again with --create and other attributes: that one joins the live
      // group, whose attributes do not change, and its program is a second
      // member.
      expect(await memgroup(host, '-n', 'desktop', '--create', '--memory', '32M', '--', '/bin/member', 'spawn',
        UTILITY, '-n', 'desktop', '--create', '--memory', '16M', '--', '/bin/member'), output.stderr).toBe(0);
      expect(output.stdout).toContain(`parent group name=desktop bytes=${32 * MiB} processes=1 gpu=0 cow=0 allocated=1\n`);
      expect(output.stdout).toContain(`parent group name=desktop bytes=${32 * MiB} processes=2 gpu=0 cow=0 allocated=1\n`);
      expect(output.stdout).toContain('spawned exit 0\n');
      expect({ stderr: output.stderr, diagnostics: output.diagnostics }).toEqual({ stderr: '', diagnostics: [] });
      // Once that group has ended, the same command creates it again.
      await expect.poll(() => internals(host).getMemoryGroupUsage(), { timeout: 30_000 }).toEqual([]);
      output.stdout = '';
      expect(await memgroup(host, '-n', 'desktop', '--create', '--memory', '16M', '--', '/bin/member'), output.stderr).toBe(0);
      expect(output.stdout).toContain(`parent group name=desktop bytes=${16 * MiB} processes=1 gpu=0 cow=0 allocated=1\n`);
    });
  }, 180_000);

  it('joins by name only a group that exists', async () => {
    await machine(async (host, output) => {
      expect(await memgroup(host, '-n', 'desktop', '--', '/bin/member')).toBe(FAILED);
      expect(output.stderr).toBe('kandelo-memgroup: cannot join group desktop: no such group\n');
      expect(output.stdout).toBe('');
      // A member starts another program in its own group by name.
      output.stderr = '';
      expect(await memgroup(host, '--new', '--name', 'desktop', '--memory', '32M', '--', '/bin/member', 'spawn',
        UTILITY, '-n', 'desktop', '--', '/bin/member'), output.stderr).toBe(0);
      expect(output.stdout).toContain(`parent group name=desktop bytes=${32 * MiB} processes=2 gpu=0 cow=0 allocated=1\n`);
      expect(output.stderr).toBe('');
    });
  }, 180_000);

  it('lists the machine\'s groups and their members', async () => {
    await machine(async (host, output) => {
      expect(await memgroup(host, '--list'), output.stderr).toBe(0);
      expect(output.stdout).toBe('machine: 0 of 128M reserved, 0 of 3 groups\n');
      output.stdout = '';
      expect(await memgroup(host, '--new', '--name', 'build', '--memory', '32M', '--', '/bin/member', 'spawn', UTILITY, '--list'),
        output.stderr).toBe(0);
      const pid = /member pid=(\d+)/.exec(output.stdout)?.[1];
      expect(pid).toBeDefined();
      expect(output.stdout).toContain('machine: 32M of 128M reserved, 1 of 3 groups\n');
      // id, name, state, budget, bytes in use, flags, member pids. The
      // listing utility is itself a member while it runs: it has a grouped
      // build, so its parent's group continues in it.
      expect(output.stdout).toMatch(new RegExp(`^ +\\d+  build +open +32M +\\S+ +-? +${pid} \\d+$`, 'm'));
      expect(output.diagnostics).toEqual([]);
    });
  }, 120_000);

  it('creates a copy-on-write group only when asked', async () => {
    await machine(async (host, output) => {
      expect(await memgroup(host, '--new', '--name', 'cow', '--memory', '32M', '--copy-on-write', '--',
        '/bin/member', 'spawn', UTILITY, '--list'), output.stderr).toBe(0);
      expect(output.stdout).toContain(`parent group name=cow bytes=${32 * MiB} processes=1 gpu=0 cow=1 allocated=1\n`);
      expect(output.stdout).toMatch(/^ +\d+  cow +open +32M +\S+ +copy-on-write +\d+ \d+$/m);
      expect(output.diagnostics).toEqual([]);
    });
  }, 120_000);

  it('says why a program cannot start in a group, and starts nothing', async () => {
    await machine(async (host, output) => {
      expect(await memgroup(host, '--new', '--', '/bin/plain')).toBe(126);
      expect(output.stderr).toContain('/bin/plain: this program has no build for memory groups, so it cannot run in one.');
      expect(output.stdout).toBe('');
      output.stderr = '';
      expect(await memgroup(host, '--new', '--', '/bin/absent')).toBe(127);
      expect(output.stderr).toContain('/bin/absent: no such program');
      output.stderr = '';
      // More than the machine has.
      expect(await memgroup(host, '--new', '--memory', '1G', '--', '/bin/member')).toBe(FAILED);
      expect(output.stderr).toContain('cannot create the group: the machine does not have that much group memory free');
      expect(output.stdout).toBe('');
      // Each refused launch left no group behind.
      await expect.poll(() => internals(host).getMemoryGroupUsage(), { timeout: 30_000 }).toEqual([]);
    });
  }, 120_000);

  it('runs a member\'s ungrouped program as an ordinary process', async () => {
    await machine(async (host, output) => {
      expect(await memgroup(host, '--new', '--name', 'desktop', '--memory', '32M', '--', '/bin/member', 'spawn', '/bin/plain'),
        output.stderr).toBe(0);
      expect(output.stdout).toContain(`parent group name=desktop bytes=${32 * MiB} processes=1 gpu=0 cow=0 allocated=1\n`);
      // The child has no grouped build: it is outside every group.
      expect(output.stdout).toContain('proc image=none\n');
      expect(output.stdout).toMatch(/parent group none \(-\d+\)\n/);
      expect(output.stdout).toContain('spawned exit 0\n');
      expect(output.diagnostics).toEqual([]);
    });
  }, 120_000);

  it('stops a group by name', async () => {
    await machine(async (host, output) => {
      const held = await host.spawn(UTILITY, ['kandelo-memgroup', '--new', '--name', 'desktop', '--memory', '32M',
        '--', '/bin/member', 'hold'], { stdin: "open" }).then(({ pid, exit }) => { return { pid, exit }; });
      await expect.poll(() => output.stdout, { timeout: 60_000 }).toContain('holding\n');
      expect(await memgroup(host, '--kill', 'desktop'), output.stderr).toBe(0);
      expect(await held.exit).toBe(128 + 9);
      await expect.poll(() => internals(host).getMemoryGroupUsage(), { timeout: 30_000 }).toEqual([]);
      expect(await memgroup(host, '--kill', 'desktop')).toBe(FAILED);
      expect(output.stderr).toContain('cannot stop group desktop: no such group');
    });
  }, 120_000);
});
