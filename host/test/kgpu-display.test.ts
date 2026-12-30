// KMS on a kgpu display computer (Rust GPU slice 5 Task 8a, rulings G1, G6,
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
import { resolveBinary } from '../src/shared/binary-resolver';
import { vblankFrameScheduler } from '../src/dri/vblank-frames';

const VBLANK_PERIOD_MS = 1000 / 60;
import { compileSdkFixture } from './support/compile-sdk-fixture';
import { writeGroupHolder } from './support/group-holder';
import { assertFreshGpuExecutor } from './support/kgpu-executor-fresh';

const root = resolve(import.meta.dirname, '../..');
let directory: string, image: string;

/** Build `source` the normal way and convert it to a memory-group module. */
function grouped(source: URL, linkArgs: string[] = []): Uint8Array {
  const fixture = compileSdkFixture(source, linkArgs, { forkInstrument: true });
  try {
    const out = fixture.programPath + '.grouped.wasm';
    execFileSync(fileURLToPath(new URL('../../sdk/bin/wasm32-kandelo-shared-memory', import.meta.url)),
      [fixture.programPath, '-o', out], { stdio: 'pipe' });
    return new Uint8Array(readFileSync(out));
  } finally { fixture.cleanup(); }
}

/** A program scripts/build-programs.sh built (`programs/wasm32/<name>`),
 * converted to a memory-group module. The EGL programs link several
 * archives and packages; using the one build keeps a single link recipe
 * (Task 10 review M9), and a test hook never builds packages. */
function groupedBuilt(name: string): Uint8Array {
  const program = resolveBinary(`programs/wasm32/${name}`);
  const out = join(directory, `${name}.grouped.wasm`);
  execFileSync(fileURLToPath(new URL('../../sdk/bin/wasm32-kandelo-shared-memory', import.meta.url)),
    [program, '-o', out], { stdio: 'pipe' });
  return new Uint8Array(readFileSync(out));
}

beforeAll(async () => {
  assertFreshGpuExecutor(root);
  mkdirSync(join(root, '.scratch'), { recursive: true });
  directory = mkdtempSync(join(root, '.scratch/kgpu-computer-'));
  image = join(directory, 'rootfs.vfs');
  const fs = KandeloImageFs.create();
  try {
    fs.mkdir('/tmp', 0o1777); fs.mkdir('/bin', 0o755);
    writeGroupHolder(fs);
    fs.writeFile('/bin/kgpu-kms-dumb', grouped(new URL('../../programs/kgpu-kms-dumb.c', import.meta.url)), 0o755);
    fs.writeFile('/bin/kgpu-atomic-dumb', grouped(new URL('./fixtures/kgpu-atomic-dumb.c', import.meta.url)), 0o755);
    fs.writeFile('/bin/kgpu-drop-master', grouped(new URL('./fixtures/kgpu-drop-master.c', import.meta.url)), 0o755);
    fs.writeFile('/bin/kgpu-park-signal', grouped(new URL('./fixtures/kgpu-park-signal.c', import.meta.url),
      [`-I${join(root, 'crates/kgpu-stream/include')}`]), 0o755);
    // EGL on GBM (slice 5 Task 9) and on Wayland (Task 10), as
    // scripts/build-programs.sh linked them.
    fs.writeFile('/bin/kgpu-egl-gbm', groupedBuilt('kgpu-egl-gbm.wasm'), 0o755);
    fs.writeFile('/bin/kgpu-egl-wayland', groupedBuilt('kgpu-egl-wayland.wasm'), 0o755);
    writeFileSync(image, await fs.saveImage());
  } finally { fs.reset(); }
}, 300_000);
afterAll(() => { if (directory) rmSync(directory, { recursive: true, force: true }); });

