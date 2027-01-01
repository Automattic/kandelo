import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { expect, it, vi } from 'vitest';
import { NodeComputer, type NodeComputerInternals, internals } from '../src/owner/node/computer';
import { resolveBinary } from '../src/shared/binary-resolver';
import { KandeloImageFs } from '../../images/vfs/lib/kandelo-image-fs';
import { compileSdkFixture } from './support/compile-sdk-fixture';
import { reaped } from './support/grouped-programs';
import { TEST_MEMORY_GROUPS, memoryGroupOfPages } from './support/memory-group';

// Exercise the public launch attribute, not the separate internal-admission fixture.
const publicLaunchCases = [
  ['readonly-file', true], ['shared-file', true], ['fork', true], ['pthread', true], ['pthread-fork', true],
  // dri-mapping-fork and dri-direct run grouped only: an ordinary process
  // gets no dumb buffers (the negative control below checks the refusal).
  ['dri-mapping-fork', true], ['dri-direct', true],
  ['fork', false], ['pthread', false],
  ['sigchld-wnohang', true], ['sigchld-wnohang', false],
  ['admission', true], ['admission', false],
  ['exit-threads', true], ['exit-threads', false],
  ['exit-busy-thread', true], ['exit-busy-thread', false],
] as const;
it.each([
  ...publicLaunchCases.flatMap(([name, compatible]) =>
    (['bytes', 'vfs'] as const).map(mode => [mode, name, compatible] as const)),
  ['vfs', 'executable-identity', true], ['vfs', 'executable-identity', false],
] as const)('runs public trusted %s launch %s (compatible=%s)', async (mode, name, compatible) => {
  const fixture = compileSdkFixture(new URL(`./fixtures/${name === 'dri-mapping-fork' ? 'dri-mapping-fork.c' : `grouped-sdk-${name}.c`}`, import.meta.url), [], { forkInstrument: true });
  let host: NodeComputer | undefined;
  try {
    let path = fixture.programPath;
    if (compatible) {
      path += '.grouped.wasm';
      execFileSync(fileURLToPath(new URL('../../sdk/bin/wasm32-kandelo-shared-memory', import.meta.url)),
        [fixture.programPath, '-o', path], { stdio: 'pipe' });
    }
    const image = KandeloImageFs.create();
    image.mkdir('/tmp', 0o1777);
    image.mkdir('/bin', 0o755);
    image.writeFile('/bin/probe', new Uint8Array(readFileSync(path)), 0o755);
    const rootfsImage = await image.saveImage(); image.reset();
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
    let rootPid: number | undefined;
    // A grouped build starts in a group of its own; an ordinary one in none.
    // The held child cohort of `admission` needs more than 128 MiB; give it
    // 512 MiB so it checks count admission rather than backing exhaustion.
    // The DRI fixtures allocate dumb buffers, which belong to the GPU's group.
    const launchGroup = !compatible ? {} : {
      memoryGroup: name === 'admission' ? memoryGroupOfPages(8192)
        : memoryGroupOfPages(2048, { maximumProcesses: 8, maximumTasks: 16, gpu: name.startsWith('dri-') }),
    };
    const argv = [`grouped-sdk-${name}`, name === 'executable-identity' ? '/bin/probe' : compatible ? 'grouped' : 'ordinary'];
    const status = mode === 'vfs'
      ? await (async () => {
          const child = await internals(host!).spawn('/bin/probe', argv, { ...launchGroup, env: ['PATH=/bin'], stdin: new Uint8Array() });
          rootPid = child.pid;
          return child.exit;
        })()
      : await internals(host).spawn(Uint8Array.from(readFileSync(path)).buffer, argv, {
          ...launchGroup, env: ['PATH=/bin'], stdin: new Uint8Array(),
        }).then(({ pid, exit }) => { rootPid = pid; return exit; });
    expect({ status, stderr, diagnostics }).toEqual({ status: 0, stderr: '', diagnostics: [] });
    expect(stdout).toContain(name === 'dri-mapping-fork'
      ? 'OK fixed PRIME replacement preserves alias storage across fork' : `grouped-sdk-${name} PASS`);
    if (compatible) {
      expect(rootPid).toBeDefined();
      expect(await reaped(host, rootPid!)).toBe(true);
    }
    await host.destroy(); host = undefined;
  } finally { await host?.destroy(); fixture.cleanup(); }
}, 90_000);

