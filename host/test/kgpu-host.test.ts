// The kgpu device end to end on Node: a real grouped guest program calls
// kandelo.kgpu.v2, the kernel queues records, the kernel worker's KgpuHost
// moves them through the device ring to a real GPU worker running the Rust
// executor over a WebGL 2 test double, and completions come back the same
// way. Each case runs its own disposable kernel Worker
// (fixtures/kgpu-host-worker.ts) so a crash case cannot leak into the next.
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Worker } from 'node:worker_threads';
import { KandeloImageFs } from '../../images/vfs/lib/kandelo-image-fs';
import { resolveBinary } from '../src/binary-resolver';
import { compileSdkFixture } from './support/compile-sdk-fixture';
import { assertFreshGpuExecutor } from './support/kgpu-executor-fresh';
import {
  KGPU_ACCESS_BO,
  KGPU_ACCESS_READ,
  KGPU_ACCESS_WRITE,
  KGPU_BUFFER_HEADER_SIZE,
  KGPU_COMPLETION_CONTEXT_LOST,
  KGPU_COMPLETION_CONTEXT_READY,
  KGPU_COMPLETION_RETIRED,
  KGPU_COMPLETION_SIZE,
  KGPU_EXTENT_SIZE,
  KGPU_RECORD_FIELDS,
  KGPU_MAX_PAYLOAD,
  KGPU_SUBMISSION_BO_CREATE,
  KGPU_SUBMISSION_CONTEXT_CREATE,
  KGPU_SUBMISSION_HEADER_SIZE,
  KGPU_SUBMISSION_SUBMIT,
} from '../src/generated/abi';
import { RecordAssembler } from '../src/kgpu/records';
import { NodeKernelHost } from '../src/node-kernel-host';
import { ByteRing, RING_DATA_BYTES } from '../src/device-worker/ring';
import { GpuShell, startGpuWorker } from '../src/kgpu/gpu-worker';
import { createWebgl2Backend, type KgpuWebgl2Context } from '../src/kgpu/webgl2-backend';
import { createWebGL2Context } from './support/kgpu-webgl2-double';
import { kgpuStreamConstant } from './support/kgpu-stream-header';
import {
  GPU_EXECUTOR_INITIAL_PAGES, GPU_EXECUTOR_MAX_PAGES, GPU_WORKER_INIT, GPU_WORKER_READY, type GpuWorkerReport,
} from '../src/kgpu/protocol';
import { DISPLAY_GROUP, TEST_MEMORY_GROUPS } from './support/memory-group';

const root = resolve(import.meta.dirname, '../..');
/** kgpu-stream's KGPU_STREAM_VERSION, from the derived header, so a
 * version bump cannot leave these streams stale (Task 4 review m8). */
const STREAM_VERSION = kgpuStreamConstant('KGPU_STREAM_VERSION');
const ENODEV = 19, EIO = 5, EINTR = 4;
/** The Rust GL driver: the SDK sysroot's libEGL.a, which is the same
 * archive as its libGLESv2.a (scripts/build-gl-driver.sh). */
const glArchive = join(root, 'sysroot/lib/libEGL.a');
/** <kandelo/kgpu_stream.h> is not a sysroot header (tools/xtask/src/dump_abi.rs). */
const streamInclude = `-I${join(root, 'crates/kgpu-stream/include')}`;
let directory: string, image: string;

/** Build `source` the normal way (SDK, fork instrumentation, ABI stamp)
 * and convert it to a memory-group module. */
function grouped(source: URL, linkArgs: string[] = []): Uint8Array {
  const fixture = compileSdkFixture(source, linkArgs, { forkInstrument: true });
  try {
    const out = fixture.programPath + '.grouped.wasm';
    execFileSync(fileURLToPath(new URL('../../sdk/bin/wasm32posix-shared-memory', import.meta.url)),
      [fixture.programPath, '-o', out], { stdio: 'pipe' });
    return new Uint8Array(readFileSync(out));
  } finally { fixture.cleanup(); }
}

beforeAll(async () => {
  assertFreshGpuExecutor(root);
  if (!existsSync(glArchive)) {
    throw Error(`${glArchive} is missing; build the SDK sysroot with ./run.sh setup`);
  }
  mkdirSync(join(root, '.scratch'), { recursive: true });
  directory = mkdtempSync(join(root, '.scratch/kgpu-host-'));
  image = join(directory, 'rootfs.vfs');
  const fs = KandeloImageFs.create();
  try {
    fs.mkdir('/tmp', 0o1777); fs.mkdir('/bin', 0o755);
    fs.writeFile('/bin/kgpu-host', grouped(new URL('./fixtures/kgpu-host.c', import.meta.url), [streamInclude]), 0o755);
    fs.writeFile('/bin/kgpu-bo', grouped(new URL('./fixtures/kgpu-bo.c', import.meta.url), [streamInclude]), 0o755);
    fs.writeFile('/bin/kgpu-restart-wait', grouped(new URL('./fixtures/kgpu-restart-wait.c', import.meta.url), [streamInclude]),
      0o755);
    for (const name of ['kgpu-egl-clear', 'kgpu-egl-fork', 'kgpu-egl-fbo', 'kgpu-egl-triangle', 'kgpu-egl-robust', 'kgpu-egl-fence']) {
      fs.writeFile(`/bin/${name}`, grouped(new URL(`../../programs/${name}.c`, import.meta.url), [glArchive]), 0o755);
    }
    // libgbm and libdrm after the driver, never the old-stack EGL/GLES
    // archives (scripts/build-programs.sh, slice 5 Task 7).
    for (const name of ['kgpu-egl-image', 'kgpu-egl-image-ownership']) {
      fs.writeFile(`/bin/${name}`, grouped(new URL(`../../programs/${name}.c`, import.meta.url),
        [`-I${join(root, 'sysroot/include/libdrm')}`, `-I${join(root, 'sysroot/include/drm')}`, glArchive,
          join(root, 'sysroot/lib/libgbm.a'), join(root, 'sysroot/lib/libdrm.a')]), 0o755);
    }
    fs.writeFile('/bin/kgpu-egl-state', grouped(new URL('./fixtures/kgpu-egl-state.c', import.meta.url), [glArchive]), 0o755);
    fs.writeFile('/bin/kgpu-egl-finish', grouped(new URL('./fixtures/kgpu-egl-finish.c', import.meta.url), [glArchive]), 0o755);
    writeFileSync(image, await fs.saveImage());
  } finally { fs.reset(); }
}, 300_000);
afterAll(() => { if (directory) rmSync(directory, { recursive: true, force: true }); });

/** Run one scenario in a disposable kernel Worker and return its report.
 * `program` replaces the fixture for the `run` scenarios; a case that
 * expects driver diagnostics checks stderr itself (`stderr: 'any'`). */
async function scenario(name: string, renderer: 'webgl2' | 'null' = 'webgl2',
  { program, stderr = 'empty', double = '' }: { program?: string; stderr?: 'empty' | 'any'; double?: string } = {}): Promise<any> {
  const registration = new URL('../node_modules/tsx/dist/esm/api/index.mjs', import.meta.url).href;
  const entry = new URL('./fixtures/kgpu-host-worker.ts', import.meta.url).href;
  const worker = new Worker(`import{register}from ${JSON.stringify(registration)};register();await import(${JSON.stringify(entry)});`, {
    eval: true,
    workerData: {
      scenario: name, renderer, image, program,
      kernel: resolveBinary('kernel.wasm'),
      webgl2Factory: new URL(`./support/kgpu-webgl2-double.ts${double}`, import.meta.url).href,
    },
  });
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    const r: any = await new Promise((yes, no) => {
      timer = setTimeout(() => no(Error(`${name}: kernel Worker deadline`)), 150_000);
      worker.once('message', yes);
      worker.once('error', no);
      worker.once('exit', code => no(Error(`${name}: worker exit ${code}`)));
    });
    expect(r.failure, `${r.failure}\n${r.stack}`).toBeUndefined();
    expect(r.fatal).toBeUndefined();
    if (stderr === 'empty') expect(r.stderr).toBe('');
    return r;
  } finally {
    clearTimeout(timer);
    await worker.terminate();
  }
}

const lines = (stdout: string, prefix: string) =>
  stdout.split('\n').filter(line => line.startsWith(prefix + ' ')).map(line => line.split(' ').slice(1).map(Number));

