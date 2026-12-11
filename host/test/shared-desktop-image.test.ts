import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { expect, it } from 'vitest';
import { NodeKernelHost } from '../src/node-kernel-host';
import { resolveBinary } from '../src/binary-resolver';
import { readWasmCustomSectionPayload } from '../src/constants';
import * as G from '../src/generated/program-extensions';
import { parseKandeloDemoConfig } from '../../web-libs/kandelo-session/src/demo-config';
import { sharedMemoryProgramPath } from '../src/shared-memory-program';
import { TEST_MEMORY_GROUPS, memoryGroupOfPages } from './support/memory-group';

// This is a prepared-product check: absent canonical output must fail. It
// proves real VFS/SDK shell startup; rendered desktop behavior belongs to the
// normal browser gallery checks, not this non-graphical Node consumer.
it('shared-desktop-node-startup: runs ordinary and grouped commands from the canonical shell and reclaims their families', async () => {
  let stdout = '', stderr = '';
  const diagnostics: unknown[] = [];
  const host = new NodeKernelHost({
    rootfsImage: readFileSync(resolveBinary('programs/shell.kandelo-disk')),
    memoryGroups: TEST_MEMORY_GROUPS,
    onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    onHostDiagnostic: event => diagnostics.push(event),
  });
  try {
    await host.init();
    const configBytes = await host.readFileFromVfs('/etc/kandelo/demo.json');
    expect(configBytes).not.toBeNull();
    const config = parseKandeloDemoConfig(new TextDecoder().decode(configBytes!));
    expect(config?.defaultProfile).toBe('shell');
    expect(Object.keys(config?.profiles ?? {})).toEqual(expect.arrayContaining(['cage', 'sway', 'sway-sfwbar']));

    const bash = await host.readFileFromVfs('/bin/sh');
    expect(bash).not.toBeNull();
    expect(readWasmCustomSectionPayload(Uint8Array.from(bash!).buffer, G.MEMORY_GROUP_SECTION)).toBeNull();
    const sourceSha256 = createHash('sha256').update(bash!).digest('hex');
    const variant = await host.readFileFromVfs(sharedMemoryProgramPath(sourceSha256));
    expect(variant).not.toBeNull();
    const payload = readWasmCustomSectionPayload(Uint8Array.from(variant!).buffer, G.MEMORY_GROUP_SECTION)!;
    expect(JSON.parse(new TextDecoder().decode(payload))).toMatchObject({ version: G.MEMORY_GROUP_VERSION,
      layout: G.MEMORY_GROUP_LAYOUT, sourceSha256 });
    // Inspecting or reading a lazy program must not create a group.
    expect(await host.getMemoryGroupUsage()).toEqual([]);

    for (const backend of ['ordinary', 'memory-group'] as const) {
    stdout = ''; stderr = '';
    const child = await host.spawnFromVfs('/bin/sh', ['sh', '-c', [
      'for p in /usr/bin/cage /usr/bin/foot /usr/bin/sway /usr/bin/sfwbar /usr/bin/freeciv /usr/bin/scummvm; do',
      '  test -x "$p" || exit 17;',
      'done;',
      "printf 'shared-desktop-node-startup PASS\\n' > /tmp/desktop-startup-proof;",
      '/bin/ps -A -o pid,comm > /tmp/desktop-process-proof || exit 18;',
      '/bin/grep -q ps /tmp/desktop-process-proof || exit 19;',
      '/bin/cat /tmp/desktop-startup-proof',
    ].join('\n')], { ...(backend === 'memory-group' ? { memoryGroup: memoryGroupOfPages(8192) } : {}), uid: 1000, gid: 1000, cwd: '/home/maker',
      env: ['PATH=/usr/bin:/bin', 'HOME=/home/maker', 'USER=maker'], stdin: new Uint8Array() });
    expect(await child.exit, stderr).toBe(0);
    expect(stdout).toBe('shared-desktop-node-startup PASS\n');
    expect({ stderr, diagnostics }).toEqual({ stderr: '', diagnostics: [] });
    if (backend === 'ordinary') {
      // Ordinary exit promises publish the guest status before asynchronous
      // Worker retirement and host-owned reaping. Observe that completion.
      await expect.poll(() => host.readFileFromVfs(`/proc/${child.pid}/stat`),
        { timeout: 10_000 }).toBeNull();
    } else {
      // Grouped exit publication already includes the exact retirement fence.
      expect(await host.readFileFromVfs(`/proc/${child.pid}/stat`)).toBeNull();
    }
    }
    // The grouped command's group ended with its last member: once every
    // image, replica and shared object is retired the kernel drops the
    // backing and returns the reservation, and the machine lists no group.
    await expect.poll(() => host.getMemoryGroupUsage(), { timeout: 10_000 }).toEqual([]);
  } finally { await host.destroy(); }
}, 120_000);