/** One scenario of `fixtures/kgpu-host-worker.ts` on a display computer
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

/** Pacing judged as a clock, not frame by frame (defect D3): on a busy
 * host system a worker can miss a timer by a frame or so, which is no pacing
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

describe('kgpu display computer', () => {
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
    // when the program keeps up, a later one when it missed a frame (on a
    // busy host system), and the vblanks keep the mode's period.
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

  it('blocking_atomic_dumb_commits_start_the_gpu_worker', async () => {
    // Rust GPU slice 7 Task 2 (B1): wlroots' pixman renderer lights the
    // CRTC with a blocking atomic modeset of a dumb buffer, and no other
    // call of it touches the GPU. The commit parks its caller (EAGAIN)
    // until the vblank that completes it, which on a display computer is
    // the GPU worker's; its display records are what start that worker.
    // So they reach the outbox, and kick the host, in the kernel entry
    // that applied the commit, though the parked call gets no wake-event
    // drain after it. Each blocking flip after it completes the same way.
    const r = await scenario('run-display', { program: '/bin/kgpu-atomic-dumb', args: ['10'] });
    expect(r.code, r.stdout).toBe(0);
    expect(r.stdout).toContain('atomic modeset\n');
    expect(lines(r.stdout, 'atomic flip')).toHaveLength(10);
    expect(r.stdout).toContain('atomic ok\n');
    expect(r.status.workersStarted).toBe(1);
    expect(r.status.resets).toBe(0);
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
    // Task 11 review M3: a fork child of the client releases the window it
    // inherited; libwayland would log any proxy left on the driver's frame
    // queue, and stderr is checked empty below.
    expect(all).toContain('client fork ok\n');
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
    // client's buffer READ, so once the client's render has retired (the
    // program waits for it before drawing), a read of the buffer never
    // waits for the compositor's own queued draw. Task 10 review I2: the
    // WRITE export, which waits for the compositor's read, must have been
    // pending at least once, else every READ check could have run after
    // the compositor's draw retired and proved nothing.
    const fences = r.stdout.split('\n').find((line: string) => line.startsWith('compositor fences '))!.split(' ');
    const [read, of] = fences[2]!.split('/').map(Number);
    expect(read, r.stdout).toBe(of);
    expect(Number(fences[3]), r.stdout).toBeGreaterThan(0);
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
    // What the pane shows goes on too: the later commits count, and the
    // program that ended no longer owns the display.
    expect(r.stats[5]).toBeGreaterThanOrEqual(240);
    expect(r.commitsWhenDown).toBeLessThan(r.stats[5]);
    expect(r.stats[8]).toBe(0);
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

  it('frames_carry_the_mode_and_its_rectangle', async () => {
    // Slice 6 Task 4: the presenter letterboxes the mode into the
    // display-sized frame, and the page maps pointer input through the
    // rectangle it chose. A 16:9 display shows kgpu-kms-dumb's smallest
    // mode (4:3); each relayed frame and stats slots 10-15 carry the mode
    // and the pillarboxed rectangle Rust decided, centered at full height.
    const r = await scenario('run-display', { sink: 'ack', displaySize: [800, 450] });
    expect(r.code, r.stdout).toBe(0);
    const frames = r.sinkFrames as { width: number; height: number; mode: number[]; viewport: number[] }[];
    const last = frames.at(-1)!;
    expect([last.width, last.height]).toEqual([800, 450]);
    const [mw, mh] = last.mode as [number, number];
    expect(mw * 9, `mode ${mw}x${mh} must not be the display's aspect`).not.toBe(mh * 16);
    const [x, y, w, h] = last.viewport as [number, number, number, number];
    expect(h).toBe(450);
    expect(y).toBe(0);
    expect(Math.abs(w / h - mw / mh)).toBeLessThan(0.01);
    expect(x).toBe((800 - w) >> 1);
    const stats = r.stats as number[];
    expect(stats.slice(2, 4)).toEqual([800, 450]);
    expect(stats.slice(10, 16)).toEqual([mw, mh, x, y, w, h]);
    expect(stats[7]).toBe(4);
  }, 240_000);

  it('display_owner_is_released_with_its_master (Task 8, I1)', async () => {
    // The pane's stats slot 8 is the DRM master's pid, which the app waits
    // to see cleared before it hands the display to another program
    // (App.tsx launchActivity). On a display computer it was written only
    // after a vblank, and the GPU worker's clock stops when no flip is
    // pending, so once the master exited the slot kept its pid and every
    // later display launch waited out its deadline. It must read 0 as soon
    // as the kernel drops the master, with no vblank after.
    const r = await scenario('run-display', { sink: 'ack', displaySize: [800, 450], ownerTrace: true });
    expect(r.code, r.stdout).toBe(0);
    const stats = r.stats as number[];
    expect((r.ownerChanges as { pid: number }[]).some(c => c.pid > 0), JSON.stringify(r.ownerChanges)).toBe(true);
    expect(stats[8], JSON.stringify(stats)).toBe(0);
  }, 240_000);

  it('display_owner_is_released_at_drop_master (Task 8 review minor 3)', async () => {
    // A master that drops master and keeps running with no flip pending:
    // the slot clears at the drop, about a second before the program
    // exits, not at its exit and not at a vblank.
    const r = await scenario('run-display', {
      program: '/bin/kgpu-drop-master', sink: 'ack', displaySize: [800, 450], ownerTrace: true,
    });
    expect(r.code, r.stdout).toBe(0);
    expect(r.stdout).toContain('dropped');
    const changes = r.ownerChanges as { pid: number; ms: number }[];
    const detail = JSON.stringify({ changes, exitMs: r.exitMs });
    const set = changes.findIndex(c => c.pid > 0);
    expect(set, detail).toBeGreaterThanOrEqual(0);
    const cleared = changes.slice(set).find(c => c.pid === 0);
    expect(cleared, detail).toBeDefined();
    expect((r.exitMs as number) - cleared!.ms, detail).toBeGreaterThan(500);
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
