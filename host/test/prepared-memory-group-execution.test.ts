import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { createHash } from 'node:crypto';
import { expect, it } from 'vitest';
import { NodeComputer, internals } from '../src/owner/node/computer';
import { resolveBinary } from '../src/shared/binary-resolver';
import { KandeloImageFs } from '../../images/vfs/lib/kandelo-image-fs';
import { compileSdkFixture } from './support/compile-sdk-fixture';
import { sharedMemoryProgramPath } from '../src/program/shared-memory-program';
import { ensureDirRecursive } from '../../images/vfs/scripts/vfs-image-helpers';
import { TEST_MEMORY_GROUPS, memoryGroupOfPages } from './support/memory-group';

const GROUP = memoryGroupOfPages(2048);

const digest = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');
it.each(['identity', 'exec'] as const)('runs ordinary and grouped %s from one unchanged image', async kind => {
  const fixture = compileSdkFixture(new URL(kind === 'identity' ? './fixtures/grouped-sdk-executable-identity.c' : './fixtures/grouped-sdk-exec-handoff.c', import.meta.url), [], { forkInstrument: true });
  let host: NodeComputer | undefined;
  try {
    const groupedPath = fixture.programPath + '.grouped';
    execFileSync(fileURLToPath(new URL('../../sdk/bin/wasm32-kandelo-shared-memory', import.meta.url)), [fixture.programPath, '-o', groupedPath], { stdio: 'pipe' });
    const ordinary = new Uint8Array(readFileSync(fixture.programPath));
    const grouped = new Uint8Array(readFileSync(groupedPath));
    const fs = KandeloImageFs.create();
    for (const path of ['/tmp', '/bin']) fs.mkdir(path, 0o755);
    fs.writeFile('/bin/probe', ordinary, 0o755);
    if (kind === 'exec') fs.link('/bin/probe', '/bin/grouped-exec-target');
    const variantPath = sharedMemoryProgramPath(digest(ordinary));
    ensureDirRecursive(fs, variantPath.slice(0, variantPath.lastIndexOf('/')));
    fs.writeFile(variantPath, grouped, 0o755);
    const rootfsImage = await fs.saveImage(); fs.reset();
    let stdout = '', stderr = '';
    const diagnostics: unknown[] = [];
    host = new NodeComputer({
      maxProgramMemoryBytes: 128 * 1024 * 1024,
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
      onHostDiagnostic: event => diagnostics.push(event),
    }, {
      kernelMaxPages: 1024,
      memoryGroups: TEST_MEMORY_GROUPS,
    });
    await host.start({
      from: rootfsImage,
      kernel: Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer,
    });
    // Bytes with no build for a memory group cannot start in one, and a
    // grouped build cannot start outside one.
    await expect(internals(host).spawn(Uint8Array.from(ordinary).buffer, ['probe'], { memoryGroup: GROUP }).then(({ exit }) => exit)).rejects.toThrow('has no build for a memory group');
    await expect(host.spawn(variantPath, ['probe'])).rejects.toThrow();
    for (const backend of ['ordinary', 'memory-group', 'ordinary'] as const) {
      stdout = ''; stderr = '';
      const launched = await internals(host).spawn('/bin/probe', kind === 'identity' ? ['/bin/probe', '/bin/probe'] : ['/bin/probe', 'start', 'fixture'],
        { ...(backend === 'memory-group' ? { memoryGroup: GROUP } : {}), env: ['PATH=/bin'] });
      expect(await launched.exit, `${backend}: ${stderr}`).toBe(0);
      if (kind === 'identity') expect(stdout.match(/grouped-sdk-executable-identity PASS/g)).toHaveLength(2);
      else expect(stdout).toContain('grouped-sdk-exec-handoff PASS 16');
      expect(stderr).toBe('');
      // A group ends with its last member, so none is left after any run.
      await expect.poll(() => internals(host!).getMemoryGroupUsage(), { timeout: 10_000 }).toEqual([]);
    }
    expect(diagnostics).toEqual([]);
  } finally { await host?.destroy(); fixture.cleanup(); }
}, 120_000);
