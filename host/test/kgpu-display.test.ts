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
    // loaded machine), and the times are 16.7 +- 4 ms per vblank between.
    const steps = flips.slice(1).map(([seq], i) => seq! - flips[i]![0]!);
    expect(steps.every(step => step >= 1), r.stdout).toBe(true);
    expect(steps.filter(step => step === 1).length, r.stdout).toBeGreaterThanOrEqual(steps.length / 2);
    const gaps = flips.slice(1).map(([, us], i) => (us! - flips[i]![1]!) / 1000 / steps[i]!);
    const mean = gaps.reduce((a, b) => a + b, 0) / gaps.length;
    expect(Math.abs(mean - VBLANK_PERIOD_MS), JSON.stringify(gaps)).toBeLessThanOrEqual(4);
    for (const gap of gaps) expect(Math.abs(gap - VBLANK_PERIOD_MS), JSON.stringify(gaps)).toBeLessThanOrEqual(4);
    const [vblank] = lines(r.stdout, 'vblank');
    expect(vblank![0]).toBeGreaterThan(flips.at(-1)![0]!);
    expect(r.status.resets).toBe(0);
    expect(r.status.workersStarted).toBe(1);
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

describe('a submission parked on a KMS out-fence', () => {
  // Task 7 review M6 (rulings F18 and G8): the park is interruptible, and
  // nothing commits before it. The GPU worker sends no vblanks here, so
  // the flip's out-fence, the BO's writer, stays pending.
  //
  // KNOWN DEFECT (found by these tests, 2026-11-30): a caught signal never
  // reaches a task parked in a kgpu submit. The handler does not run, the
  // call stays parked (no EINTR without SA_RESTART), and only SIGKILL ends
  // it. The kernel side is tested natively
  // (`interrupted_submit_park_commits_nothing_and_reexecutes_once`); the
  // host's blocking retry of the kgpu extension request is what fails.
  // `it.fails` keeps the suite truthful: these turn red once it is fixed,
  // and the marker comes off then.
  it.fails('parked_submit_without_sa_restart_answers_eintr', async () => {
    const r = await scenario('run-display-novblank', { program: '/bin/kgpu-park-signal', args: ['eintr'] }, 'webgl2');
    // (Today the program never returns, and the fixture's 60 s exit wait
    // throws.)
    expect(r.outputs[0], JSON.stringify(r)).toBe('parking\nhandler\nsubmit -4\n');
    expect(r.code).toBe(0);
  }, 240_000);

  it.fails('parked_submit_with_sa_restart_reparks_until_sigkill', async () => {
    const r = await scenario('run-display-novblank', { program: '/bin/kgpu-park-signal', args: ['restart'] }, 'webgl2');
    // The handler ran and the call was re-executed rather than answered:
    // it parked again, until SIGKILL ended the process.
    expect(r.outputs[0], JSON.stringify(r)).toBe('parking\nhandler\n');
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
