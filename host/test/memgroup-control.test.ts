// kandelo.memgroup.v1 across the kernel/host boundary: an ordinary program
// built by the SDK creates, opens, selects, inspects and stops a memory group
// through the real import, and reads the kernel's procfs views of it.
import { afterAll, beforeAll, expect, it } from 'vitest';
import { runCentralizedProgram } from './centralized-test-helper';
import { compileSdkFixture } from './support/compile-sdk-fixture';

let fixture: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  fixture = compileSdkFixture(new URL('./fixtures/memgroup-control.c', import.meta.url));
}, 120_000);
afterAll(() => fixture?.cleanup());

const MiB = 1024 * 1024;

it('lets a guest create, open, inspect and stop a memory group', async () => {
  const result = await runCentralizedProgram({
    programPath: fixture.programPath,
    argv: ['memgroup-control'],
    memoryGroups: { totalBytes: 64 * MiB, maximumGroups: 2 },
    useDefaultRootfs: false,
    timeout: 30_000,
  });
  expect(result.stderr).toBe('');
  expect(result.exitCode).toBe(0);
  const out = result.stdout;
  // 1 MiB + 1 byte rounds up to the next 64 KiB granule.
  const reserved = MiB + 65536;
  for (const line of [
    'create ok',
    'cloexec 1',
    'duplicate-name -17',
    `stat 0 name=probe bytes=${reserved} allocated=0 state=0 rights=7 mode=750 processes=0`,
    'fstat 0 mode=750',
    'read -1 errno=22',
    'open-by-name ok',
    'open-by-id ok',
    'open-missing -2',
    'set-exec-without-join -13',
    'bad-size -22',
    'bad-op -22',
    'set-exec 0',
    'clear-exec 0',
    'kill-without-admin -13',
    'kill 0',
    'state-after-kill 1',
    'open-after-close -2',
  ]) expect(out).toContain(`${line}\n`);

  const computer = out.split('--- /proc/kandelo/memgroups/computer\n');
  expect(computer).toHaveLength(3);
  expect(computer[1]).toContain(`TotalBytes:\t${64 * MiB}\nReservedBytes:\t${reserved}\nGroups:\t1\nMaxGroups:\t2\n`);
  // The reservation returned when the group ended.
  expect(computer[2]).toContain(`TotalBytes:\t${64 * MiB}\nReservedBytes:\t0\nGroups:\t0\nMaxGroups:\t2\n`);

  const status = /--- \/proc\/kandelo\/memgroups\/(\d+)\/status\n([\s\S]*?)--- /.exec(out);
  expect(status).not.toBeNull();
  expect(status![2]).toContain(`Id:\t${status![1]}\nName:\tprobe\nUid:\t0\nGid:\t0\nMode:\t0750\n`);
  expect(status![2]).toContain(`State:\topen\nMemoryBytes:\t${reserved}\n`);
  expect(out).toContain(`--- /proc/self/memgroup\nimage:\tnone\nexec:\t${status![1]}\n`);
  // No member yet: the member list is empty, and readable by the owner.
  expect(out).toContain(`--- /proc/kandelo/memgroups/${status![1]}/procs\n--- /proc/self/memgroup\n`);
  expect(out).toContain(`/proc/kandelo/memgroups/${status![1]}/status: open errno=2\n`);
}, 60_000);

it('refuses to create a group larger than the computer budget', async () => {
  const result = await runCentralizedProgram({
    programPath: fixture.programPath,
    argv: ['memgroup-control'],
    memoryGroups: { totalBytes: MiB, maximumGroups: 2 },
    useDefaultRootfs: false,
    timeout: 30_000,
  });
  expect(result.stdout).toBe('create failed\ncreate errno=12\n');
  expect(result.exitCode).toBe(1);
}, 60_000);