it('reclaims repeated grouped host roots while preserving their child waits', async () => {
  const fixture = compileSdkFixture(new URL('./fixtures/grouped-sdk-fork.c', import.meta.url), [], { forkInstrument: true });
  let host: NodeComputer | undefined;
  try {
    const path = fixture.programPath + '.grouped.wasm';
    execFileSync(fileURLToPath(new URL('../../sdk/bin/wasm32-kandelo-shared-memory', import.meta.url)),
      [fixture.programPath, '-o', path], { stdio: 'pipe' });
    const image = KandeloImageFs.create(); image.mkdir('/tmp', 0o1777);
    const rootfsImage = await image.saveImage(); image.reset();
    const diagnostics: unknown[] = []; let stderr = '';
    host = new NodeComputer({
      maxProgramMemoryBytes: 128 * 1024 * 1024,
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
      onHostDiagnostic: event => diagnostics.push(event),
    }, {
      kernelMaxPages: 1024,
      memoryGroups: TEST_MEMORY_GROUPS,
    });
    await host.start({ from: rootfsImage });
    // Each root creates its group, which ends with it; the next root's
    // launch creates another.
    const memoryGroup = memoryGroupOfPages(2048, { maximumProcesses: 8, maximumTasks: 16 });
    const bytes = readFileSync(path), tail: number[] = [];
    for (let cycle = 0; cycle < 24; cycle++) {
      let rootPid: number | undefined;
      expect(await internals(host).spawn(Uint8Array.from(bytes).buffer, ['grouped-sdk-fork', 'grouped'], {
        memoryGroup, stdin: new Uint8Array(),
      }).then(({ pid, exit }) => { rootPid = pid; return exit; })).toBe(0); // The C fixture verifies its child's exact wait status 23.
      expect(rootPid).toBeDefined();
      expect(await reaped(host, rootPid!)).toBe(true);
      // The group gives its memory back after its last program has ended.
      await expect.poll(() => internals(host!).getMemoryGroupUsage(), { timeout: 10_000, interval: 50 }).toEqual([]);
      const report = await host.readFileFromVfs('/proc/kandelo/fs_memory');
      expect(report).not.toBeNull();
      const io = /^io live=(\d+) /m.exec(new TextDecoder().decode(report!));
      expect(io).not.toBeNull();
      if (cycle >= 4) tail.push(Number(io![1]));
    }
    expect(Math.max(...tail) - Math.min(...tail), `after each round: ${tail.join(' ')}`).toBeLessThanOrEqual(4096);
    expect({ stderr, diagnostics }).toEqual({ stderr: '', diagnostics: [] });
  } finally { await host?.destroy(); fixture.cleanup(); }
}, 90_000);

it('rolls back repeated initial grouped image allocation refusals before a Worker exists', async () => {
  const fixture = compileSdkFixture(new URL('./fixtures/grouped-sdk-fork.c', import.meta.url), [], { forkInstrument: true });
  let host: NodeComputer | undefined;
  try {
    const grouped = fixture.programPath + '.grouped.wasm';
    execFileSync(fileURLToPath(new URL('../../sdk/bin/wasm32-kandelo-shared-memory', import.meta.url)),
      [fixture.programPath, '-o', grouped], { stdio: 'pipe' });
    const image = KandeloImageFs.create();
    image.mkdir('/tmp', 0o1777); image.mkdir('/bin', 0o755);
    image.writeFile('/bin/grouped', new Uint8Array(readFileSync(grouped)), 0o755);
    image.writeFile('/bin/ordinary', new Uint8Array(readFileSync(fixture.programPath)), 0o755);
    const rootfsImage = await image.saveImage(); image.reset();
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
    await host.start({ from: rootfsImage });
    for (let attempt = 0; attempt < 16; attempt++) {
      // A group too small for the image: its creation succeeds and the
      // image's allocation is refused.
      await expect(internals(host).spawn('/bin/grouped', ['grouped', 'grouped'], {
        memoryGroup: memoryGroupOfPages(2, { maximumProcesses: 1, maximumTasks: 1 }), stdin: new Uint8Array() }))
        .rejects.toThrow('the memory group has no place for the program (errno 12)');
      expect((await internals(host).enumProcs()).filter(process => process.pid !== 1)).toEqual([]);
    }
    const child = await host.spawn('/bin/ordinary', ['ordinary', 'ordinary'], { stdin: new Uint8Array() });
    expect(await child.exit).toBe(0);
    expect(stdout).toContain('grouped-sdk-fork PASS');
    expect({ stderr, diagnostics }).toEqual({ stderr: '', diagnostics: [] });
  } finally { await host?.destroy(); fixture.cleanup(); }
}, 90000);