describe('kgpu host', () => {
  it('clear_and_readback_roundtrip', async () => {
    const r = await scenario('clear');
    expect(r.code, r.stdout).toBe(0);
    expect(lines(r.stdout, 'create')[0]![0]).toBe(0);
    expect(lines(r.stdout, 'wait')).toEqual([[0]]);
    // R2: clear color (0.2, 0.4, 0.6, 1.0) reads back as 51, 102, 153, 255.
    expect(lines(r.stdout, 'pixel')).toEqual(Array.from({ length: 16 }, (_, i) => [i, 51, 102, 153, 255]));
    expect(r.pinnedAfter).toBe(0);
    expect(r.status.resets).toBe(0);
    expect(r.status.workersStarted).toBe(1);
  }, 240_000);

  it('ring_full_backpressure_completes_all', async () => {
    const r = await scenario('many');
    expect(r.code, r.stdout).toBe(0);
    const [[waited, first, last]] = lines(r.stdout, 'many') as number[][];
    expect(waited).toBe(200);
    expect(last! - first!).toBe(199);
    // The batch is several times the submission ring, so the host had to
    // hold drained records until the GPU worker made room.
    expect(r.status.submittedBytes).toBeGreaterThan(3 * RING_DATA_BYTES);
    expect(r.status.ringFullStalls).toBeGreaterThan(0);
    // Protocol 2 retires per batch: one Retired per context per pump's
    // fence, so far fewer completions than the 201 records.
    expect(r.status.completions).toBeGreaterThanOrEqual(2);
    expect(r.status.completions).toBeLessThan(201);
    expect(r.pinnedAfter).toBe(0);
  }, 240_000);

  it('exit_while_pinned_publishes_after_retired', async () => {
    const r = await scenario('exit');
    expect(r.code, r.stdout).toBe(0);
    expect(lines(r.stdout, 'submit')[0]![0]).toBe(0);
    // Held: the GPU worker had not been released, so the submission was
    // drained but not retired, and its frames stayed pinned.
    expect(r.pinnedWhileHeld).toBeGreaterThan(0);
    expect(r.exitedWhileHeld).toBe(false);
    expect(r.exitedAfterRelease).toBe(true);
    expect(r.pinnedAfter).toBe(0);
    expect(r.imagesAfter).toBe(0);
    expect(r.status.resets).toBe(0);
  }, 240_000);

  it('worker_crash_resets_device_and_releases_exits', async () => {
    const r = await scenario('crash-exit');
    expect(r.code, r.stdout).toBe(0);
    expect(r.pinnedWhileHeld).toBeGreaterThan(0);
    expect(r.exitedWhileHeld).toBe(false);
    // R15: only after the killed worker is gone does the kernel reset, and
    // the reset releases the exit.
    expect(r.exitedAfterKill).toBe(true);
    expect(r.status.resets).toBe(1);
    expect(r.pinnedAfter).toBe(0);
    expect(r.imagesAfter).toBe(0);
    // The renderer is gone until the host starts a new worker, and a
    // create waits for it (slice 7 Task 3): ENODEV would say the machine
    // has no renderer.
    expect(r.createWaitedWhileRestarting).toBe(true);
    expect(r.createAfterReset).toBe(0);
    expect(r.createAfterRestart).toBe(0);
    expect(r.pixelsAfterRestart).toEqual(Array.from({ length: 16 }, (_, i) => [i, 51, 102, 153, 255]));
    expect(r.status.workersStarted).toBe(2);
  }, 240_000);

  it('faulted_context_releases_its_pins', async () => {
    const r = await scenario('fault');
    expect(r.code, r.stdout).toBe(0);
    expect(lines(r.stdout, 'submit')[0]![0]).toBe(0);
    // R16: the executor faulted only this context; its loss released the
    // context's pins without a device reset.
    expect(lines(r.stdout, 'wait')).toEqual([[-EIO]]);
    expect(lines(r.stdout, 'resubmit')).toEqual([[-EIO]]);
    expect(r.pinnedAfter).toBe(0);
    expect(r.imagesAfter).toBe(0);
    expect(r.status.resets).toBe(0);
  }, 240_000);

  it('zombie_worker_cannot_write_after_reset_real_kernel', async () => {
    // Task 2 review M5: a GPU worker that outlives terminate() runs the
    // drained readback submit after the device reset. Its readback and
    // completions reach no listener: nothing is delivered, and the
    // kernel holds no pinned frame.
    const r = await scenario('zombie');
    expect(r.code, r.stdout).toBe(0);
    expect(r.pinnedWhileHeld).toBeGreaterThan(0);
    expect(r.status.resets).toBe(1);
    expect(r.completionsAfterZombie).toBe(0);
    expect(r.pinnedAfter).toBe(0);
    expect(r.imagesAfter).toBe(0);
  }, 240_000);

  it('worker_crash_loses_contexts', async () => {
    const r = await scenario('crash-wait');
    expect(r.code, r.stdout).toBe(0);
    expect(r.waitedWhileHeld).toBe(false);
    expect(lines(r.stdout, 'wait')).toEqual([[-EIO]]);
    expect(r.status.resets).toBe(1);
    expect(r.pinnedAfter).toBe(0);
  }, 240_000);

  it('worker_crash_restarts_device', async () => {
    // Slice 5 Task 4 (ruling G6): kgpu-egl-robust asks for
    // GL_LOSE_CONTEXT_ON_RESET_EXT and renders frame after frame; its GPU
    // worker is killed meanwhile. The program reports the reset the kernel recorded,
    // and the kernel restarts the device by itself: a second program then
    // clears and reads back on the new worker.
    const r = await scenario('robust-crash', 'webgl2', { program: '/bin/kgpu-egl-robust', stderr: 'any' });
    expect(r.exitedBeforeKill).toBe(false);
    expect(r.code, r.stdout).toBe(0);
    expect(r.stdout).toContain('extensions 1 1\n');
    expect(r.stdout).toContain('strategy 0x8252 robust 0\n');
    expect(r.stdout).toContain('reset 0x8255\n');
    expect(r.stderr).toBe('kandelo-gl: glFinish: GPU context lost: EIO (renderer lost or device reset)\n');
    expect(r.againCode, r.againStdout).toBe(0);
    expect(r.againStdout).toBe([...[0, 63, 127].map(i => `pixel ${i} 51 102 153 255`), 'egl ok', ''].join('\n'));
    // One reset, and exactly one more worker: the kernel's restart, not an
    // embedder's.
    expect(r.status.resets).toBe(1);
    expect(r.status.workersStarted).toBe(2);
    expect(r.pinnedAfter).toBe(0);
  }, 240_000);

  it('restart_replays_live_bos', async () => {
    // Slice 5 Task 6 (ruling G6): on a kgpu display machine the restarted
    // executor first receives a BoCreate for every live kgpu BO, so a
    // program that keeps listing its BO works again after a worker crash.
    // Without the replay the new executor would not know the BO, and the
    // listing would fault the device again.
    const r = await scenario('bo-crash', 'webgl2', { program: '/bin/kgpu-bo', stderr: 'any' });
    expect(r.firstRound, `${r.stdout}\n${r.stderr}\n${JSON.stringify(r.diagnostics)}`).toEqual([0, 0, 0, 0]);
    expect(r.code, r.stdout).toBe(0);
    // A round in flight at the kill fails with EIO; a create waits for the
    // restart rather than answering ENODEV (slice 7 Task 3).
    const rounds = lines(r.stdout, 'round');
    expect(rounds.every(round => round.slice(1).every(v => v === 0 || v === -EIO)), r.stdout).toBe(true);
    expect(r.stdout).toContain('recovered\n');
    expect(r.status.resets).toBe(1);
    expect(r.status.workersStarted).toBe(2);
    expect(r.pinnedAfter).toBe(0);
  }, 240_000);

  it('gpu_follows_the_group_that_has_it', async () => {
    // The GPU worker addresses the backing of the one group created with
    // the GPU attribute. Each run here creates that group and ends it, so
    // the device is handed from one group's worker to the next. That is
    // not a fault: nothing is reported to the embedder, no reset is
    // counted, and each group's first context draws.
    const states: unknown[] = [];
    const diagnostics: string[] = [];
    let stdout = '', stderr = '';
    const host = new NodeKernelHost({
      rootfsImage: new Uint8Array(readFileSync(image)), maxWorkers: 8, maxPages: 2048,
      memoryGroups: TEST_MEMORY_GROUPS,
      kgpuWebGL2Factory: new URL('./support/kgpu-webgl2-double.ts', import.meta.url).href,
      onGpuDeviceState: state => states.push(state),
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
      onHostDiagnostic: event => diagnostics.push(event.message),
    });
    const program = '/bin/kgpu-egl-clear';
    const size = 2048 * 65536;
    // Clear color (0.2, 0.4, 0.6, 1.0) read back.
    const cleared = [0, 63, 127].map(i => `pixel ${i} 51 102 153 255`);
    try {
      await host.init(Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer);
      expect(await host.getGpuStatus()).toMatchObject({ state: 'idle', workersStarted: 0 });
      for (let run = 1; run <= 3; run++) {
        stdout = '';
        const { exit } = await host.spawnFromVfs(program, [program],
          { memoryGroup: { create: { memoryBytes: size, gpu: true } }, stdin: new Uint8Array() });
        expect(await exit, `run ${run}: ${stdout}${stderr}`).toBe(0);
        expect(stdout, `run ${run}`).toBe([...cleared, 'egl ok', ''].join('\n'));
        // The group ends with its program; its worker is stopped and the
        // device waits for the next group that has the GPU.
        await expect.poll(() => host.getMemoryGroupUsage(), { timeout: 30_000 }).toEqual([]);
        await expect.poll(async () => (await host.getGpuStatus())?.state, { timeout: 30_000 }).toBe('parked');
        expect(await host.getGpuStatus()).toMatchObject({ workersStarted: run, resets: 0 });
      }
      expect(stderr).toBe('');

      // A member of a group created without the GPU is refused like a
      // process in no group, and no worker starts for it.
      stdout = '';
      const refused = await host.spawnFromVfs(program, [program],
        { memoryGroup: { create: { memoryBytes: size } }, stdin: new Uint8Array() });
      expect(await refused.exit).toBe(1);
      expect(stderr).toMatch(/^kandelo-gl: eglInitialize: the GPU serves only .* \(EOPNOTSUPP\)/);
      expect(stdout).toContain('kgpu-egl-clear: eglInitialize failed');
      expect(await host.getGpuStatus()).toMatchObject({ state: 'parked', workersStarted: 3, resets: 0 });

      // The next group with the GPU still gets a worker.
      stdout = '';
      const again = await host.spawnFromVfs(program, [program],
        { memoryGroup: { create: { memoryBytes: size, gpu: true } }, stdin: new Uint8Array() });
      expect(await again.exit, stdout + stderr).toBe(0);
      expect(stdout).toBe([...cleared, 'egl ok', ''].join('\n'));
      expect((await host.getGpuStatus())?.workersStarted).toBe(4);
      expect({ states, diagnostics }).toEqual({ states: [], diagnostics: [] });
    } finally {
      await host.destroy().catch(() => {});
    }
  }, 240_000);

  it('node_kernel_host_reports_gpu_status (Task 5 review M8)', async () => {
    // A build-time guest has its declared kernel before the program
    // projection exists. Reporting an idle GPU must not open that index.
    const kernel = Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer;
    const emptyRoot = mkdtempSync(join(directory, 'unpublished-'));
    const host = new NodeKernelHost({ maxWorkers: 2 });
    try {
      vi.stubEnv('WASM_POSIX_RESOLUTION_POLICY', 'source-only-v1');
      vi.stubEnv('WASM_POSIX_SOURCE_ONLY_BINARY_ROOT', emptyRoot);
      await host.init(kernel);
      expect(await host.getGpuStatus()).toMatchObject({ state: 'idle', workersStarted: 0, resets: 0 });
    } finally {
      vi.unstubAllEnvs();
      await host.destroy().catch(() => {});
    }
  }, 120_000);

  it('device_state_follows_rust_policy (slice 6 Task 5, H9)', async () => {
    // Every GPU worker's WebGL 2 double loses its context at its first
    // clear, so each run of kgpu-egl-robust costs the device one reset.
    // The kernel's policy (ruling G6, Rust) restarts the device after each
    // of three resets in 60 s and keeps it down after the fourth; the
    // embedder hears exactly that through onGpuDeviceState, and its
    // restartGpu() brings the device up.
    const states: { state: string; resets: number; delayMs?: number }[] = [];
    const host = new NodeKernelHost({
      rootfsImage: new Uint8Array(readFileSync(image)), maxWorkers: 8, maxPages: 2048,
      memoryGroups: TEST_MEMORY_GROUPS,
      kgpuWebGL2Factory: new URL('./support/kgpu-webgl2-double.ts?lose=first-clear', import.meta.url).href,
      onGpuDeviceState: state => states.push(state),
    });
    const settled = async (count: number) => {
      for (const deadline = Date.now() + 30_000; states.length < count;) {
        if (Date.now() > deadline) throw Error(`device states: ${JSON.stringify(states)}`);
        await new Promise(resolve => setTimeout(resolve, 10));
      }
    };
    try {
      await host.init(Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer);
      for (let loss = 1; loss <= 4; loss++) {
        const { exit } = await host.spawnFromVfs('/bin/kgpu-egl-robust', ['/bin/kgpu-egl-robust', '3'],
          { memoryGroup: DISPLAY_GROUP, stdin: new Uint8Array() });
        await exit;
        // A restart is one restarting and one up; the fourth loss is down.
        await settled(loss < 4 ? 2 * loss : 2 * loss - 1);
      }
      const restarted = { state: 'restarting', delayMs: 100 };
      expect(states).toEqual([
        { ...restarted, resets: 1 }, { state: 'up', resets: 1 },
        { ...restarted, resets: 2 }, { state: 'up', resets: 2 },
        { ...restarted, resets: 3 }, { state: 'up', resets: 3 },
        { state: 'down', resets: 4 },
      ]);
      // Each run's group ended with it, so a restart that had not served by
      // then was held for the next group; the embedder was told the fault
      // was over either way. The same holds for the embedder's own restart
      // of the device the kernel kept down: once no group has the GPU, the
      // device has left the limit and waits for one, with no worker.
      await host.restartGpu();
      await settled(8);
      expect(states.at(-1)).toEqual({ state: 'up', resets: 4 });
      // A program's exit is reported a moment before its group ends. A restart
      // in between still finds that group and starts one worker for it, which
      // stops with the group. So a fifth start is correct, and the device is
      // parked only once the group has ended.
      await expect.poll(async () => (await host.getGpuStatus())?.state, { timeout: 30_000 }).toBe('parked');
      const gpu = await host.getGpuStatus();
      expect(gpu?.resets).toBe(4);
      expect([4, 5]).toContain(gpu?.workersStarted);
    } finally {
      await host.destroy().catch(() => {});
    }
  }, 240_000);

  it('webgl_context_loss_loses_every_context', async () => {
    const r = await scenario('lose');
    expect(r.code, r.stdout).toBe(0);
    expect(lines(r.stdout, 'submit')[0]![0]).toBe(0);
    expect(r.waitedWhileHeld).toBe(false);
    // The renderer was lost during the clear: the parked wait fails, the
    // context that was idle is lost too, and with the worker gone a
    // create waits for the kernel's restart (slice 7 Task 3), then succeeds.
    expect(lines(r.stdout, 'wait')).toEqual([[-EIO]]);
    expect(lines(r.stdout, 'idle-submit')).toEqual([[-EIO]]);
    expect(r.createWaitedWhileRestarting).toBe(true);
    expect(lines(r.stdout, 'create-after')).toEqual([[0]]);
    expect(r.status.resets).toBe(1);
    expect(r.pinnedAfter).toBe(0);
    expect(r.imagesAfter).toBe(0);
    expect(r.diagnostics.join('\n')).toMatch(/WebGL context lost/);
    // A restarted worker renders again.
    expect(r.createAfterRestart).toBe(0);
    expect(r.pixelsAfterRestart).toEqual(Array.from({ length: 16 }, (_, i) => [i, 51, 102, 153, 255]));
    expect(r.status.workersStarted).toBe(2);
  }, 240_000);

  // Slice 7 Task 3, ruling T1: a v2 create waits for a restart, and the
  // wait is bounded by the kernel and interruptible by a signal.
  it('restart_that_never_serves_takes_the_device_down', async () => {
    const r = await scenario('restart-timeout', 'webgl2', { stderr: 'any' });
    // The kernel's bound is 10 s from the reset; the create answers ENODEV
    // once it passes, not before, and not long after.
    expect(r.createAnswer, JSON.stringify(r)).toBe(-ENODEV);
    expect(r.createMs).toBeGreaterThan(8_000);
    expect(r.createMs).toBeLessThan(14_000);
    expect(r.deviceStates.map((state: { state: string }) => state.state)).toEqual(['restarting', 'down', 'up']);
    expect(r.deviceStates[1].restartTimedOut).toBe(true);
    expect(r.statusAfterTimeout.state).toBe('down');
    expect(r.diagnostics.join('\n')).toMatch(/restart did not serve in time/);
    // Down stays down: a later create answers at once.
    expect(r.lateCreateAnswer).toBe(-ENODEV);
    // The embedder's restart starts a third worker, which serves.
    expect(r.createAfterRestart).toBe(0);
    expect(r.status.workersStarted).toBe(3);
    expect(r.status.resets).toBe(1);
  }, 240_000);

  it('signal_ends_a_create_waiting_for_a_restart_with_eintr', async () => {
    const r = await scenario('restart-signal', 'webgl2', { stderr: 'any' });
    // The handler ran before the raw create answered -EINTR; re-issued, the
    // create waited again (no spin) and succeeded once the restart served.
    expect(r.stdout, JSON.stringify(r)).toBe(`parking\nhandler\ncreate ${-EINTR}\ncreate-again 0\n`);
    expect(r.waitingAfterSignal).toBe(true);
    expect(r.code).toBe(0);
    expect(r.deviceStates.map((state: { state: string }) => state.state)).toEqual(['restarting', 'up']);
  }, 240_000);

  it('node_null_renderer_create_is_enodev', async () => {
    const r = await scenario('create', 'null');
    expect(lines(r.stdout, 'create')[0]![0]).toBe(-ENODEV);
    expect(r.code).toBe(1);
    // No renderer: no GPU worker is ever started.
    expect(r.status.workersStarted).toBe(0);
  }, 240_000);
});

