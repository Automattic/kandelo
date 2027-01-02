import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { expect, it } from 'vitest';
import { NodeComputer, internals } from '../src/owner/node/computer';
import { resolveBinary } from '../src/shared/binary-resolver';
import { readWasmCustomSectionPayload } from '../src/shared/constants';
import * as G from '../src/generated/program-extensions';
import { parseKandeloDemoConfig } from '../../web-libs/kandelo-session/src/demo-config';
import { sharedMemoryProgramPath } from '../src/program/shared-memory-program';
import { TEST_MEMORY_GROUPS, memoryGroupOfPages } from './support/memory-group';

// This is a prepared-product check: absent canonical output must fail. It
// proves real VFS/SDK shell startup; rendered desktop behavior belongs to the
// normal browser gallery checks, not this non-graphical Node consumer.
it('shared-desktop-node-startup: runs ordinary and grouped commands from the canonical shell and reclaims their families', async () => {
  let stdout = '', stderr = '';
  const diagnostics: unknown[] = [];
  const host = new NodeComputer({
    onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    onHostDiagnostic: event => diagnostics.push(event),
  }, {
    memoryGroups: TEST_MEMORY_GROUPS,
  });
  try {
    await host.start({ from: readFileSync(resolveBinary('programs/shell.kandelo-disk')) });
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
    expect(await internals(host).getMemoryGroupUsage()).toEqual([]);

    for (const backend of ['ordinary', 'memory-group'] as const) {
    stdout = ''; stderr = '';
    const child = await internals(host).spawn('/bin/sh', ['sh', '-c', [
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
    // The exit status is there before the Worker has ended and the host has
    // reaped the process.
    await expect.poll(() => host.readFileFromVfs(`/proc/${child.pid}/stat`),
      { timeout: 10_000 }).toBeNull();
    }
    // The grouped command's group ended with its last member: once every
    // image, replica and shared object is retired the kernel drops the
    // backing and returns the reservation, and the computer lists no group.
    await expect.poll(() => internals(host).getMemoryGroupUsage(), { timeout: 10_000 }).toEqual([]);
  } finally { await host.destroy(); }
}, 120_000);