it('refuses dumb buffers to an ordinary process (direct-DRM-alias negative control)', async () => {
  const fixture = compileSdkFixture(new URL('./fixtures/grouped-sdk-dri-direct.c', import.meta.url), [], {forkInstrument: true});
  let host: NodeComputer | undefined;
  try {
    const fs = KandeloImageFs.create(); const image = await fs.saveImage(); fs.reset();
    let stderr = ''; const diagnostics: unknown[] = [];
    host = new NodeComputer({
      maxProgramMemoryBytes: 128 * 1024 * 1024,
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
      onHostDiagnostic: event => diagnostics.push(event),
    }, {
      kernelMaxPages: 1024,
    });
    await host.start({
      from: image,
      kernel: Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer,
    });
    expect(await (await host.spawn(Uint8Array.from(readFileSync(fixture.programPath)).buffer, ['dri-direct'],
      {env: ['PATH=/bin'], stdin: new Uint8Array()})).exit).toBe(1);
    // Only memory-group processes get dumb buffers, so the ordinary run
    // stops at MODE_CREATE_DUMB with EOPNOTSUPP instead of reaching the
    // alias check.
    expect(stderr).toMatch(/^line 17: .* errno=95\n$/);
    expect(diagnostics).toEqual([]);
  } finally { await host?.destroy(); fixture.cleanup(); }
}, 90_000);

const INSPECTION_GROUP = memoryGroupOfPages(2048, { maximumProcesses: 4, maximumTasks: 8 });