// The Rust GL driver (crates/kandelo-gl) over the same path: C programs
// that use only the Khronos EGL 1.5 and GLES 2.0 headers.
describe('kandelo-gl on the kgpu host', () => {
  const cleared = [0, 63, 127].map(i => `pixel ${i} 51 102 153 255`);
  // programs/kgpu-egl-fbo.c: every value is exact in its format (0.2, 0.4,
  // 0.6 are 3, 6, 9 of 15; RGBA4444 0x369f; RGB565 magenta 0xf81f).
  const fboExpected = [
    'texture 51 102 153 255', 'texture pair 0x1908 0x8033 0x369f', 'copy 51 102 153 255',
    'renderbuffer 255 0 255 255', 'renderbuffer 565 0xf81f pad 0xeeee row2 0xf81f', 'default 51 102 153 255',
    // Step 5: copies between component sizes, which WebGL 2 makes in more
    // than one step (ES 3.0 §3.8.5, Ruling S17).
    'surface to 4444 51 102 153 255', 'surface to 565 255 0 255 255', '4444 to rgba8 51 102 153 255',
    '4444 to luminance_alpha 51 102 153 255', 'copies from 4444 51 102 153 255',
    'fbo ok', '',
  ].join('\n');

  it('egl_clear_reads_back', async () => {
    const r = await scenario('run', 'webgl2', { program: '/bin/kgpu-egl-clear' });
    expect(r.code, r.stdout).toBe(0);
    // R2: clear color (0.2, 0.4, 0.6, 1.0) reads back as 51, 102, 153, 255.
    expect(r.stdout).toBe([...cleared, 'egl ok', ''].join('\n'));
    expect(r.pinnedAfter).toBe(0);
    expect(r.imagesAfter).toBe(0);
    expect(r.status.resets).toBe(0);
    expect(r.status.workersStarted).toBe(1);
  }, 240_000);

  it('readback_lands_before_retirement', async () => {
    // Ruling G5: the GPU worker posts each readback on its session port,
    // and the kernel worker writes it into guest memory before it hands
    // the kernel the completion that covers it. The double holds every
    // posted readback 100 ms, so each Retired reaches the kernel worker's
    // ring long before its bytes; a completion delivered early would wake
    // glReadPixels on the program's old pixels.
    const r = await scenario('run', 'webgl2', { program: '/bin/kgpu-egl-clear', double: '?readbacks=delay100' });
    expect(r.code, r.stdout).toBe(0);
    expect(r.stdout).toBe([...cleared, 'egl ok', ''].join('\n'));
    expect(r.pinnedAfter).toBe(0);
    expect(r.status.resets).toBe(0);
  }, 240_000);

  it('egl_fbo_clears_and_reads_through_framebuffer_objects', async () => {
    const r = await scenario('run', 'webgl2', { program: '/bin/kgpu-egl-fbo' });
    expect(r.code, r.stdout).toBe(0);
    expect(r.stdout).toBe(fboExpected);
    expect(r.pinnedAfter).toBe(0);
    expect(r.status.resets).toBe(0);
  }, 240_000);

  it('egl_triangle_draws_and_reads_back', async () => {
    // programs/kgpu-egl-triangle.c (slice 4b Task 5) over the WebGL 2
    // double, which compiles the emitted programs with glslang, applies
    // WebGL 2's draw-time refusals and rasterizes these pass-through
    // programs. A refusal anywhere would lose the context (stderr).
    const r = await scenario('run', 'webgl2', { program: '/bin/kgpu-egl-triangle' });
    expect(r.code, r.stdout).toBe(0);
    expect(r.stdout).toBe([
      // Interpolated: 0.96875, 0.015625, 0.015625 of full scale.
      'pixel 0,0 247 4 4 255',
      'pixel 63,0 0 255 0 255',
      'pixel 0,63 0 0 255 255',
      'pixel 63,63 0 0 0 255',
      // Program B's uniform, uploaded after program A's draws.
      'pixel 32,32 255 255 0 255',
      'triangle ok', '',
    ].join('\n'));
    expect(r.pinnedAfter).toBe(0);
    expect(r.status.resets).toBe(0);
  }, 240_000);

  it('egl_fork_child_reinitializes', async () => {
    const r = await scenario('run', 'webgl2', { program: '/bin/kgpu-egl-fork' });
    expect(r.code, JSON.stringify(r.outputs)).toBe(0);
    // In pid order: the parent (which printed after waiting), then the
    // child that reinitialized EGL and read back on its own context.
    expect(r.outputs).toEqual(['parent ok\n', 'child ok\n']);
    expect(r.pinnedAfter).toBe(0);
    expect(r.imagesAfter).toBe(0);
    expect(r.status.resets).toBe(0);
  }, 240_000);

  it('egl_image_shares_a_kgpu_bo_between_processes', async () => {
    // Slice 5 Task 7, on a kgpu display machine (ruling G1): the parent
    // clears a GBM BO red through an EGLImage renderbuffer sibling, after
    // destroying the image (the sibling's own handle reference keeps the
    // BO, review I4), and passes the dma-buf to a forked child, which
    // samples it as an EGLImage texture and reads red back. It then
    // deletes the sibling with a draw sampling it still queued, which must
    // still list the BO (Task 7 review I1).
    const r = await scenario('run-display', 'webgl2', { program: '/bin/kgpu-egl-image' });
    expect(r.code, JSON.stringify(r.outputs)).toBe(0);
    expect(r.outputs).toEqual(['kgpu-egl-image parent: image ok\n',
      'kgpu-egl-image child: 255 0 0 255\nkgpu-egl-image child: after delete 255 0 0 255\n'
        + 'kgpu-egl-image child: image ok\n']);
    expect(r.pinnedAfter).toBe(0);
    expect(r.status.resets).toBe(0);
  }, 240_000);

  it('egl_image_siblings_keep_storage_after_the_images_go', async () => {
    // Plan K5 moved this ownership regression from the old stack: the
    // texture and renderbuffer siblings keep a GBM BO's storage after the
    // BO, its PRIME fd and both EGLImages are gone.
    const r = await scenario('run-display', 'webgl2', { program: '/bin/kgpu-egl-image-ownership' });
    expect(r.code, JSON.stringify(r.outputs)).toBe(0);
    expect(r.outputs.join('')).toBe('kgpu-egl-image-ownership: ok\n');
    expect(r.pinnedAfter).toBe(0);
    expect(r.status.resets).toBe(0);
  }, 240_000);

  it('egl_without_renderer_reports_not_initialized', async () => {
    // kgpu context creation answers -ENODEV, which eglInitialize reports
    // as EGL_NOT_INITIALIZED with one diagnostic naming the boundary (Rust
    // GPU slice 6, ruling H2).
    const r = await scenario('run', 'null', { program: '/bin/kgpu-egl-clear', stderr: 'any' });
    expect(r.stderr).toBe('kandelo-gl: eglInitialize: this machine has no GPU renderer (ENODEV)\n');
    expect(r.stdout).toBe('kgpu-egl-clear: eglInitialize failed: 0x3001\n');
    expect(r.code).toBe(1);
    expect(r.status.workersStarted).toBe(0);
  }, 240_000);

  it('glfinish_waits_for_gpu_completion', async () => {
    // ES 2.0.25 §5.1 (ruling F13): a submit retires when its fence signals,
    // so glFinish returns only once the GPU has completed the clear. The
    // double holds every fence 200 ms. A batch ending in a synchronous
    // readback retires with no fence, so glReadPixels does not wait it.
    const r = await scenario('run', 'webgl2', { program: '/bin/kgpu-egl-finish', double: '?fences=hold200' });
    expect(r.code, r.stdout).toBe(0);
    const [[finish]] = lines(r.stdout, 'finish') as number[][];
    const [[readback]] = lines(r.stdout, 'readback') as number[][];
    expect(finish).toBeGreaterThanOrEqual(190);
    expect(readback).toBeLessThan(190);
    expect(r.stdout.endsWith('finish ok\n')).toBe(true);
    expect(r.pinnedAfter).toBe(0);
    expect(r.status.resets).toBe(0);
  }, 240_000);

  it('native_fence_fd_polls_ready_after_retirement', async () => {
    // Ruling G8: an EGL native fence is a kgpu fence in a sync_file. It is
    // pending until its submission retires, which here waits for the
    // double's held WebGL fence (500 ms): a zero-timeout poll() finds it
    // not ready, an unbounded one returns once the GPU has completed.
    const r = await scenario('run', 'webgl2', { program: '/bin/kgpu-egl-fence', double: '?fences=hold500' });
    expect(r.code, r.stdout).toBe(0);
    expect(r.stdout).toMatch(/^driver kgpu timeline kgpu-\d+$/m);
    expect(r.stdout).toContain('poll0 0\npoll 1\nstatus signaled\nwait satisfied\n');
    expect(r.stdout.endsWith('fence ok\n')).toBe(true);
    expect(r.pinnedAfter).toBe(0);
    expect(r.status.resets).toBe(0);
  }, 240_000);

  it('egl_scissored_masked_clear_reads_back', async () => {
    const r = await scenario('run', 'webgl2', { program: '/bin/kgpu-egl-state' });
    expect(r.code, r.stdout).toBe(0);
    expect(lines(r.stdout, 'bits')).toEqual([[24, 8]]);
    // Inside the scissor box (1,1)-(2,2) only green and alpha were
    // written; everywhere else the first clear's red remains.
    const inside = (i: number) => [1, 2].includes(i % 4) && [1, 2].includes(Math.floor(i / 4));
    expect(lines(r.stdout, 'pixel')).toEqual(Array.from({ length: 16 }, (_, i) =>
      [i, ...(inside(i) ? [255, 255, 0, 255] : [255, 0, 0, 255])]));
    expect(r.stdout.endsWith('egl ok\n')).toBe(true);
    expect(r.status.resets).toBe(0);
  }, 240_000);

  it('egl_on_a_renderer_below_the_limits_fails_initialize', async () => {
    // The double reports the WebGL 2 minimum texture size (2048), below
    // the 4096 kandelo-gl reports, so the executor refuses every context
    // (ENOTSUP) and the probe's wait sees the context lost.
    const r = await scenario('run', 'webgl2', { program: '/bin/kgpu-egl-clear', stderr: 'any', double: '?limits=low' });
    // The driver asks the kernel why (ruling G6) and names the executor's errno.
    expect(r.stderr).toBe('kandelo-gl: eglInitialize: GPU context lost: EOPNOTSUPP (renderer below limits or missing a required WebGL 2 extension)\n');
    expect(r.stdout).toBe('kgpu-egl-clear: eglInitialize failed: 0x3001\n');
    expect(r.code).toBe(1);
    expect(r.status.resets).toBe(0);
  }, 240_000);

  it('egl_worker_crash_during_the_probe_fails_initialize', async () => {
    const r = await scenario('run-crash', 'webgl2', { program: '/bin/kgpu-egl-clear', stderr: 'any' });
    // Parked: eglInitialize's device probe submitted its empty stream and
    // waits on it; the held GPU worker never answers. (A lost wait in a GL
    // call is the native eio_wait_loses_context case and, at the kgpu
    // level, worker_crash_loses_contexts.)
    expect(r.pinnedWhileHeld).toBeGreaterThan(0);
    expect(r.exitedWhileHeld).toBe(false);
    // The wait fails with EIO: one diagnostic, EGL stays uninitialized,
    // and the program exits.
    expect(r.stderr).toBe('kandelo-gl: eglInitialize: GPU context lost: EIO (renderer lost or device reset)\n');
    expect(r.stdout).toBe('kgpu-egl-clear: eglInitialize failed: 0x3001\n');
    expect(r.code).toBe(1);
    expect(r.status.resets).toBe(1);
    expect(r.pinnedAfter).toBe(0);
    expect(r.imagesAfter).toBe(0);
  }, 240_000);
});

