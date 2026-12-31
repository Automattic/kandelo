// A guest starts a program in a memory group the way kandelo-memgroup does:
// create or open the group, make it the caller's exec memory group, and exec.
// The kernel decides the backend at the commit; the host retires the ordinary
// image and starts the committed one as a root of the group.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { KandeloImageFs } from '../../images/vfs/lib/kandelo-image-fs';
import { ensureDirRecursive } from '../../images/vfs/scripts/vfs-image-helpers';
import { resolveBinary } from '../src/shared/binary-resolver';
import { NodeComputer, internals } from '../src/owner/node/computer';
import { sharedMemoryProgramPath } from '../src/program/shared-memory-program';
import { compileSdkFixture } from './support/compile-sdk-fixture';

const MiB = 1024 * 1024;
const digest = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');
let rootfsImage: Uint8Array;
const cleanups: Array<() => void> = [];

beforeAll(async () => {
  const source = (name: string) => new URL(`./fixtures/${name}`, import.meta.url);
  const launcher = compileSdkFixture(source('memgroup-exec.c'));
  const member = compileSdkFixture(source('memgroup-member.c'), [], { forkInstrument: true });
  // The same program with different bytes: it has no grouped build installed.
  const plain = compileSdkFixture(source('memgroup-member.c'), ['-DNO_GROUPED_BUILD=1'], { forkInstrument: true });
  cleanups.push(launcher.cleanup, member.cleanup, plain.cleanup);
  const groupedPath = `${member.programPath}.grouped.wasm`;
  execFileSync(fileURLToPath(new URL('../../sdk/bin/wasm32posix-shared-memory', import.meta.url)),
    [member.programPath, '-o', groupedPath], { stdio: 'pipe' });
  const memberBytes = new Uint8Array(readFileSync(member.programPath));
  const fs = KandeloImageFs.create();
  try {
    fs.mkdir('/tmp', 0o1777); fs.mkdir('/bin', 0o755);
    fs.writeFile('/bin/launcher', new Uint8Array(readFileSync(launcher.programPath)), 0o755);
    fs.writeFile('/bin/member', memberBytes, 0o755);
    fs.writeFile('/bin/plain', new Uint8Array(readFileSync(plain.programPath)), 0o755);
    const variantPath = sharedMemoryProgramPath(digest(memberBytes));
    ensureDirRecursive(fs, variantPath.slice(0, variantPath.lastIndexOf('/')));
    fs.writeFile(variantPath, new Uint8Array(readFileSync(groupedPath)), 0o755);
    rootfsImage = await fs.saveImage();
  } finally { fs.reset(); }
}, 240_000);
afterAll(() => { for (const cleanup of cleanups) cleanup(); });