it('inspects independent group counters without allocation or double-counting shared aliases', async () => {
  const fixture = compileSdkFixture(new URL('./fixtures/grouped-sdk-inspection.c', import.meta.url), [], { forkInstrument: true });
  let host: NodeComputer | undefined;
  try {
    const grouped = fixture.programPath + '.grouped.wasm';
    execFileSync(fileURLToPath(new URL('../../sdk/bin/wasm32-kandelo-shared-memory', import.meta.url)),
      [fixture.programPath, '-o', grouped], { stdio: 'pipe' });
    const image = KandeloImageFs.create(); image.mkdir('/tmp', 0o1777); image.mkdir('/bin', 0o755);
    image.writeFile('/bin/inspection', new Uint8Array(readFileSync(grouped)), 0o755);
    const rootfsImage = await image.saveImage(); image.reset();
    let stdout = '', stderr = ''; const diagnostics: unknown[] = [];
    host = new NodeComputer({
      maxProgramMemoryBytes: 128 * 1024 * 1024,
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
      onHostDiagnostic: event => diagnostics.push(event),
    }, {
      kernelMaxPages: 1024,
      memoryGroups: TEST_MEMORY_GROUPS,
    });
    await host.start({ from: rootfsImage });
    for (let read = 0; read < 3; read++) expect(await internals(host).getMemoryGroupUsage()).toEqual([]);
    const child = await internals(host).spawn('/bin/inspection', ['inspection'], { memoryGroup: INSPECTION_GROUP, stdin: 'open' });
    await expect.poll(() => stdout, { timeout: 30_000 }).toContain('inspection-ready');
    // Reading the counters must not change them: two readings in a row are equal.
    // But the program changes them, too. After printing "inspection-ready" it still
    // goes from write() to its next call, read(), and that can happen between our two
    // readings. In read() it blocks until we send it a byte, further down. So try
    // again until a pair is equal. If reading did change a counter, none ever would be.
    let usage: Awaited<ReturnType<NodeComputerInternals['getMemoryGroupUsage']>> = [];
    await vi.waitFor(async () => {
      usage = await internals(host!).getMemoryGroupUsage();
      expect(await internals(host!).getMemoryGroupUsage()).toEqual(usage);
    }, { timeout: 30_000 });
    expect(usage).toHaveLength(1);
    const live = usage[0];
    expect(live?.admission).toMatchObject({ maximumBytes: 2048 * 65536, maximumProcesses: 4, maximumTasks: 8,
      processes: 1, tasks: 1, images: 1, quarantinedTasks: 0 });
    expect(live?.backing).toMatchObject({ images: 1, replicas: 1, sharedObjects: 1, sharedBytes: 2 * 65536, sharedImageReferences: 1 });
    expect(Object.isFrozen(usage) && Object.isFrozen(live) && Object.isFrozen(live!.admission)).toBe(true);
    host.appendStdinData(child.pid, new TextEncoder().encode('x'));
    expect(await child.exit, stderr).toBe(0);
    // The group ended with its last member: once its image, replica and
    // shared object are retired the kernel drops the backing and the
    // computer lists no group.
    await expect.poll(() => internals(host!).getMemoryGroupUsage(), { timeout: 10_000 }).toEqual([]);
    expect(stdout).toContain('grouped-sdk-inspection PASS');
    expect({ stderr, diagnostics }).toEqual({ stderr: '', diagnostics: [] });
    expect(await reaped(host, child.pid)).toBe(true);
  } finally { await host?.destroy(); fixture.cleanup(); }
}, 90_000);


it.each([false, true])('destroys a live memory group through kernel-selected stop (stopped=%s)', async stopped => {
  const fixture = compileSdkFixture(new URL('./fixtures/grouped-sdk-inspection.c', import.meta.url), [], { forkInstrument: true });
  let host: NodeComputer | undefined;
  try {
    const grouped = fixture.programPath + '.grouped.wasm';
    execFileSync(fileURLToPath(new URL('../../sdk/bin/wasm32-kandelo-shared-memory', import.meta.url)),
      [fixture.programPath, '-o', grouped], { stdio: 'pipe' });
    const image = KandeloImageFs.create(); image.mkdir('/tmp', 0o1777); image.mkdir('/bin', 0o755);
    image.writeFile('/bin/inspection', new Uint8Array(readFileSync(grouped)), 0o755);
    const rootfsImage = await image.saveImage(); image.reset();
    let stdout = '', stderr = ''; const diagnostics: unknown[] = [];
    host = new NodeComputer({
      maxProgramMemoryBytes: 128 * 1024 * 1024,
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
      onHostDiagnostic: event => diagnostics.push(event),
    }, {
      kernelMaxPages: 1024,
      memoryGroups: TEST_MEMORY_GROUPS,
    });
    await host.start({ from: rootfsImage });
    const child = await internals(host).spawn('/bin/inspection', ['inspection'], { memoryGroup: INSPECTION_GROUP, stdin: 'open' });
    await expect.poll(() => stdout, { timeout: 30_000 }).toContain('inspection-ready');
    expect((await internals(host).getMemoryGroupUsage())[0]?.backing).toMatchObject({ images: 1, sharedObjects: 1, sharedBytes: 2 * 65536 });
    if (stopped) expect(await host.signalProcess(child.pid, 19)).toBe(true);
    await host.destroy(); host = undefined;
    expect(await child.exit).toBe(137);
    expect({ stderr, diagnostics }).toEqual({ stderr: '', diagnostics: [] });
    expect(stdout).not.toContain('grouped-sdk-inspection PASS');
  } finally { await host?.destroy(); fixture.cleanup(); }
}, 60_000);