describe('kgpu record assembly', () => {
  /** A submit record with `buffers` one-extent buffers, encoded with the
   * generated field offsets. */
  function submit(context: number, seqno: number, buffers: number): Uint8Array {
    const length = KGPU_SUBMISSION_HEADER_SIZE + KGPU_EXTENT_SIZE + buffers * (KGPU_BUFFER_HEADER_SIZE + KGPU_EXTENT_SIZE);
    const bytes = new Uint8Array(length), view = new DataView(bytes.buffer), f = KGPU_RECORD_FIELDS;
    view.setUint32(f.submission.kind, KGPU_SUBMISSION_SUBMIT, true);
    view.setUint32(f.submission.context, context, true);
    view.setBigUint64(f.submission.seqno, BigInt(seqno), true);
    view.setUint32(f.submission.streamExtentCount, 1, true);
    view.setUint32(f.submission.bufferCount, buffers, true);
    let at = KGPU_SUBMISSION_HEADER_SIZE;
    view.setBigUint64(at + f.extent.offset, 0x10000n, true); view.setUint32(at + f.extent.len, 16, true);
    at += KGPU_EXTENT_SIZE;
    for (let i = 0; i < buffers; i++) {
      view.setUint32(at + f.buffer.access, 1, true); view.setUint32(at + f.buffer.extentCount, 1, true);
      at += KGPU_BUFFER_HEADER_SIZE;
      view.setBigUint64(at + f.extent.offset, BigInt(0x20000 + i * 64), true); view.setUint32(at + f.extent.len, 64, true);
      at += KGPU_EXTENT_SIZE;
    }
    return bytes;
  }

  it('reassembles records split anywhere across ring chunks', () => {
    const create = new Uint8Array(KGPU_SUBMISSION_HEADER_SIZE);
    new DataView(create.buffer).setUint32(KGPU_RECORD_FIELDS.submission.kind, KGPU_SUBMISSION_CONTEXT_CREATE, true);
    const stream = [create, submit(1, 1, 0), submit(1, 2, 64), submit(1, 3, 3)];
    const joined = new Uint8Array(stream.reduce((n, r) => n + r.byteLength, 0));
    stream.reduce((at, r) => { joined.set(r, at); return at + r.byteLength; }, 0);
    for (const chunk of [1, 7, 24, 25, 1000, joined.byteLength]) {
      const assembler = new RecordAssembler();
      const out: Uint8Array[] = [];
      for (let at = 0; at < joined.byteLength; at += chunk) {
        assembler.append(joined.subarray(at, at + chunk));
        for (let record; (record = assembler.next()) !== null;) out.push(record.slice());
      }
      expect(out, `chunk ${chunk}`).toEqual(stream);
      expect(assembler.pending).toBe(0);
    }
  });

  it('counts a protocol 2 payload, padded to 4 bytes, in the record length', () => {
    // A BoCreate record: header and a 6-byte payload padded to 8.
    const record = new Uint8Array(KGPU_SUBMISSION_HEADER_SIZE + 8), view = new DataView(record.buffer);
    view.setUint32(KGPU_RECORD_FIELDS.submission.kind, KGPU_SUBMISSION_BO_CREATE, true);
    view.setUint32(KGPU_RECORD_FIELDS.submission.payloadLen, 6, true);
    const next = submit(1, 2, 1);
    const assembler = new RecordAssembler();
    assembler.append(record.subarray(0, KGPU_SUBMISSION_HEADER_SIZE + 4));
    expect(assembler.next()).toBeNull();
    assembler.append(record.subarray(KGPU_SUBMISSION_HEADER_SIZE + 4));
    assembler.append(next);
    expect(assembler.next()).toEqual(record);
    expect(assembler.next()).toEqual(next);
    view.setUint32(KGPU_RECORD_FIELDS.submission.payloadLen, KGPU_MAX_PAYLOAD + 1, true);
    const bad = new RecordAssembler();
    bad.append(record);
    expect(() => bad.next()).toThrow(/payload/);
  });

  it('refuses a record whose counts exceed the wire limits', () => {
    const bad = submit(1, 1, 0);
    new DataView(bad.buffer).setUint32(KGPU_RECORD_FIELDS.submission.bufferCount, 65, true);
    const assembler = new RecordAssembler();
    assembler.append(bad);
    expect(() => assembler.next()).toThrow(/kgpu record/);
  });
});