async function machine(run: (host: NodeComputer, output: { stdout: string; stderr: string; diagnostics: unknown[] }) => Promise<void>) {
  const output = { stdout: '', stderr: '', diagnostics: [] as unknown[] };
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

const launch = async (host: NodeComputer, ...argv: string[]) =>
  (await host.spawn('/bin/launcher', ['launcher', ...argv], { stdin: new Uint8Array() })).exit;

describe('exec into a memory group', () => {
  it('makes a group again as soon as its last program has ended', async () => {
    await machine(async (host, output) => {
      for (let round = 0; round < 6; round++) {
        expect(await launch(host, 'new', 'desktop', '/bin/member'), `round ${round}: ${output.stderr}`).toBe(0);
      }
    });
  }, 120_000);

  it('starts the exec\'d program in the group the caller created, in the same process', async () => {
    await machine(async (host, output) => {
      expect(await launch(host, 'new', 'desktop', '/bin/member'), output.stderr).toBe(0);
      const pid = /launcher pid=(\d+)/.exec(output.stdout)?.[1];
      expect(pid).toBeDefined();
      expect(output.stdout).toContain(`member pid=${pid}\n`);
      expect(output.stdout).toContain('proc image=desktop\n');
      expect(output.stdout).toContain(`parent group name=desktop bytes=${32 * MiB} processes=1 gpu=0 cow=0 allocated=1\n`);
      expect({ stderr: output.stderr, diagnostics: output.diagnostics }).toEqual({ stderr: '', diagnostics: [] });
      // The group ends with its only member and its reservation returns.
      // The kernel does that in a background step after the member's last
      // Worker has retired, so it follows the exit rather than preceding it.
      await expect.poll(() => internals(host).getMemoryGroupUsage(), { timeout: 30_000 }).toEqual([]);
    });
  }, 120_000);

  it('keeps the joined program\'s fork child in the group', async () => {
    await machine(async (host, output) => {
      expect(await launch(host, 'new', 'desktop', '/bin/member', 'fork'), output.stderr).toBe(0);
      expect(output.stdout).toContain(`child group name=desktop bytes=${32 * MiB} processes=2 gpu=0 cow=0 allocated=1\n`);
      expect(output.stdout).toContain('child exit 0\n');
      expect(output.diagnostics).toEqual([]);
    });
  }, 120_000);

  it('refuses a program with no grouped build and leaves the caller running', async () => {
    await machine(async (host, output) => {
      expect(await launch(host, 'new', 'desktop', '/bin/plain')).toBe(3);
      expect(output.stdout).toContain('exec errno=8\nstill-selected 1\n');
      expect(output.stdout).not.toContain('member pid=');
      expect(output.diagnostics).toEqual([]);
    });
  }, 120_000);

  it('creates a posix_spawn child in the caller\'s exec memory group', async () => {
    await machine(async (host, output) => {
      expect(await launch(host, 'spawn', 'desktop', '/bin/member'), output.stderr).toBe(0);
      expect(output.stdout).toContain('proc image=desktop\n');
      expect(output.stdout).toContain(`parent group name=desktop bytes=${32 * MiB} processes=1 gpu=0 cow=0 allocated=1\n`);
      expect(output.stdout).toContain('spawned exit=0 same-pid=0\n');
      // The launcher's own image never moved.
      expect(output.stdout).toContain('launcher own-group=-2\n');
      expect(output.diagnostics).toEqual([]);
    });
  }, 120_000);

  it('runs a member\'s program that has no grouped build as an ordinary process', async () => {
    await machine(async (host, output) => {
      // posix_spawn: the child is ordinary; the parent stays a member.
      expect(await launch(host, 'new', 'desktop', '/bin/member', 'spawn', '/bin/plain'), output.stdout + output.stderr).toBe(0);
      expect(output.stdout).toContain('proc image=desktop\n');
      expect(output.stdout).toContain('proc image=none\n');
      expect(output.stdout).toContain('parent group none (-2)\n');
      expect(output.stdout).toContain('spawned exit 0\n');
      expect(output.stdout).toContain(`after-spawn group name=desktop bytes=${32 * MiB} processes=1 gpu=0 cow=0 allocated=1\n`);
      expect(output.diagnostics).toEqual([]);
    });
    await machine(async (host, output) => {
      // exec: the same process continues outside the group.
      expect(await launch(host, 'new', 'desktop', '/bin/member', 'exec', '/bin/plain'), output.stdout + output.stderr).toBe(0);
      const pid = /launcher pid=(\d+)/.exec(output.stdout)?.[1];
      expect(output.stdout).toContain('proc image=desktop\n');
      expect(output.stdout).toContain('proc image=none\n');
      expect(output.stdout).toContain('parent group none (-2)\n');
      expect(output.stdout.match(new RegExp(`member pid=${pid}\n`, 'g'))).toHaveLength(2);
      expect(output.stdout).not.toContain('exec errno=');
      expect(output.diagnostics).toEqual([]);
      // The group lost its only member and ended.
      await expect.poll(() => internals(host).getMemoryGroupUsage(), { timeout: 30_000 }).toEqual([]);
    });
  }, 180_000);

  it('reports a join of a group that does not exist', async () => {
    await machine(async (host, output) => {
      expect(await launch(host, 'join', 'absent', '/bin/member')).toBe(1);
      expect(output.stdout).toBe('group errno=2\n');
    });
  }, 120_000);

  it('runs two groups on one machine with separate budgets', async () => {
    await machine(async (host, output) => {
      const first = await host.spawn('/bin/launcher', ['launcher', 'new', 'one', '/bin/member', 'hold'], { stdin: 'open' });
      const second = await host.spawn('/bin/launcher', ['launcher', 'new', 'two', '/bin/member', 'hold'], { stdin: 'open' });
      await expect.poll(() => (output.stdout.match(/holding/g) ?? []).length, { timeout: 60_000 }).toBe(2);
      const usage = await internals(host).getMemoryGroupUsage();
      expect(usage).toHaveLength(2);
      expect(new Set(usage.map(group => group.admission.group)).size).toBe(2);
      for (const group of usage) {
        expect(group.admission).toMatchObject({ maximumBytes: 32 * MiB, processes: 1, images: 1 });
        expect(group.backing).toMatchObject({ images: 1, replicas: 1 });
      }
      expect(output.stdout).toContain('proc image=one\n');
      expect(output.stdout).toContain('proc image=two\n');
      // A third group of the same size does not fit the 128 MiB machine
      // budget only if it would exceed it: 3 x 32 MiB fits, 5 would not.
      host.appendStdinData(first.pid, new TextEncoder().encode('x'));
      host.appendStdinData(second.pid, new TextEncoder().encode('x'));
      expect(await first.exit).toBe(0);
      expect(await second.exit).toBe(0);
      await expect.poll(() => internals(host).getMemoryGroupUsage(), { timeout: 30_000 }).toEqual([]);
      expect(output.diagnostics).toEqual([]);
    });
  }, 180_000);
});
