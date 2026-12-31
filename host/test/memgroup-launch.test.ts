// A host-launched root starts in a memory group the kernel creates for it.
// The host only relays the request: the kernel creates the group, decides
// membership and admits the image.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { runCentralizedProgram } from './centralized-test-helper';
import { compileSdkFixture } from './support/compile-sdk-fixture';

const MiB = 1024 * 1024;
let ordinary: ReturnType<typeof compileSdkFixture>;
let groupedPath: string;

beforeAll(() => {
  ordinary = compileSdkFixture(new URL('./fixtures/memgroup-member.c', import.meta.url), [], { forkInstrument: true });
  groupedPath = `${ordinary.programPath}.grouped.wasm`;
  execFileSync(fileURLToPath(new URL('../../sdk/bin/wasm32posix-shared-memory', import.meta.url)),
    [ordinary.programPath, '-o', groupedPath], { stdio: 'pipe' });
}, 180_000);
afterAll(() => ordinary?.cleanup());

const run = (programPath: string, extra: Partial<Parameters<typeof runCentralizedProgram>[0]> = {}) =>
  runCentralizedProgram({
    programPath,
    argv: ['memgroup-member'],
    memoryGroups: { totalBytes: 256 * MiB, maximumGroups: 2 },
    useDefaultRootfs: false,
    timeout: 60_000,
    ...extra,
  });

describe('root launches into kernel-created memory groups', () => {
  it('runs a grouped build in the group the kernel created for it', async () => {
    const result = await run(groupedPath, {
      memoryGroup: { create: { memoryBytes: 64 * MiB, name: 'desktop' } },
    });
    expect(result.stderr).toBe('');
    expect(result.stdout).toMatch(new RegExp(
      '^proc image=desktop\nmember pid=\\d+\n'
      + `parent group name=desktop bytes=${64 * MiB} processes=1 gpu=0 cow=0 allocated=1\n$`));
    expect(result.exitCode).toBe(0);
  }, 90_000);

  it('keeps a fork child in its parent\'s group', async () => {
    const result = await run(groupedPath, {
      argv: ['memgroup-member', 'fork'],
      memoryGroup: { create: { memoryBytes: 64 * MiB, name: 'desktop' } },
    });
    expect(result.stderr).toBe('');
    expect(result.stdout).toContain(`child group name=desktop bytes=${64 * MiB} processes=2 gpu=0 cow=0 allocated=1\n`);
    expect(result.stdout).toContain('child exit 0\n');
    expect(result.exitCode).toBe(0);
  }, 90_000);

  it('runs an ordinary program outside any group', async () => {
    const result = await run(ordinary.programPath);
    expect(result.stdout).toMatch(/^proc image=none\nmember pid=\d+\nparent group none \(-2\)\n$/);
    expect(result.exitCode).toBe(0);
  }, 90_000);

  it('refuses a grouped build with no group, and a group with no grouped build', async () => {
    await expect(run(groupedPath)).rejects.toThrow(/it is built for a memory group, and it was given none/);
    await expect(run(ordinary.programPath, {
      memoryGroup: { create: { memoryBytes: 64 * MiB } },
    })).rejects.toThrow(/no build for a memory group/);
  }, 90_000);

  it('reports the kernel\'s refusal of a group the machine cannot hold', async () => {
    await expect(run(groupedPath, {
      memoryGroup: { create: { memoryBytes: 512 * MiB } },
    })).rejects.toThrow(/its memory group cannot be made/);
    await expect(run(groupedPath, { memoryGroup: { name: 'absent' } }))
      .rejects.toThrow(/it cannot join the memory group absent/);
  }, 90_000);
});
