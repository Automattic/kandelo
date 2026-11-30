// KMS on a kgpu display machine (Rust GPU slice 5 Task 8a, rulings G1, G6,
// G8 and G13), on Node with the null backend: every KMS effect is a display
// record in the kgpu ring, flips latch at the GPU worker's vblanks, and
// while the device is down the kernel worker's timer completes them.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Worker } from 'node:worker_threads';
import { KandeloImageFs } from '../../images/vfs/lib/kandelo-image-fs';
import { resolveBinary } from '../src/binary-resolver';
import { VBLANK_PERIOD_MS, vblankFrameScheduler } from '../src/dri/vblank-clock';
import { compileSdkFixture } from './support/compile-sdk-fixture';
import { assertFreshGpuExecutor } from './support/kgpu-executor-fresh';

const root = resolve(import.meta.dirname, '../..');
let directory: string, image: string;

/** Build `source` the normal way and convert it to a memory-group module. */
function grouped(source: URL, linkArgs: string[] = []): Uint8Array {
  const fixture = compileSdkFixture(source, linkArgs, { forkInstrument: true });
  try {
    const out = fixture.programPath + '.grouped.wasm';
    execFileSync(fileURLToPath(new URL('../../sdk/bin/wasm32posix-shared-memory', import.meta.url)),
      [fixture.programPath, '-o', out], { stdio: 'pipe' });
    return new Uint8Array(readFileSync(out));
  } finally { fixture.cleanup(); }
}

/** A resolved package's install prefix (`xtask build-deps`), resolving it
 * first: a cache hit once scripts/build-programs.sh has run. */
function packagePrefix(name: string): string {
  const target = execFileSync('rustc', ['-vV'], { encoding: 'utf8' }).match(/^host: (.+)$/m)![1]!;
  const xtask = ['run', '-p', 'xtask', '--target', target, '--quiet', '--', 'build-deps'];
  execFileSync('cargo', [...xtask, 'resolve', name], { cwd: root, stdio: 'pipe' });
  return execFileSync('cargo', [...xtask, 'path', name], { cwd: root, encoding: 'utf8' }).trim();
}

beforeAll(async () => {
  assertFreshGpuExecutor(root);
  mkdirSync(join(root, '.scratch'), { recursive: true });
  directory = mkdtempSync(join(root, '.scratch/kgpu-display-'));
  image = join(directory, 'rootfs.vfs');
  const fs = KandeloImageFs.create();
  try {
    fs.mkdir('/tmp', 0o1777); fs.mkdir('/bin', 0o755);
    fs.writeFile('/bin/kgpu-kms-dumb', grouped(new URL('../../programs/kgpu-kms-dumb.c', import.meta.url)), 0o755);
    fs.writeFile('/bin/kgpu-park-signal', grouped(new URL('./fixtures/kgpu-park-signal.c', import.meta.url),
      [`-I${join(root, 'crates/kgpu-stream/include')}`]), 0o755);
    // EGL on GBM (slice 5 Task 9): the Rust driver, then libgbm and
    // libdrm, as scripts/build-programs.sh links it.
    const sysroot = join(root, 'sysroot');
    fs.writeFile('/bin/kgpu-egl-gbm', grouped(new URL('../../programs/kgpu-egl-gbm.c', import.meta.url), [
      `-I${join(sysroot, 'include/libdrm')}`, `-I${join(sysroot, 'include/drm')}`,
      join(root, 'local-binaries/libkandelo_gl.a'), join(sysroot, 'lib/libgbm.a'), join(sysroot, 'lib/libdrm.a'),
    ]), 0o755);
    // EGL on Wayland (slice 5 Task 10): the Rust driver, then the Wayland
    // libraries, libgbm and libdrm, as scripts/build-programs.sh links it.
    const wayland = packagePrefix('libwayland'), ffi = packagePrefix('libffi');
    fs.writeFile('/bin/kgpu-egl-wayland', grouped(new URL('../../programs/kgpu-egl-wayland.c', import.meta.url), [
      `-I${join(sysroot, 'include/libdrm')}`, `-I${join(sysroot, 'include/drm')}`, `-I${join(wayland, 'include')}`,
      join(root, 'local-binaries/libkandelo_gl.a'), join(wayland, 'lib/libwayland-server.a'),
      join(wayland, 'lib/libwayland-client.a'), join(wayland, 'lib/libwayland-egl.a'), join(ffi, 'lib/libffi.a'),
      join(sysroot, 'lib/libgbm.a'), join(sysroot, 'lib/libdrm.a'),
    ]), 0o755);
    writeFileSync(image, await fs.saveImage());
  } finally { fs.reset(); }
}, 300_000);
afterAll(() => { if (directory) rmSync(directory, { recursive: true, force: true }); });