// The GPU worker's upload path on its own, with no kernel: records go into
// its submission ring as KgpuHost would put them, over the real executor
// and the WebGL 2 backend on the test double. This pins what the shell
// does with an upload's extents (`#gather`) and a readback's size.
describe('GPU worker uploads', () => {
  const OP_TEXTURE_CREATE = 9, OP_TEXTURE_IMAGE = 11, OP_SURFACE_CREATE = 5, OP_SURFACE_BIND = 7, OP_READ_PIXELS = 4;
  const TEXTURE_2D = 0x0de1, RGB = 0x1907, RGBA = 0x1908, UNSIGNED_BYTE = 0x1401, US_565 = 0x8363;
  const EFAULT = 14, ENOMEM = 12, EINVAL = 22;
  const f = KGPU_RECORD_FIELDS;
  /** The group backing: 64 MiB of uploads plus 64 KiB for streams. */
  const PAGES = 1025, STREAMS = 1024 * 65536;

  async function worker() {
    const groupMemory = new WebAssembly.Memory({ initial: PAGES, maximum: PAGES, shared: true });
    const submissions = ByteRing.create(), completions = ByteRing.create();
    const channel = new MessageChannel();
    const reports: GpuWorkerReport[] = [];
    await startGpuWorker({
      type: GPU_WORKER_INIT,
      executorBytes: Uint8Array.from(readFileSync(join(root, 'local-binaries/kandelo_gpu_executor32.wasm'))).buffer,
      groupMemory, submissions: submissions.buffer, completions: completions.buffer, port: channel.port2,
      renderer: 'webgl2', webgl2Factory: new URL('./support/kgpu-webgl2-double.ts', import.meta.url).href,
    }, report => reports.push(report));
    expect(reports).toEqual([{ type: GPU_WORKER_READY }]);
    const group = new Uint8Array(groupMemory.buffer);
    let seqno = 0, streamAt = STREAMS, aux = 0;
    const out = new Uint8Array(KGPU_COMPLETION_SIZE);
    /** What the shell posted on the session port besides doorbells. */
    const posted: any[] = [];
    channel.port1.onmessage = event => { if (event.data !== null) posted.push(event.data); };
    /** Push one record and return its completion: [kind, context, status]. */
    const handle = async (record: Uint8Array) => {
      expect(submissions.push(record)).toBe(true);
      channel.port1.postMessage(null);
      for (const deadline = Date.now() + 30_000; completions.pop(out) === 0;) {
        if (Date.now() > deadline) throw Error('no completion');
        await new Promise(resolve => setTimeout(resolve, 2));
      }
      const view = new DataView(out.buffer);
      aux = view.getUint32(f.completion.aux, true);
      return [view.getUint32(f.completion.kind, true), view.getUint32(f.completion.context, true),
        view.getInt32(f.completion.status, true)];
    };
    const create = (context: number) => {
      const record = new Uint8Array(KGPU_SUBMISSION_HEADER_SIZE), view = new DataView(record.buffer);
      view.setUint32(f.submission.kind, KGPU_SUBMISSION_CONTEXT_CREATE, true);
      view.setUint32(f.submission.context, context, true);
      return handle(record);
    };
    /** A submit of `words` records (op, payload words) for `context`, with
     * one buffer of `access` over `extents` ([offset, len] pairs). */
    const submitRecord = (context: number, records: [number, number[]][], access: number, extents: [number, number][]) => {
      const length = 16 + records.reduce((n, [, w]) => n + 8 + 4 * w.length, 0);
      const stream = new DataView(groupMemory.buffer, streamAt, length);
      stream.setUint32(0, 0x5547_4b4b, true); stream.setUint16(4, STREAM_VERSION, true);
      stream.setUint32(8, context, true); stream.setUint32(12, length - 16, true);
      let at = 16;
      for (const [op, words] of records) {
        stream.setUint16(at, op, true); stream.setUint32(at + 4, 4 * words.length, true);
        words.forEach((w, i) => stream.setUint32(at + 8 + 4 * i, w >>> 0, true));
        at += 8 + 4 * words.length;
      }
      const record = new Uint8Array(KGPU_SUBMISSION_HEADER_SIZE + KGPU_EXTENT_SIZE + KGPU_BUFFER_HEADER_SIZE + extents.length * KGPU_EXTENT_SIZE);
      const view = new DataView(record.buffer);
      view.setUint32(f.submission.kind, KGPU_SUBMISSION_SUBMIT, true);
      view.setUint32(f.submission.context, context, true);
      view.setBigUint64(f.submission.seqno, BigInt(++seqno), true);
      view.setUint32(f.submission.streamExtentCount, 1, true);
      view.setUint32(f.submission.bufferCount, 1, true);
      let r = KGPU_SUBMISSION_HEADER_SIZE;
      view.setBigUint64(r + f.extent.offset, BigInt(streamAt), true); view.setUint32(r + f.extent.len, length, true);
      r += KGPU_EXTENT_SIZE;
      view.setUint32(r + f.buffer.access, access, true); view.setUint32(r + f.buffer.extentCount, extents.length, true);
      r += KGPU_BUFFER_HEADER_SIZE;
      for (const [offset, len] of extents) {
        view.setBigUint64(r + f.extent.offset, BigInt(offset), true); view.setUint32(r + f.extent.len, len, true);
        r += KGPU_EXTENT_SIZE;
      }
      streamAt += 1024;
      return record;
    };
    const submit = (context: number, records: [number, number[]][], access: number, extents: [number, number][]) =>
      handle(submitRecord(context, records, access, extents));
    /** A 2D texture 5 and its level 0 image from buffer 0. */
    const upload = (context: number, format: number, type: number, width: number, height: number, extents: [number, number][]) =>
      submit(context, [[OP_TEXTURE_CREATE, [5, TEXTURE_2D]],
        [OP_TEXTURE_IMAGE, [5, TEXTURE_2D, 0, format, width, height, format, type, 0, 0]]], KGPU_ACCESS_READ, extents);
    const close = () => { channel.port1.close(); channel.port2.close(); };
    /** Wait until the shell has posted `count` messages in all. */
    const postedCount = async (count: number) => {
      for (const deadline = Date.now() + 30_000; posted.length < count;) {
        if (Date.now() > deadline) throw Error(`${posted.length} of ${count} messages posted`);
        await new Promise(resolve => setTimeout(resolve, 2));
      }
      return posted;
    };
    return { group, groupBytes: groupMemory.buffer.byteLength, create, submit, upload, close, postedCount,
      aux: () => aux, seqno: () => seqno };
  }

  it('gathers uploads from the group backing, refusing extents outside it', async () => {
    const w = await worker();
    for (const context of [1, 2, 3, 4]) expect(await w.create(context)).toEqual([KGPU_COMPLETION_CONTEXT_READY, context, 0]);
    // A packed 16-bit type reaches WebGL as 16-bit pixels: the double
    // refuses a byte view of it, which would fault the context (EIO).
    w.group.set([0x1f, 0xf8], 0x100);
    expect(await w.upload(1, RGB, US_565, 1, 1, [[0x100, 2]])).toEqual([KGPU_COMPLETION_RETIRED, 1, 0]);
    // An extent reaching past the backing is never read: the context
    // faults with EFAULT, the shell's answer.
    expect(await w.upload(2, RGB, UNSIGNED_BYTE, 1, 1, [[w.groupBytes - 1, 3]])).toEqual([KGPU_COMPLETION_CONTEXT_LOST, 2, -EFAULT]);
    // The largest upload a record can carry, a 4096x4096 RGBA image, is
    // exactly the shell's 64 MiB staging cap, and is gathered from three
    // extents. No accepted upload is larger, so the shell's ENOMEM for an
    // upload past the cap is unreachable through the executor; the same
    // cap on a readback, which may be larger than its surface, is not.
    const third = Math.floor(64 * 1024 * 1024 / 3);
    expect(await w.upload(3, RGBA, UNSIGNED_BYTE, 4096, 4096, [[0, third], [third, third], [2 * third, 64 * 1024 * 1024 - 2 * third]]))
      .toEqual([KGPU_COMPLETION_RETIRED, 3, 0]);
    const readback = (width: number) => w.submit(4, [[OP_SURFACE_CREATE, [1, 4, 4, 0]], [OP_SURFACE_BIND, [1]],
      [OP_READ_PIXELS, [0, 0, width, 4096, UNSIGNED_BYTE, 0]]], KGPU_ACCESS_WRITE, [[0, 34 * 1024 * 1024], [0, 34 * 1024 * 1024]]);
    expect(await readback(4097)).toEqual([KGPU_COMPLETION_CONTEXT_LOST, 4, -ENOMEM]);
    // Buffer stores are gathered the same way: a whole store, then a
    // region of it; one reaching past the backing faults with EFAULT.
    const OP_BUFFER_CREATE = 17, OP_BUFFER_DATA = 19, OP_BUFFER_SUB_DATA = 20, STATIC_DRAW = 0x88e4;
    for (const context of [5, 6]) expect(await w.create(context)).toEqual([KGPU_COMPLETION_CONTEXT_READY, context, 0]);
    const ARRAY_BUFFER = 0x8892, OP_BUFFER_READ = 31;
    w.group.set([1, 2, 3, 4, 5, 6, 7, 8], 0x200);
    expect(await w.submit(5, [[OP_BUFFER_CREATE, [1]], [OP_BUFFER_DATA, [1, 8, STATIC_DRAW, 0, ARRAY_BUFFER, 0]],
      [OP_BUFFER_SUB_DATA, [1, 2, 4, 0, 0]]], KGPU_ACCESS_READ, [[0x200, 8]])).toEqual([KGPU_COMPLETION_RETIRED, 5, 0]);
    // A read posts a region of the store (Ruling F8b): the store is
    // 0x200's bytes with 4 of them again at offset 2. The GPU worker never
    // writes guest memory (ruling G5): the bytes travel on the session
    // port, named by the submission, the table entry and the offset in
    // it, and the completion's aux counts the readbacks posted before it.
    w.group.fill(0xee, 0x400, 0x410);
    expect(await w.submit(5, [[OP_BUFFER_READ, [1, 1, 5, 0]]], KGPU_ACCESS_WRITE, [[0x400, 2], [0x408, 3]]))
      .toEqual([KGPU_COMPLETION_RETIRED, 5, 0]);
    const store = [...w.group.subarray(0x200, 0x202), ...w.group.subarray(0x200, 0x204), ...w.group.subarray(0x206, 0x208)];
    expect([...w.group.subarray(0x400, 0x410)]).toEqual(new Array(16).fill(0xee));
    const [region] = await w.postedCount(1);
    expect({ ...region, bytes: [...region.bytes] }).toEqual({
      type: 'readback', context: 5, seqno: BigInt(w.seqno()), buffer: 0, offset: 0, bytes: store.slice(1, 6), ordinal: 0,
    });
    expect(w.aux()).toBe(1);
    expect(await w.submit(6, [[OP_BUFFER_CREATE, [1]], [OP_BUFFER_DATA, [1, 8, STATIC_DRAW, 0, ARRAY_BUFFER, 0]]], KGPU_ACCESS_READ,
      [[w.groupBytes - 4, 8]])).toEqual([KGPU_COMPLETION_CONTEXT_LOST, 6, -EFAULT]);
    // Vertex arrays reach the WebGL 2 backend through the imports: an
    // array of buffer 1's other-data twin, enabled, then disabled with a
    // current value. A stride WebGL refuses faults before anything runs.
    const OP_ATTRIB_POINTER = 28, OP_ATTRIB_ENABLE = 29, OP_ATTRIB_CURRENT = 30, FLOAT = 0x1406;
    const bits = (v: number) => new Uint32Array(Float32Array.of(v).buffer)[0]!;
    expect(await w.submit(5, [[OP_ATTRIB_POINTER, [2, 1, 2, FLOAT, 0, 8, 0]], [OP_ATTRIB_ENABLE, [2, 1]],
      [OP_ATTRIB_ENABLE, [2, 0]], [OP_ATTRIB_CURRENT, [2, bits(0.5), bits(1), bits(0), bits(1)]]], KGPU_ACCESS_READ,
      [[0x200, 8]])).toEqual([KGPU_COMPLETION_RETIRED, 5, 0]);
    expect(await w.submit(5, [[OP_ATTRIB_POINTER, [2, 1, 2, FLOAT, 0, 6, 0]]], KGPU_ACCESS_READ, [[0x200, 8]]))
      .toEqual([KGPU_COMPLETION_CONTEXT_LOST, 5, -EINVAL]);
    w.close();
  }, 120_000);

  it('posts an occlusion query result from the poll, before the batch retires', async () => {
    // Stream version 24: a query's result is the executor's, written at
    // the poll once the batch's fence has signaled, and posted like a
    // readback so the completion's aux counts it. A query with no draw has
    // no segment: no sample passed.
    const OP_QUERY_BEGIN = 92, OP_QUERY_END = 93, ANY_SAMPLES_PASSED = 0x8c2f;
    const w = await worker();
    expect(await w.create(7)).toEqual([KGPU_COMPLETION_CONTEXT_READY, 7, 0]);
    w.group.fill(0xee, 0x400, 0x404);
    expect(await w.submit(7, [[OP_QUERY_BEGIN, [ANY_SAMPLES_PASSED]], [OP_QUERY_END, [ANY_SAMPLES_PASSED, 0]]],
      KGPU_ACCESS_WRITE, [[0x400, 4]])).toEqual([KGPU_COMPLETION_RETIRED, 7, 0]);
    const [result] = await w.postedCount(1);
    expect({ ...result, bytes: [...result.bytes] }).toEqual({
      type: 'readback', context: 7, seqno: BigInt(w.seqno()), buffer: 0, offset: 0, bytes: [0, 0, 0, 0], ordinal: 0,
    });
    expect(w.aux()).toBe(1);
    // The shell never writes guest memory itself (ruling G5).
    expect([...w.group.subarray(0x400, 0x404)]).toEqual([0xee, 0xee, 0xee, 0xee]);
    // A result entry too small faults the context before anything runs.
    expect(await w.submit(7, [[OP_QUERY_BEGIN, [ANY_SAMPLES_PASSED]], [OP_QUERY_END, [ANY_SAMPLES_PASSED, 0]]],
      KGPU_ACCESS_WRITE, [[0x400, 3]])).toEqual([KGPU_COMPLETION_CONTEXT_LOST, 7, -EINVAL]);
    w.close();
  }, 120_000);

  it('renderer_loss_in_poll_reported_after_return', async () => {
    // Review M4. The shell runs here over the double, whose second sync
    // status query (the poll timer's; the first follows the pump's run)
    // loses the context: the loss event fires inside the executor's
    // `fence_status` import. The shell must report itself failed only once
    // the executor has returned, as a pump does.
    const double = createWebGL2Context() as unknown as KgpuWebgl2Context;
    let inside = false, queries = 0;
    const gl = new Proxy(double.gl as object, {
      get(target, key) {
        const value = Reflect.get(target, key);
        if (key !== 'getSyncParameter') return typeof value === 'function' ? value.bind(target) : value;
        return (sync: unknown, pname: number) => {
          if (++queries === 2) {
            inside = true;
            try { double.canvas.dispatchEvent(new Event('kgpu-test-lose')); } finally { inside = false; }
          }
          return (value as (s: unknown, p: number) => unknown).call(target, sync, pname);
        };
      },
    });
    const failures: { message: string; inside: boolean }[] = [];
    const submissions = ByteRing.create();
    const memory = new WebAssembly.Memory({ initial: GPU_EXECUTOR_INITIAL_PAGES, maximum: GPU_EXECUTOR_MAX_PAGES });
    const channel = new MessageChannel();
    let shell: GpuShell | null = null;
    const backend = createWebgl2Backend({ gl: gl as KgpuWebgl2Context['gl'], canvas: double.canvas }, () => shell!.rendererLost());
    shell = new GpuShell({
      type: GPU_WORKER_INIT, groupMemory: new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true }),
      submissions: submissions.buffer, completions: ByteRing.create().buffer, port: channel.port2, renderer: 'webgl2',
    }, backend, memory, error => failures.push({ message: String((error as Error).message), inside }));
    const { instance } = await WebAssembly.instantiate(readFileSync(join(root, 'local-binaries/kandelo_gpu_executor32.wasm')),
      { env: { memory }, kgpu_backend: shell.imports() });
    shell.attach(instance.exports as never);
    // A context, then a stream that clears a surface (no readback, so its
    // batch is fenced). The stream sits at offset 0 of the group backing.
    const create = new Uint8Array(KGPU_SUBMISSION_HEADER_SIZE);
    new DataView(create.buffer).setUint32(f.submission.kind, KGPU_SUBMISSION_CONTEXT_CREATE, true);
    new DataView(create.buffer).setUint32(f.submission.context, 1, true);
    const words: [number, number[]][] = [[OP_SURFACE_CREATE, [1, 4, 4, 0]], [OP_SURFACE_BIND, [1]], [3, [0x4000]]];
    const length = 16 + words.reduce((n, [, w]) => n + 8 + 4 * w.length, 0);
    const stream = new DataView((shell.init.groupMemory as WebAssembly.Memory).buffer, 0, length);
    stream.setUint32(0, 0x5547_4b4b, true); stream.setUint16(4, STREAM_VERSION, true);
    stream.setUint32(8, 1, true); stream.setUint32(12, length - 16, true);
    let at = 16;
    for (const [op, payload] of words) {
      stream.setUint16(at, op, true); stream.setUint32(at + 4, 4 * payload.length, true);
      payload.forEach((w, i) => stream.setUint32(at + 8 + 4 * i, w, true));
      at += 8 + 4 * payload.length;
    }
    const submit = new Uint8Array(KGPU_SUBMISSION_HEADER_SIZE + KGPU_EXTENT_SIZE), view = new DataView(submit.buffer);
    view.setUint32(f.submission.kind, KGPU_SUBMISSION_SUBMIT, true);
    view.setUint32(f.submission.context, 1, true);
    view.setBigUint64(f.submission.seqno, 1n, true);
    view.setUint32(f.submission.streamExtentCount, 1, true);
    view.setUint32(KGPU_SUBMISSION_HEADER_SIZE + f.extent.len, length, true);
    expect(submissions.push(create)).toBe(true);
    expect(submissions.push(submit)).toBe(true);
    shell.pump();
    expect(queries).toBe(1);
    expect(failures).toEqual([]);
    for (const deadline = Date.now() + 30_000; failures.length === 0;) {
      if (Date.now() > deadline) throw Error(`no failure after ${queries} status queries`);
      await new Promise(resolve => setTimeout(resolve, 2));
    }
    expect(queries).toBe(2);
    expect(failures).toEqual([{ message: 'WebGL context lost', inside: false }]);
    channel.port1.close(); channel.port2.close();
  }, 120_000);
});

// One error drain per context run (slice 5 ruling G4) over the real
// executor and the WebGL 2 backend on the double, with no kernel: records
// go into the shell's submission ring as KgpuHost would put them. The
// double keeps GL's real bindings apart from the backend's `held` cache,
// so a refused bind shows what GL really sampled (review C1).
describe('kgpu run checks', () => {
  const f = KGPU_RECORD_FIELDS;
  const TEXTURE_2D = 0x0de1, RGBA = 0x1908, UNSIGNED_BYTE = 0x1401, FLOAT = 0x1406, SAMPLER_2D = 0x8b5e;
  const ARRAY_BUFFER = 0x8892, STATIC_DRAW = 0x88e4, TRIANGLES = 4, EPROTO = 71;
  const enc = (text: string) => new TextEncoder().encode(text);
  // Programs the double rasterizes: a position, and one texel of unit 0.
  const vertex = enc('#version 300 es\nlayout(location=0) in highp vec4 a_pos;\nvoid main() { (gl_Position = a_pos); }\n');
  const fragment = enc('#version 300 es\nprecision mediump float;\nuniform mediump sampler2D u_tex;\n'
    + 'out mediump vec4 _gFragColor;\nvoid main() { (_gFragColor = texture(u_tex, vec2(0.5))); }\n');
  // Interface: attribute 0 "a_pos"; uniform location 0 "u_tex", a sampler.
  const iface = new Uint8Array(8 + 12 + 6 + 6);
  new DataView(iface.buffer).setUint32(4, 20, true);
  new DataView(iface.buffer).setUint32(12, 26, true);
  new DataView(iface.buffer).setUint32(16, SAMPLER_2D, true);
  iface.set(enc('a_pos\0u_tex\0'), 20);
  const vertices = new Uint8Array(new Float32Array([-1, -1, 3, -1, -1, 3]).buffer);

  /** A shell over its own double, and record helpers. Group memory holds
   * the shared entries from 0x1000, each context's texel at 0x3000 +
   * 16 * context and its readback at 0x4000 + 64 * context, and streams
   * from 0x10000. `extra` entries follow the readback, from entry 6
   * (then the BO entries). */
  async function shellOverDouble(extra: Uint8Array[] = []) {
    const double = createWebGL2Context() as unknown as KgpuWebgl2Context & {
      gl: { refuseNext(name: string): void; callLog(): string[]; draws(): any[]; bindings(): any; buffers(): any[] };
    };
    const groupMemory = new WebAssembly.Memory({ initial: 2, maximum: 2, shared: true });
    const group = new Uint8Array(groupMemory.buffer);
    const submissions = ByteRing.create(), completions = ByteRing.create();
    const memory = new WebAssembly.Memory({ initial: GPU_EXECUTOR_INITIAL_PAGES, maximum: GPU_EXECUTOR_MAX_PAGES });
    const channel = new MessageChannel();
    const posted: any[] = [];
    channel.port1.onmessage = event => { if (event.data !== null) posted.push(event.data); };
    const failures: unknown[] = [];
    const backend = createWebgl2Backend(double, () => {});
    const shell = new GpuShell({
      type: GPU_WORKER_INIT, groupMemory, submissions: submissions.buffer, completions: completions.buffer,
      port: channel.port2, renderer: 'webgl2',
    }, backend, memory, error => failures.push(error));
    const { instance } = await WebAssembly.instantiate(readFileSync(join(root, 'local-binaries/kandelo_gpu_executor32.wasm')),
      { env: { memory }, kgpu_backend: shell.imports() });
    shell.attach(instance.exports as never);
    const entries = [vertices, vertex, fragment, iface];
    const at: number[] = [], extraAt: number[] = [];
    let free = 0x1000;
    for (const e of entries) { at.push(free); group.set(e, free); free += (e.byteLength + 15) & ~15; }
    for (const e of extra) { extraAt.push(free); group.set(e, free); free += (e.byteLength + 15) & ~15; }
    if (free > 0x3000) throw Error('entries overlap the texels');
    let streamAt = 0x10000, seqno = 0;
    /** A submit of `records` for `context` with the shared entries, its
     * texel (entry 4, READ), its readback (entry 5, WRITE), and then one
     * BO entry per `bos` item (entries 6 on), each an access and a BO. */
    const submit = (context: number, records: [number, number[]][], bos: [number, number][] = []) => {
      const length = 16 + records.reduce((n, [, w]) => n + 8 + 4 * w.length, 0);
      const stream = new DataView(groupMemory.buffer, streamAt, length);
      stream.setUint32(0, 0x5547_4b4b, true); stream.setUint16(4, STREAM_VERSION, true);
      stream.setUint32(8, context, true); stream.setUint32(12, length - 16, true);
      let w = 16;
      for (const [op, words] of records) {
        stream.setUint16(w, op, true); stream.setUint32(w + 4, 4 * words.length, true);
        words.forEach((x, i) => stream.setUint32(w + 8 + 4 * i, x >>> 0, true));
        w += 8 + 4 * words.length;
      }
      const buffers: [number, number, number][] = [...entries.map((e, i) => [KGPU_ACCESS_READ, at[i]!, e.byteLength] as [number, number, number]),
        [KGPU_ACCESS_READ, 0x3000 + 16 * context, 4], [KGPU_ACCESS_WRITE, 0x4000 + 64 * context, 64],
        ...extra.map((e, i) => [KGPU_ACCESS_READ, extraAt[i]!, e.byteLength] as [number, number, number])];
      const record = new Uint8Array(KGPU_SUBMISSION_HEADER_SIZE + KGPU_EXTENT_SIZE
        + buffers.length * (KGPU_BUFFER_HEADER_SIZE + KGPU_EXTENT_SIZE) + bos.length * KGPU_BUFFER_HEADER_SIZE);
      const view = new DataView(record.buffer);
      view.setUint32(f.submission.kind, KGPU_SUBMISSION_SUBMIT, true);
      view.setUint32(f.submission.context, context, true);
      view.setBigUint64(f.submission.seqno, BigInt(++seqno), true);
      view.setUint32(f.submission.streamExtentCount, 1, true);
      view.setUint32(f.submission.bufferCount, buffers.length + bos.length, true);
      let r = KGPU_SUBMISSION_HEADER_SIZE;
      view.setBigUint64(r + f.extent.offset, BigInt(streamAt), true); view.setUint32(r + f.extent.len, length, true);
      r += KGPU_EXTENT_SIZE;
      for (const [access, offset, len] of buffers) {
        view.setUint32(r + f.buffer.access, access, true); view.setUint32(r + f.buffer.extentCount, 1, true);
        r += KGPU_BUFFER_HEADER_SIZE;
        view.setBigUint64(r + f.extent.offset, BigInt(offset), true); view.setUint32(r + f.extent.len, len, true);
        r += KGPU_EXTENT_SIZE;
      }
      for (const [access, bo] of bos) {
        view.setUint32(r + f.buffer.access, access | KGPU_ACCESS_BO, true);
        view.setUint32(r + f.buffer.bo, bo, true);
        r += KGPU_BUFFER_HEADER_SIZE;
      }
      streamAt += (length + 15) & ~15;
      expect(submissions.push(record)).toBe(true);
      return seqno;
    };
    /** A device BoCreate of a `width` x `height` ARGB8888 BO. */
    const boCreate = (bo: number, width: number, height: number) => {
      const record = new Uint8Array(KGPU_SUBMISSION_HEADER_SIZE + 16), view = new DataView(record.buffer);
      view.setUint32(f.submission.kind, KGPU_SUBMISSION_BO_CREATE, true);
      view.setUint32(f.submission.payloadLen, 16, true);
      [bo, width, height, 0x3432_5241].forEach((v, i) => view.setUint32(KGPU_SUBMISSION_HEADER_SIZE + 4 * i, v, true));
      expect(submissions.push(record)).toBe(true);
    };
    const create = (context: number) => {
      const record = new Uint8Array(KGPU_SUBMISSION_HEADER_SIZE), view = new DataView(record.buffer);
      view.setUint32(f.submission.kind, KGPU_SUBMISSION_CONTEXT_CREATE, true);
      view.setUint32(f.submission.context, context, true);
      expect(submissions.push(record)).toBe(true);
    };
    /** Pump until no fence is pending; every completion, [kind, context,
     * seqno, status, aux]. */
    const pump = async () => {
      const out = new Uint8Array(KGPU_COMPLETION_SIZE), done: number[][] = [];
      shell.pump();
      for (const deadline = Date.now() + 30_000; (instance.exports as any).ge_pending() > 0;) {
        if (Date.now() > deadline) throw Error('fences never signaled');
        await new Promise(resolve => setTimeout(resolve, 2));
      }
      while (completions.pop(out) > 0) {
        const v = new DataView(out.buffer);
        done.push([v.getUint32(f.completion.kind, true), v.getUint32(f.completion.context, true),
          Number(v.getBigUint64(f.completion.seqno, true)), v.getInt32(f.completion.status, true),
          v.getUint32(f.completion.aux, true)]);
      }
      // Posted messages arrive a task later.
      await new Promise(resolve => setTimeout(resolve, 10));
      expect(failures).toEqual([]);
      return done;
    };
    /** A context's surface, vertex array, sampling program and a 1x1
     * texture of `texel` (all four bytes) bound to unit 0. */
    const setup = (context: number, texel: number): [number, number[]][] => {
      group.fill(texel, 0x3000 + 16 * context, 0x3000 + 16 * context + 4);
      return [
        [5, [1, 4, 4, 0]], [7, [1]], [1, [0, 0, 4, 4]],
        [17, [1]], [19, [1, vertices.byteLength, STATIC_DRAW, 0, ARRAY_BUFFER, 0]],
        [32, [1, 1, 2, 3, 1, 1]], [28, [0, 1, 2, FLOAT, 0, 0, 0]], [29, [0, 1]], [34, [1]],
        [9, [5, TEXTURE_2D]], [11, [5, TEXTURE_2D, 0, RGBA, 1, 1, RGBA, UNSIGNED_BYTE, 4, 0]],
        [15, [5, 0x2801, 0x2600]], [37, [0, TEXTURE_2D, 5]],
      ];
    };
    const drawAndRead: [number, number[]][] = [[38, [TRIANGLES, 0, 3]], [4, [0, 0, 4, 4, 0x1401, 5]]];
    return { double, group, posted, create, submit, boCreate, pump, setup, drawAndRead, close: () => { channel.port1.close(); channel.port2.close(); } };
  }

  it('refused_bind_leaks_nothing', async () => {
    const w = await shellOverDouble();
    const A = 1, B = 2;
    w.create(A); w.create(B);
    w.submit(A, w.setup(A, 0x11));
    w.submit(B, w.setup(B, 0xa5));
    expect((await w.pump()).filter(c => c[0] !== KGPU_COMPLETION_RETIRED)).toEqual([
      [KGPU_COMPLETION_CONTEXT_READY, A, 0, 0, 0], [KGPU_COMPLETION_CONTEXT_READY, B, 0, 0, 0]]);
    const bTexture = () => w.double.gl.draws().filter(d => [...d.textures.values()].some(t => t?.images.get(`${TEXTURE_2D}:0`)?.data[0] === 0xa5));
    // B draws with its 0xa5 texture and reads it back. Then A's draw-time
    // bind of its own texture is refused: without the release at the end
    // of B's run, GL would still hold B's texture on unit 0.
    const bSeq = w.submit(B, w.drawAndRead);
    expect(await w.pump()).toEqual([[KGPU_COMPLETION_RETIRED, B, bSeq, 0, 1]]);
    expect(w.posted.map(p => p.context)).toEqual([B]);
    expect([...w.posted[0].bytes]).toEqual(new Array(64).fill(0xa5));
    w.double.gl.refuseNext('bindTexture');
    const aSeq = w.submit(A, w.drawAndRead);
    // A is lost with EPROTO, and its readback is dropped: aux still
    // counts B's one.
    expect(await w.pump()).toEqual([[KGPU_COMPLETION_CONTEXT_LOST, A, aSeq, -EPROTO, 1]]);
    expect(w.posted).toHaveLength(1);
    const before = 1;
    // A's refused bind left nothing bound, never B's texture: only B's
    // draw sampled it.
    const aDraws = w.double.gl.draws().filter(d => !bTexture().includes(d));
    expect(bTexture()).toHaveLength(1);
    expect(aDraws.at(-1)!.textures.get('u_tex')).toBeNull();
    // After the fault the backend binds everything again for B (its cache
    // was released), and B's next draw and read are correct.
    const calls = w.double.gl.callLog().length;
    const again = w.submit(B, w.drawAndRead);
    expect(await w.pump()).toEqual([[KGPU_COMPLETION_RETIRED, B, again, 0, before + 1]]);
    const rebinds = w.double.gl.callLog().slice(calls);
    // A's draw applied the same fixed-function words B's had: only the
    // forgotten cache (Task 3 review M5) makes B apply them, and its
    // current values, again.
    for (const call of ['bindFramebuffer', 'useProgram', 'bindVertexArray', 'bindTexture', 'viewport', 'vertexAttrib4f']) {
      expect(rebinds).toContain(call);
    }
    expect([...w.posted.at(-1).bytes]).toEqual(new Array(64).fill(0xa5));
    w.close();
  }, 120_000);

  it('black_textures_match_each_sampler_kind', async () => {
    // Stream version 24: an incomplete texture read by an integer,
    // unsigned integer or shadow sampler samples the backend's black
    // texture of that kind, which WebGL 2 draws from. The double refuses a
    // sampler reading a texture of another kind, as WebGL 2 does, so float
    // black on the integer sampler's unit loses the context.
    const samplers: [number, string, number][] = [[0, 'u_i', 0x8dca], [1, 'u_u', 0x8dd2], [2, 'u_s', 0x8b62]];
    const kinds = enc('#version 300 es\nprecision mediump float;\nuniform highp isampler2D u_i;\n'
      + 'uniform highp usampler2D u_u;\nuniform highp sampler2DShadow u_s;\nout mediump vec4 _gFragColor;\n'
      + 'void main() { (_gFragColor = ((vec4(texture(u_i, vec2(0.5))) + vec4(texture(u_u, vec2(0.5))))'
      + ' + vec4(texture(u_s, vec3(0.5))))); }\n');
    const head = 8 + 12 * samplers.length;
    const names = enc(['a_pos', ...samplers.map(([, name]) => name)].map(n => `${n}\0`).join(''));
    const table = new Uint8Array(head + names.byteLength), view = new DataView(table.buffer);
    let name = head;
    view.setUint32(4, name, true); name += 'a_pos'.length + 1;
    samplers.forEach(([location, text, type], i) => {
      view.setUint32(8 + 12 * i, location, true); view.setUint32(12 + 12 * i, name, true);
      view.setUint32(16 + 12 * i, type, true); name += text.length + 1;
    });
    table.set(names, head);
    const w = await shellOverDouble([kinds, table]);
    const A = 1, INLINE = 0xffff_ffff, OP_TEXTURE_BIND_BLACK = 72;
    w.create(A);
    const unitOf = (location: number) => location + 1;
    w.submit(A, [
      ...w.setup(A, 0x11),
      [32, [2, 1, 6, 7, 1, samplers.length]],
      ...samplers.map(([location, , type]): [number, number[]] =>
        [35, [2, location, 1, type, INLINE, unitOf(location), ...new Array(16).fill(0)]]),
      [34, [2]],
    ]);
    await w.pump();
    const seq = w.submit(A, [
      ...samplers.map(([location], kind): [number, number[]] => [OP_TEXTURE_BIND_BLACK, [unitOf(location), TEXTURE_2D, kind + 1]]),
      [38, [TRIANGLES, 0, 3]],
    ]);
    expect(await w.pump()).toEqual([[KGPU_COMPLETION_RETIRED, A, seq, 0, 0]]);
    const sampled = w.double.gl.draws().at(-1)!.textures;
    const base = (sampler: string) => sampled.get(sampler)?.images.get(`${TEXTURE_2D}:0`);
    expect([base('u_i')?.format, base('u_i')?.type]).toEqual([0x8d99, 0x1400]);
    expect([base('u_u')?.format, base('u_u')?.type]).toEqual([0x8d99, UNSIGNED_BYTE]);
    expect([base('u_s')?.format, sampled.get('u_s')?.params.get(0x884c)]).toEqual([0x1902, 0x884e]);
    const lost = w.submit(A, [[37, [unitOf(0), TEXTURE_2D, 0]], [38, [TRIANGLES, 0, 3]]]);
    expect(await w.pump()).toEqual([[KGPU_COMPLETION_CONTEXT_LOST, A, lost, -EPROTO, 0]]);
    w.close();
  }, 120_000);

  const OP_SURFACE_BO = 40, OP_SURFACE_COLOR = 41, OP_TEXTURE_FROM_BO = 42;
  const OP_FRAMEBUFFER_CREATE = 24, OP_FRAMEBUFFER_ATTACH = 26, OP_FRAMEBUFFER_BIND = 27, OP_CLEAR_COLOR = 2, OP_CLEAR = 3;
  const COLOR_ATTACHMENT0 = 0x8ce0, TEXTURE = 0x1702, COLOR_BIT = 0x4000, MIN_FILTER = 0x2801, NEAREST = 0x2600;
  const f32 = (v: number) => new Uint32Array(new Float32Array([v]).buffer)[0]!;

  it('faulted_run_bo_writes_zeroed', async () => {
    // Zero on fault (ruling G4): A clears its window frame (BO 4) and a
    // framebuffer object holding a sibling of BO 5, then a refused bind
    // fails its run's check. Both BOs are zeroed before anything else
    // runs: B's draw sampling BO 5 and its readback see zeros, and A's own
    // readback is dropped. The anchor (BO 3) is never written.
    const w = await shellOverDouble();
    const A = 1, B = 2;
    w.boCreate(3, 4, 4); w.boCreate(4, 4, 4); w.boCreate(5, 4, 4);
    w.create(A); w.create(B);
    w.submit(A, w.setup(A, 0x11));
    w.submit(B, w.setup(B, 0xa5));
    await w.pump();
    const R = 6, F = 7, S = 9, WIN = 11;
    w.double.gl.refuseNext('bindTexture');
    const aSeq = w.submit(A, [
      [OP_SURFACE_BO, [WIN, R, 0]], [OP_SURFACE_COLOR, [WIN, R + 1]], [7, [WIN]], [1, [0, 0, 4, 4]],
      [OP_CLEAR_COLOR, [f32(1), f32(0), f32(0), f32(1)]], [OP_CLEAR, [COLOR_BIT]],
      [9, [S, TEXTURE_2D]], [OP_TEXTURE_FROM_BO, [S, R + 2]],
      [OP_FRAMEBUFFER_CREATE, [F]], [OP_FRAMEBUFFER_ATTACH, [F, COLOR_ATTACHMENT0, TEXTURE, S, TEXTURE_2D, 0]],
      [OP_FRAMEBUFFER_BIND, [F]], [OP_CLEAR, [COLOR_BIT]],
      ...w.drawAndRead,
    ], [[KGPU_ACCESS_READ, 3], [KGPU_ACCESS_WRITE, 4], [KGPU_ACCESS_WRITE, 5]]);
    expect(await w.pump()).toEqual([[KGPU_COMPLETION_CONTEXT_LOST, A, aSeq, -EPROTO, 0]]);
    expect(w.posted).toHaveLength(0);
    // B samples a sibling of BO 5 and reads its surface.
    const bSeq = w.submit(B, [
      [9, [S, TEXTURE_2D]], [OP_TEXTURE_FROM_BO, [S, 6]], [15, [S, MIN_FILTER, NEAREST]], [37, [0, TEXTURE_2D, S]],
      ...w.drawAndRead,
    ], [[KGPU_ACCESS_READ, 5]]);
    expect(await w.pump()).toEqual([[KGPU_COMPLETION_RETIRED, B, bSeq, 0, 1]]);
    const sampled = w.double.gl.draws().at(-1)!.textures.get('u_tex');
    expect([...sampled.images.get(`${TEXTURE_2D}:0`).data]).toEqual(new Array(64).fill(0));
    expect([...w.posted[0].bytes]).toEqual(new Array(64).fill(0));
    // B's sampler holds B's parameter, not the BO texture's.
    expect(w.double.gl.draws().at(-1)!.samplers.get('u_tex')?.params.get(MIN_FILTER)).toBe(NEAREST);
    // The window frame (BO 4) A cleared red reads zero too (Task 7
    // review M6).
    expect(await sampledByB(w, B, 4)).toEqual(new Array(64).fill(0));
    w.close();
  }, 120_000);

  it('sibling_sampler_params_per_context', async () => {
    // Task 7 review M6: two contexts' siblings of one BO each keep their
    // own MIN_FILTER, in a sampler of their own; the BO's shared texture
    // is never given either.
    const w = await shellOverDouble();
    // The BO's texture filters LINEAR (the backend's storage default).
    const A = 1, B = 2, S = 9, LINEAR = 0x2601, NEAREST_MIPMAP_NEAREST = 0x2700;
    w.boCreate(5, 4, 4);
    w.create(A); w.create(B);
    w.submit(A, w.setup(A, 0x11));
    w.submit(B, w.setup(B, 0xa5));
    await w.pump();
    for (const [context, filter] of [[A, NEAREST], [B, NEAREST_MIPMAP_NEAREST]] as const) {
      w.submit(context, [
        [9, [S, TEXTURE_2D]], [OP_TEXTURE_FROM_BO, [S, 6]], [15, [S, MIN_FILTER, filter]], [37, [0, TEXTURE_2D, S]],
        [38, [TRIANGLES, 0, 3]],
      ], [[KGPU_ACCESS_READ, 5]]);
      expect((await w.pump()).filter(c => c[0] === KGPU_COMPLETION_CONTEXT_LOST)).toEqual([]);
    }
    const [a, b] = w.double.gl.draws().slice(-2);
    expect(a.samplers.get('u_tex')?.params.get(MIN_FILTER)).toBe(NEAREST);
    expect(b.samplers.get('u_tex')?.params.get(MIN_FILTER)).toBe(NEAREST_MIPMAP_NEAREST);
    expect(a.samplers.get('u_tex')).not.toBe(b.samplers.get('u_tex'));
    expect(a.textures.get('u_tex')).toBe(b.textures.get('u_tex'));
    expect(a.textures.get('u_tex').params.get(MIN_FILTER)).toBe(LINEAR);
    w.close();
  }, 120_000);

  it('guest_samplers_replace_a_units_texture_parameters', async () => {
    // Stream version 24 (ES 3.0.6 §3.8.2): a unit the guest driver binds a
    // sampler object to samples with that sampler, over a texture of the
    // context's own and over a sibling, whose own parameters are on a
    // sampler of its own. Binding 0, or destroying the sampler, gives the
    // unit its texture's own parameters back.
    const w = await shellOverDouble();
    const A = 1, S = 9, SAMPLER = 3, WRAP_S = 0x2802, CLAMP_TO_EDGE = 0x812f, MAX_LOD = 0x813b;
    const OP_SAMPLER_CREATE = 76, OP_SAMPLER_DESTROY = 77, OP_SAMPLER_PARAM = 78, OP_SAMPLER_BIND = 79;
    w.boCreate(5, 4, 4);
    w.create(A);
    w.submit(A, w.setup(A, 0x11));
    await w.pump();
    const draw: [number, number[]] = [38, [TRIANGLES, 0, 3]];
    w.submit(A, [
      [OP_SAMPLER_CREATE, [SAMPLER]], [OP_SAMPLER_PARAM, [SAMPLER, WRAP_S, CLAMP_TO_EDGE]],
      [OP_SAMPLER_PARAM, [SAMPLER, MAX_LOD, f32(2.5)]],
      // The setup's own texture on unit 0: with the guest's sampler, then
      // with its own parameters (no sampler).
      [OP_SAMPLER_BIND, [0, SAMPLER]], draw, [OP_SAMPLER_BIND, [0, 0]], draw,
      // A sibling on unit 0: the guest's sampler, then its own sampler.
      [9, [S, TEXTURE_2D]], [OP_TEXTURE_FROM_BO, [S, 6]], [15, [S, MIN_FILTER, NEAREST]], [37, [0, TEXTURE_2D, S]],
      [OP_SAMPLER_BIND, [0, SAMPLER]], draw, [OP_SAMPLER_DESTROY, [SAMPLER]], draw,
    ], [[KGPU_ACCESS_READ, 5]]);
    expect((await w.pump()).filter(c => c[0] === KGPU_COMPLETION_CONTEXT_LOST)).toEqual([]);
    const [guest, own, siblingGuest, siblingOwn] = w.double.gl.draws().slice(-4).map(d => d.samplers.get('u_tex'));
    expect(guest?.params.get(WRAP_S)).toBe(CLAMP_TO_EDGE);
    expect(guest?.params.get(MAX_LOD)).toBe(2.5);
    expect(own).toBe(null);
    expect(siblingGuest).toBe(guest);
    expect(siblingOwn?.params.get(MIN_FILTER)).toBe(NEAREST);
    expect(siblingOwn).not.toBe(guest);
    expect(guest?.deleted).toBe(true);
    w.close();
  }, 120_000);

  const ELEMENT_ARRAY_BUFFER = 0x8893, UNSIGNED_SHORT = 0x1403, RGBA4 = 0x8056, NO_SOURCE = 0xffff_ffff;
  /** B samples a sibling of BO `bo` (listed READ at entry 6) and reads
   * its surface back: the BO's contents as B sees them. The sibling is
   * texture 20 + bo, a name no other step uses. */
  async function sampledByB(w: Awaited<ReturnType<typeof shellOverDouble>>, B: number, bo: number) {
    const S = 20 + bo;
    const seq = w.submit(B, [
      [9, [S, TEXTURE_2D]], [OP_TEXTURE_FROM_BO, [S, 6]], [15, [S, MIN_FILTER, NEAREST]], [37, [0, TEXTURE_2D, S]],
      ...w.drawAndRead,
    ], [[KGPU_ACCESS_READ, bo]]);
    const done = await w.pump();
    expect(done.filter(c => c[1] === B)).toEqual([[KGPU_COMPLETION_RETIRED, B, seq, 0, w.posted.length]]);
    return [...w.posted.at(-1).bytes];
  }

  it('respecified_sibling_no_longer_renders_into_its_bo', async () => {
    // Task 7 review C1: A attaches a sibling of BO 5 to framebuffer F,
    // then re-specifies it, which gives it storage of its own. A's clear
    // of F lands in that storage: the BO is unchanged.
    const w = await shellOverDouble();
    const A = 1, B = 2, S = 9, F = 7;
    w.boCreate(5, 4, 4);
    w.create(A); w.create(B);
    w.submit(A, w.setup(A, 0x11));
    w.submit(B, w.setup(B, 0xa5));
    await w.pump();
    const aSeq = w.submit(A, [
      [9, [S, TEXTURE_2D]], [OP_TEXTURE_FROM_BO, [S, 6]],
      [OP_FRAMEBUFFER_CREATE, [F]], [OP_FRAMEBUFFER_ATTACH, [F, COLOR_ATTACHMENT0, TEXTURE, S, TEXTURE_2D, 0]],
      [11, [S, TEXTURE_2D, 0, RGBA, 4, 4, RGBA, UNSIGNED_BYTE, NO_SOURCE, 0]],
      [OP_FRAMEBUFFER_BIND, [F]], [OP_CLEAR_COLOR, [f32(1), f32(0), f32(0), f32(1)]], [OP_CLEAR, [COLOR_BIT]],
    ], [[KGPU_ACCESS_READ | KGPU_ACCESS_WRITE, 5]]);
    expect((await w.pump()).filter(c => c[1] === A)).toEqual([[KGPU_COMPLETION_RETIRED, A, aSeq, 0, 0]]);
    expect(await sampledByB(w, B, 5)).toEqual(new Array(64).fill(0));
    w.close();
  }, 120_000);

  it('texture_from_bo_on_an_attached_texture_renders_into_the_bo', async () => {
    // Task 7 review C1, the reverse case: an attached texture made a
    // sibling of BO 5 renders into the BO, not into its old storage.
    const w = await shellOverDouble();
    const A = 1, B = 2, S = 9, F = 7;
    w.boCreate(5, 4, 4);
    w.create(A); w.create(B);
    w.submit(A, w.setup(A, 0x11));
    w.submit(B, w.setup(B, 0xa5));
    await w.pump();
    const aSeq = w.submit(A, [
      [9, [S, TEXTURE_2D]], [11, [S, TEXTURE_2D, 0, RGBA, 4, 4, RGBA, UNSIGNED_BYTE, NO_SOURCE, 0]],
      [OP_FRAMEBUFFER_CREATE, [F]], [OP_FRAMEBUFFER_ATTACH, [F, COLOR_ATTACHMENT0, TEXTURE, S, TEXTURE_2D, 0]],
      [OP_TEXTURE_FROM_BO, [S, 6]],
      [OP_FRAMEBUFFER_BIND, [F]], [OP_CLEAR_COLOR, [f32(1), f32(0), f32(0), f32(1)]], [OP_CLEAR, [COLOR_BIT]],
    ], [[KGPU_ACCESS_READ | KGPU_ACCESS_WRITE, 5]]);
    expect((await w.pump()).filter(c => c[1] === A)).toEqual([[KGPU_COMPLETION_RETIRED, A, aSeq, 0, 0]]);
    expect(await sampledByB(w, B, 5)).toEqual(new Array(16).fill([255, 0, 0, 255]).flat());
    w.close();
  }, 120_000);


  it('refused_element_bind_leaks_nothing', async () => {
    // Task 3 review I1: element twins are stored through one upload vertex
    // array object every context shares. A's element upload left its
    // buffer bound there; B's refused element bind must not let B's bytes
    // land in A's buffer.
    const w = await shellOverDouble();
    const A = 1, B = 2;
    w.create(A); w.create(B);
    w.submit(A, [[17, [2]], [19, [2, 6, STATIC_DRAW, NO_SOURCE, ELEMENT_ARRAY_BUFFER, 0]]]);
    await w.pump();
    const aElements = w.double.gl.buffers().filter(b => b.type === 'element');
    expect(aElements).toHaveLength(1);
    w.group.fill(0xa5, 0x3000 + 16 * B, 0x3000 + 16 * B + 4);
    w.double.gl.refuseNext('bindBuffer');
    const bSeq = w.submit(B, [[17, [2]], [19, [2, 4, STATIC_DRAW, 4, ELEMENT_ARRAY_BUFFER, 0]]]);
    expect(await w.pump()).toEqual([[KGPU_COMPLETION_CONTEXT_LOST, B, bSeq, -EPROTO, 0]]);
    expect([...aElements[0].data]).toEqual([0, 0, 0, 0, 0, 0]);
    w.close();
  }, 120_000);

  it('es3_copies_and_pack_reads_stay_within_one_buffer_type', async () => {
    // Stream version 24: a copy from an index buffer into an array buffer
    // goes through the source's other-data twin (WebGL 2 copies nothing
    // between the types), and a read into a pixel pack buffer lands in its
    // other-data twin and leaves PIXEL_PACK_BUFFER unbound, so a later
    // read into memory still works.
    const w = await shellOverDouble();
    const A = 1, STATIC_COPY = 0x88e6, OP_BUFFER_COPY = 60, OP_READ_PIXELS_TO_BUFFER = 61;
    w.create(A);
    w.group.fill(0x5a, 0x3000 + 16 * A, 0x3000 + 16 * A + 4);
    const red = new Uint32Array(new Float32Array([1, 0, 0, 1]).buffer);
    const seq = w.submit(A, [
      [5, [1, 4, 4, 0]], [7, [1]], [2, [...red]], [3, [0x4000]],
      [17, [2]], [19, [2, 4, STATIC_DRAW, 4, ELEMENT_ARRAY_BUFFER, 0]],
      [17, [3]], [19, [3, 8, STATIC_COPY, NO_SOURCE, ARRAY_BUFFER, 0]],
      [OP_BUFFER_COPY, [2, 3, 0, 4, 4]],
      [OP_READ_PIXELS_TO_BUFFER, [1, 2, 1, 1, UNSIGNED_BYTE, 3, 0, 4, 0]],
      [4, [0, 0, 1, 1, UNSIGNED_BYTE, 5]],
    ]);
    // The trailing read into memory ran: the run retired unrefused.
    expect((await w.pump()).filter(c => c[0] !== KGPU_COMPLETION_CONTEXT_READY).map(c => c.slice(0, 4)))
      .toEqual([[KGPU_COMPLETION_RETIRED, A, seq, 0]]);
    const stores = w.double.gl.buffers().map(b => [b.type, [...b.data]]);
    expect(stores).toEqual([
      ['element', [0x5a, 0x5a, 0x5a, 0x5a]],
      ['other', [255, 0, 0, 255, 0x5a, 0x5a, 0x5a, 0x5a]],
      ['other', [0x5a, 0x5a, 0x5a, 0x5a]],
    ]);
    w.close();
  }, 120_000);

  it('context_switch_binds_null', async () => {
    // Task 3 review I2: once A's run has ended, GL holds nothing A bound
    // at any point the backend caches, so B's first call finds only null.
    // A's own vertex array object keeps its element binding: that is the
    // object's state, and only A binds it.
    const w = await shellOverDouble();
    const A = 1;
    w.create(A);
    w.submit(A, [...w.setup(A, 0x11),
      [17, [2]], [19, [2, 6, STATIC_DRAW, NO_SOURCE, ELEMENT_ARRAY_BUFFER, 0]],
      [37, [1, TEXTURE_2D, 5]], [39, [TRIANGLES, 3, UNSIGNED_SHORT, 2, 0]],
      [21, [3]], [23, [3, RGBA4, 4, 4]], [31, [1, 0, 4, 5]]]);
    const done = await w.pump();
    expect(done.filter(c => c[0] === KGPU_COMPLETION_CONTEXT_LOST)).toEqual([]);
    // Every point was in use by the run, so each release is exercised.
    const log = w.double.gl.callLog();
    for (const call of ['useProgram', 'bindVertexArray', 'bindBuffer', 'bindTexture', 'bindFramebuffer', 'bindRenderbuffer', 'getBufferSubData', 'drawElements']) {
      expect(log).toContain(call);
    }
    const bound = w.double.gl.bindings();
    expect(bound.program).toBeNull();
    expect(bound.vertexArray).toBeNull();
    expect(bound.buffers).toEqual([]);
    expect(bound.defaultElement).toBeNull();
    // Creation order: A's own vertex array object, then the upload one.
    expect(bound.elements).toHaveLength(2);
    expect(bound.elements[1]).toBeNull();
    expect(bound.textures).toEqual([]);
    // The framebuffer binding is the backend's incomplete sentinel, never
    // the default framebuffer the presenter draws into (Task 8b).
    expect(bound.drawFramebuffer).toEqual({ color: null, depth: null, stencil: null, deleted: false });
    expect(bound.readFramebuffer).toBe(bound.drawFramebuffer);
    expect([bound.renderbuffer, bound.activeUnit]).toEqual([null, 0]);
    w.close();
  }, 120_000);

  it('gl_image_attach_after_refused_bind_leaves_sentinel_incomplete', async () => {
    // Task 12 review I3 (review focus F14): A attaches a renderbuffer
    // sibling of a GL-object image of its texture to framebuffer F, and
    // the attach's bind of F is refused. The attach must not land in the
    // sentinel the refused bind left bound: the sentinel stays incomplete,
    // A's clear writes nothing anywhere, and B's next run is correct.
    const w = await shellOverDouble();
    const A = 1, B = 2, T = 3, R = 4, F = 7;
    const OP_RENDERBUFFER_CREATE = 21, OP_IMAGE_CREATE = 44, OP_RENDERBUFFER_FROM_IMAGE = 49, RENDERBUFFER = 0x8d41;
    w.create(A); w.create(B);
    w.submit(A, w.setup(A, 0x11));
    w.submit(B, w.setup(B, 0xa5));
    await w.pump();
    const sentinel = { color: null, depth: null, stencil: null, deleted: false };
    expect(w.double.gl.bindings().drawFramebuffer).toEqual(sentinel);
    w.double.gl.refuseNext('bindFramebuffer');
    const aSeq = w.submit(A, [
      [9, [T, TEXTURE_2D]], [11, [T, TEXTURE_2D, 0, RGBA, 4, 4, RGBA, UNSIGNED_BYTE, NO_SOURCE, 0]],
      [OP_IMAGE_CREATE, [1, 1, T, TEXTURE_2D, 0, 4, 4, RGBA, UNSIGNED_BYTE]],
      [OP_RENDERBUFFER_CREATE, [R]], [OP_RENDERBUFFER_FROM_IMAGE, [R, 1]],
      [OP_FRAMEBUFFER_CREATE, [F]], [OP_FRAMEBUFFER_ATTACH, [F, COLOR_ATTACHMENT0, RENDERBUFFER, R, RENDERBUFFER, 0]],
      [OP_FRAMEBUFFER_BIND, [F]], [OP_CLEAR_COLOR, [f32(1), f32(0), f32(0), f32(1)]], [OP_CLEAR, [COLOR_BIT]],
    ]);
    expect(await w.pump()).toEqual([[KGPU_COMPLETION_CONTEXT_LOST, A, aSeq, -EPROTO, 0]]);
    expect(w.double.gl.bindings().drawFramebuffer).toEqual(sentinel);
    expect(w.double.gl.bindings().readFramebuffer).toEqual(sentinel);
    // B draws its own texel into its surface and reads it back.
    const bSeq = w.submit(B, w.drawAndRead);
    expect(await w.pump()).toEqual([[KGPU_COMPLETION_RETIRED, B, bSeq, 0, 1]]);
    expect([...w.posted.at(-1).bytes]).toEqual(new Array(64).fill(0xa5));
    expect(w.double.gl.bindings().drawFramebuffer).toEqual(sentinel);
    w.close();
  }, 120_000);

  it('readbacks_dropped_on_failed_check', async () => {
    const w = await shellOverDouble();
    w.create(1);
    w.submit(1, w.setup(1, 0x22));
    await w.pump();
    // A read, then a refused call in the same run: the read's bytes are
    // never posted, and aux does not advance.
    w.double.gl.refuseNext('drawArrays');
    const seq = w.submit(1, [[4, [0, 0, 4, 4, 0x1401, 5]], [38, [TRIANGLES, 0, 3]]]);
    expect(await w.pump()).toEqual([[KGPU_COMPLETION_CONTEXT_LOST, 1, seq, -EPROTO, 0]]);
    expect(w.posted).toEqual([]);
    w.close();
  }, 120_000);
});