/** One scenario of `fixtures/kgpu-host-worker.ts` on a display machine
 * with no renderer (ruling G13). */
async function scenario(name: string, extra: Record<string, unknown> = {}, renderer: 'webgl2' | 'null' = 'null'): Promise<any> {
  const registration = new URL('../node_modules/tsx/dist/esm/api/index.mjs', import.meta.url).href;
  const entry = new URL('./fixtures/kgpu-host-worker.ts', import.meta.url).href;
  const worker = new Worker(`import{register}from ${JSON.stringify(registration)};register();await import(${JSON.stringify(entry)});`, {
    eval: true,
    workerData: {
      scenario: name, renderer, image, program: '/bin/kgpu-kms-dumb', kernel: resolveBinary('kernel.wasm'),
      webgl2Factory: new URL('./support/kgpu-webgl2-double.ts', import.meta.url).href, ...extra,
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
    return r;
  } finally {
    clearTimeout(timer);
    await worker.terminate();
  }
}

const lines = (stdout: string, prefix: string) =>
  stdout.split('\n').filter(line => line.startsWith(prefix + ' ')).map(line => line.split(' ').slice(1).map(Number));

/** Pacing judged as a clock, not frame by frame (defect D3): on a loaded
 * machine a worker can miss a timer by a frame or so, which is no pacing
 * defect, while a slow or fast clock moves the median and a stall shows as
 * one long interval. `gaps` are the times per vblank between flips (a
 * flip the program issued late spans more than one vblank). The median is
 * within 1 ms of the mode's period, at least 90% of the gaps within 4 ms
 * of it, and none over 100 ms. */
function expectVblankPacing(gaps: number[]): void {
  const sorted = [...gaps].sort((a, b) => a - b);
  const median = sorted[sorted.length >> 1]!;
  const detail = JSON.stringify(gaps.map(gap => Number(gap.toFixed(2))));
  expect(Math.abs(median - VBLANK_PERIOD_MS), `median, ${detail}`).toBeLessThanOrEqual(1);
  const close = gaps.filter(gap => Math.abs(gap - VBLANK_PERIOD_MS) <= 4).length;
  expect(close / gaps.length, `within 4 ms, ${detail}`).toBeGreaterThanOrEqual(0.9);
  expect(Math.max(...gaps), `a stall, ${detail}`).toBeLessThanOrEqual(100);
}

describe('kgpu display machine', () => {
  it('kms_dumb_flips_at_the_gpu_workers_vblanks', async () => {
    // A mode on a dumb buffer, a gamma ramp and a cursor, then 30 flips
    // with events and a WAIT_VBLANK, all through display records: the
    // GPU worker's 60 Hz clock (its timer on Node) completes each flip.
    const r = await scenario('run-display');
    expect(r.code, r.stdout).toBe(0);
    expect(r.stdout).toContain('kms ok');
    const flips = lines(r.stdout, 'flip');
    expect(flips).toHaveLength(30);
    // Each flip completes at a later vblank than the last: the next one
    // when the program keeps up, a later one when it missed a frame (a
    // loaded machine), and the vblanks keep the mode's period.
    const steps = flips.slice(1).map(([seq], i) => seq! - flips[i]![0]!);
    expect(steps.every(step => step >= 1), r.stdout).toBe(true);
    expect(steps.filter(step => step === 1).length, r.stdout).toBeGreaterThanOrEqual(steps.length / 2);
    expectVblankPacing(flips.slice(1).map(([, us], i) => (us! - flips[i]![1]!) / 1000 / steps[i]!));
    const [vblank] = lines(r.stdout, 'vblank');
    expect(vblank![0]).toBeGreaterThan(flips.at(-1)![0]!);
    expect(r.status.resets).toBe(0);
    expect(r.status.workersStarted).toBe(1);
    expect(r.stderr).toBe('');
  }, 240_000);

  it('egl_gbm_window_frames_flip_through_kms', async () => {
    // Slice 5 Task 9: 60 GBM window frames rendered directly into the
    // ring's kgpu BOs, each handed over by eglSwapBuffers, locked, added
    // as a framebuffer and page-flipped with an event; then the flip
    // scene, its 1x1 readback, and a GL-rendered kgpu cursor (Task 8b
    // review M6). The browser spec checks the pixels; here the double
    // runs the same streams with the null presenter.
    const r = await scenario('run-display', { program: '/bin/kgpu-egl-gbm' }, 'webgl2');
    expect(r.code, r.stdout + r.stderr).toBe(0);
    expect(r.stdout).toContain('gbm ok');
    expect(r.stdout).toContain('cursor ok');
    const [flips] = lines(r.stdout, 'flips');
    expect(flips![0]).toBe(60);
    expect(lines(r.stdout, 'pixel')).toHaveLength(1);
    expect(r.status.resets).toBe(0);
    expect(r.stderr).toBe('');
  }, 240_000);

  it('egl_wayland_client_presents_through_a_compositor', async () => {
    // Slice 5 Task 10: a Wayland client renders 30 frames into its
    // wl_egl_window's fronts, then 10 after a resize to 128x128; the
    // compositor (the fork parent) samples each committed buffer through
    // an EGLImage and page-flips its own GBM frame, then sends the frame
    // callback and the release. The browser spec checks the pixels.
    const r = await scenario('run-display', { program: '/bin/kgpu-egl-wayland' }, 'webgl2');
    const all = (r.outputs as string[]).join('');
    expect(r.code, all + r.stderr).toBe(0);
    expect(all).toContain('client ok\n');
    expect(r.stdout).toContain('compositor ok\n');
    // Interval 1: each swap waits for the previous frame's callback, sent
    // after its flip, so 30 swaps span at least 29 vblanks.
    const swaps = all.split('\n').find(line => line.startsWith('client swaps '))!.split(' ').map(Number);
    expect(swaps[2]).toBe(30);
    expect(swaps[3], all).toBeGreaterThanOrEqual(400);
    // The resize between frames reached EGL (a new anchor and size).
    expect(all).toContain('client size 128 128\n');
    const frames = r.stdout.split('\n').find((line: string) => line.startsWith('compositor frames '))!;
    const [, , total, big, small] = frames.split(' ');
    expect(Number(total)).toBeGreaterThanOrEqual(30);
    // Every 256x256 commit is drawn (interval 1 keeps one in flight), and
    // the 128x128 ones arrive after the resize.
    expect(Number(big!.split('x')[0]), frames).toBeGreaterThanOrEqual(29);
    expect(Number(small!.split('x')[0]), frames).toBeGreaterThanOrEqual(1);
    // Task 9 review M6, ruling F19 end to end: the compositor lists the
    // client's buffer READ, so a read of it never waits for the
    // compositor's own queued draw.
    const [read, of] = r.stdout.split('\n').find((line: string) => line.startsWith('compositor fences '))!
      .split(' ')[2]!.split('/').map(Number);
    expect(read, r.stdout).toBe(of);
    expect(r.status.resets).toBe(0);
    expect(r.stderr).toBe('');
  }, 240_000);

  it('flip_completes_while_device_down', async () => {
    // Review focus 3: the GPU worker is killed four times while the
    // program flips, so the restart policy keeps the device down; the
    // flips pending at each kill, and every later one, still complete,
    // from the kernel worker's timer vblanks. The program never hangs.
    const r = await scenario('display-down', { flips: 240 });
    expect(r.code, JSON.stringify(r)).toBe(0);
    expect(r.stdout).toContain('kms ok');
    const flips = lines(r.stdout, 'flip');
    expect(flips).toHaveLength(240);
    expect(r.flipsWhenDown).toBeLessThan(240);
    expect(r.status.resets).toBe(4);
    expect(r.status.state).toBe('down');
  }, 240_000);
});

describe('the presenter and the display sink (Task 8b)', () => {
  /** Flip steps and per-vblank intervals from a run's `flip` lines. */
  const pacing = (stdout: string) => {
    const flips = lines(stdout, 'flip');
    const steps = flips.slice(1).map(([seq], i) => seq! - flips[i]![0]!);
    const gaps = flips.slice(1).map(([, us], i) => (us! - flips[i]![1]!) / 1000 / steps[i]!);
    return { flips, steps, gaps };
  };

  it('sink_backpressure_skips_frames', async () => {
    // Review M1, focus 4: the sink never acknowledges. The CPU scanout
    // changes every vblank, yet exactly one frame is ever relayed: later
    // presents are skipped, not queued, and vblanks (the flips) go on.
    const r = await scenario('run-display', { sink: 'never-ack' });
    expect(r.code, r.stdout).toBe(0);
    expect(lines(r.stdout, 'flip')).toHaveLength(30);
    expect(r.sinkFrames, JSON.stringify(r.sinkFrames)).toEqual([{ sequence: 1, width: expect.any(Number), bitmap: false }]);
  }, 240_000);

  it('acknowledged_frames_keep_coming', async () => {
    // The same run with a sink that acknowledges: a frame per vblank the
    // CPU scanout is up, numbered 1, 2, 3, ... (null backend: no bitmap).
    const r = await scenario('run-display', { sink: 'ack' });
    expect(r.code, r.stdout).toBe(0);
    const frames = r.sinkFrames as { sequence: number; bitmap: boolean }[];
    expect(frames.length).toBeGreaterThanOrEqual(25);
    expect(frames.map(f => f.sequence)).toEqual(frames.map((_, i) => i + 1));
    expect(frames.every(f => !f.bitmap)).toBe(true);
  }, 240_000);

  it('hidden_page_keeps_vblank_rate', async () => {
    // Review M1, focus 4: requestAnimationFrame exists but never fires,
    // as on a hidden page, so VblankClock's absent-frame timer takes over
    // and the vblanks keep the mode's period.
    const r = await scenario('run-display', { testHooks: { stalledFrames: true } });
    expect(r.code, r.stdout).toBe(0);
    const { flips, steps, gaps } = pacing(r.stdout);
    expect(flips).toHaveLength(30);
    expect(steps.every(step => step >= 1), r.stdout).toBe(true);
    expectVblankPacing(gaps);
  }, 240_000);
});

describe('a submission parked on a KMS out-fence', () => {
  // Task 7 review M6 (rulings F18 and G8): the park is interruptible, and
  // nothing commits before it. The GPU worker sends no vblanks here, so
  // the flip's out-fence, the BO's writer, stays pending.
  //
  // Defect D1: the kgpu import's requests defer signal delivery (they are
  // completed by the process worker's JavaScript), so the host's blocking
  // retry never ended the park; the kernel now answers EINTR while a
  // caught signal is pending (`interrupt_host_park`), and the program
  // delivers it with libc's checkpoint before it looks at the answer, as
  // the driver does.
  it('parked_submit_without_sa_restart_answers_eintr', async () => {
    const r = await scenario('run-display-novblank', { program: '/bin/kgpu-park-signal', args: ['eintr'] }, 'webgl2');
    expect(r.outputs[0], JSON.stringify(r)).toBe('parking\nhandler\nsubmit -4\n');
    expect(r.code).toBe(0);
  }, 240_000);

  it('parked_submit_with_sa_restart_answers_eintr_and_reparks_when_reissued', async () => {
    const r = await scenario('run-display-novblank', { program: '/bin/kgpu-park-signal', args: ['restart'] }, 'webgl2');
    // The import has no libc restart path, so SA_RESTART still answers
    // -EINTR after the handler. Re-issued as the driver does, the call
    // parks again (no `spin`, no second `submit`) until SIGKILL.
    expect(r.outputs[0], JSON.stringify(r)).toBe('parking\nhandler\nsubmit -4\n');
    expect(r.code, JSON.stringify(r)).not.toBe(0);
    expect(r.code, JSON.stringify(r)).not.toBe(1);
  }, 240_000);
});

describe('vblank frame scheduler', () => {
  const frame = () => 1, cancel = () => {};
  it('vblank_scheduler_skips_raf_on_webkit', () => {
    // The kernel worker and the GPU worker share one rule: display frames
    // where they follow the display, the timer on WebKit and without them.
    const safari = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15';
    const chrome = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36';
    expect(vblankFrameScheduler({ requestAnimationFrame: frame, cancelAnimationFrame: cancel, navigator: { userAgent: safari } }))
      .toBeUndefined();
    expect(vblankFrameScheduler({ requestAnimationFrame: frame, cancelAnimationFrame: cancel, navigator: { userAgent: chrome } }))
      .toEqual({ requestFrame: frame, cancelFrame: cancel });
    expect(vblankFrameScheduler({ navigator: { userAgent: chrome } })).toBeUndefined();
    expect(vblankFrameScheduler({ requestAnimationFrame: frame, cancelAnimationFrame: cancel })).toEqual({ requestFrame: frame, cancelFrame: cancel });
  });
});
